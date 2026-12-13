//! The single job slot and the line of requests waiting for it (job queue design,
//! 2026-12-13).
//!
//! utter runs one job at a time. A request takes a [`Ticket`] when it is admitted, before
//! its upload, so the number of uploads is bounded too: at most one ticket per app, and at
//! most `max` app tickets in all (utter's own dictation is not counted). Once its audio is
//! read the ticket waits for its turn until a deadline. The slot goes to the dictation
//! first, then to apps in the order they arrived; a running job is never stopped. Model
//! warm-ups and the self-test take the slot only when nobody is waiting.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::Instant;
use utter_core::clients::ClientName;

/// Who a ticket is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    /// utter's own dictation: goes first, not counted against the limits.
    Dictation,
    /// An app.
    App(ClientName),
}

/// Why a ticket was not given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// `max` app requests are already waiting.
    Full,
    /// This app already has a request waiting.
    AlreadyWaiting,
    /// utter is stopping.
    Closed,
}

/// Why a ticket did not get its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missed {
    /// The deadline passed; `ahead` is the expected time of the jobs still before it.
    TimedOut {
        /// Sum of the estimates of the requests that would have gone first.
        ahead: Duration,
    },
    /// Turned away: `utter cancel`, or utter is stopping.
    Closed,
}

/// The queue. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Queue {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Debug)]
struct Inner {
    max: usize,
    held: bool,
    shut: bool,
    next: u64,
    /// Every ticket still alive (uploading, waiting, or turned away but not yet
    /// answered): the limits count these, so `utter cancel` cannot let more in.
    live: Vec<(u64, Who)>,
    waiters: Vec<Waiter>,
}

#[derive(Debug)]
struct Waiter {
    id: u64,
    who: Who,
    ready: bool,
    estimate: Duration,
    grant: oneshot::Sender<Grant>,
}

impl Waiter {
    /// Dispatch order: dictation first, then arrival.
    fn rank(&self) -> (bool, u64) {
        (self.who != Who::Dictation, self.id)
    }
}

#[derive(Debug)]
enum Grant {
    Turn(Permit),
    Closed,
}

/// A place in the line. Dropping it leaves the line.
#[derive(Debug)]
pub struct Ticket {
    id: u64,
    queue: Queue,
    rx: oneshot::Receiver<Grant>,
}

/// The job slot, held until dropped; then the next waiter gets it.
#[derive(Debug)]
pub struct Permit {
    queue: Queue,
}

impl Queue {
    /// A queue allowing `max` waiting app requests.
    pub fn new(max: usize) -> Queue {
        Queue {
            inner: Arc::new(Mutex::new(Inner {
                max,
                held: false,
                shut: false,
                next: 0,
                live: Vec::new(),
                waiters: Vec::new(),
            })),
        }
    }

    /// Changes the number of app requests that may wait (a settings reload). Those
    /// already waiting keep their place.
    pub fn set_max(&self, max: usize) {
        self.lock().max = max;
    }

    /// A place in the line for `who`, or why not.
    pub fn reserve(&self, who: Who) -> Result<Ticket, Refused> {
        let mut inner = self.lock();
        if inner.shut {
            return Err(Refused::Closed);
        }
        if let Who::App(client) = &who {
            if inner
                .live
                .iter()
                .any(|(_, w)| matches!(w, Who::App(c) if c == client))
            {
                return Err(Refused::AlreadyWaiting);
            }
            let apps = inner
                .live
                .iter()
                .filter(|(_, w)| matches!(w, Who::App(_)))
                .count();
            if apps >= inner.max {
                return Err(Refused::Full);
            }
        }
        let id = inner.next;
        inner.next += 1;
        inner.live.push((id, who.clone()));
        let (grant, rx) = oneshot::channel();
        inner.waiters.push(Waiter {
            id,
            who,
            ready: false,
            estimate: Duration::ZERO,
            grant,
        });
        Ok(Ticket {
            id,
            queue: self.clone(),
            rx,
        })
    }

    /// The slot now, for a warm-up or the self-test: only when it is free and nobody is
    /// waiting for it.
    pub fn try_take(&self) -> Option<Permit> {
        let mut inner = self.lock();
        if inner.held || inner.shut || inner.waiters.iter().any(|w| w.ready) {
            return None;
        }
        inner.held = true;
        Some(Permit {
            queue: self.clone(),
        })
    }

    /// Turns away every request waiting now (`utter cancel`); new ones may come.
    pub fn turn_away_all(&self) {
        let gone: Vec<Waiter> = std::mem::take(&mut self.lock().waiters);
        for w in gone {
            let _ = w.grant.send(Grant::Closed);
        }
    }

    /// Turns away everyone waiting and every later request (utter is stopping).
    pub fn shut(&self) {
        self.lock().shut = true;
        self.turn_away_all();
    }

    /// Requests waiting (uploading or ready), dictation included.
    pub fn queued(&self) -> usize {
        self.lock().waiters.len()
    }

    /// Whether any request holds a ticket or the slot (for shutdown to wait on).
    pub fn active(&self) -> bool {
        let inner = self.lock();
        inner.held || !inner.live.is_empty()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Gives the slot to the best ready waiter, if the slot is free. Sends outside the
    /// lock: a refused grant drops its permit, which locks again.
    fn dispatch(&self) {
        let sender = pick(&mut self.lock());
        self.send(sender);
    }

    fn send(&self, sender: Option<oneshot::Sender<Grant>>) {
        if let Some(sender) = sender {
            let _ = sender.send(Grant::Turn(Permit {
                queue: self.clone(),
            }));
        }
    }
}

/// Marks the slot held for the best ready waiter and returns its channel, if the slot is
/// free and someone is ready.
fn pick(inner: &mut Inner) -> Option<oneshot::Sender<Grant>> {
    if inner.held || inner.shut {
        return None;
    }
    let at = inner
        .waiters
        .iter()
        .enumerate()
        .filter(|(_, w)| w.ready)
        .min_by_key(|(_, w)| w.rank())
        .map(|(i, _)| i)?;
    inner.held = true;
    Some(inner.waiters.remove(at).grant)
}

impl Ticket {
    /// The audio is read: waits for the slot until `deadline`. `estimate` is this job's
    /// expected time, for the `Retry-After` of those behind it.
    pub async fn turn(mut self, estimate: Duration, deadline: Instant) -> Result<Permit, Missed> {
        {
            let mut inner = self.queue.lock();
            if let Some(w) = inner.waiters.iter_mut().find(|w| w.id == self.id) {
                w.ready = true;
                w.estimate = estimate;
            }
        }
        self.queue.dispatch();
        match tokio::time::timeout_at(deadline, &mut self.rx).await {
            Ok(Ok(Grant::Turn(permit))) => Ok(permit),
            Ok(Ok(Grant::Closed) | Err(_)) => Err(Missed::Closed),
            Err(_) => {
                let inner = self.queue.lock();
                let Some(me) = inner.waiters.iter().find(|w| w.id == self.id) else {
                    // Granted or turned away at the deadline itself: the grant is in
                    // `rx`, dropped with the ticket (a permit passes the slot on).
                    return Err(Missed::TimedOut {
                        ahead: Duration::ZERO,
                    });
                };
                let mine = me.rank();
                let ahead = inner
                    .waiters
                    .iter()
                    .filter(|w| w.ready && w.rank() < mine)
                    .map(|w| w.estimate)
                    .sum();
                Err(Missed::TimedOut { ahead })
            }
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut inner = self.queue.lock();
        inner.waiters.retain(|w| w.id != self.id);
        inner.live.retain(|(id, _)| *id != self.id);
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        // Freed and handed on in one step, so a warm-up can never take the slot between.
        let sender = {
            let mut inner = self.queue.lock();
            inner.held = false;
            pick(&mut inner)
        };
        self.queue.send(sender);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> Who {
        Who::App(name.parse().expect("name"))
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn later(n: u64) -> Instant {
        Instant::now() + secs(n)
    }

    #[tokio::test(start_paused = true)]
    async fn a_free_slot_is_given_at_once() {
        let q = Queue::new(10);
        let t = q.reserve(app("a")).expect("ticket");
        let p = t.turn(secs(1), later(0)).await.expect("turn");
        assert!(q.try_take().is_none(), "held");
        drop(p);
        assert!(q.try_take().is_some(), "freed");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_for_the_running_job() {
        let q = Queue::new(10);
        let running = q.try_take().expect("slot");
        let t = q.reserve(app("a")).expect("ticket");
        let waiting = tokio::spawn(t.turn(secs(1), later(10)));
        tokio::time::sleep(secs(3)).await;
        assert!(!waiting.is_finished(), "a running job is never stopped");
        drop(running);
        waiting.await.expect("join").expect("got its turn");
    }

    #[tokio::test(start_paused = true)]
    async fn dictation_goes_first_then_apps_in_order() {
        let q = Queue::new(10);
        let running = q.try_take().expect("slot");
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for who in [app("b"), app("c"), Who::Dictation] {
            let t = q.reserve(who.clone()).expect("ticket");
            let order = order.clone();
            tasks.push(tokio::spawn(async move {
                let p = t.turn(secs(1), later(60)).await.expect("turn");
                order.lock().expect("lock").push(who);
                tokio::time::sleep(secs(1)).await;
                drop(p);
            }));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(running);
        for t in tasks {
            t.await.expect("join");
        }
        assert_eq!(
            *order.lock().expect("lock"),
            vec![Who::Dictation, app("b"), app("c")]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn one_waiting_request_per_app() {
        let q = Queue::new(10);
        let running = q.try_take().expect("slot");
        let first = q.reserve(app("a")).expect("first");
        assert_eq!(q.reserve(app("a")).err(), Some(Refused::AlreadyWaiting));
        assert!(q.reserve(app("b")).is_ok(), "other apps are not affected");
        drop(running);
        let p = first.turn(secs(1), later(1)).await.expect("turn");
        assert!(q.reserve(app("a")).is_ok(), "running is not waiting");
        drop(p);
    }

    #[tokio::test(start_paused = true)]
    async fn the_line_is_capped_but_dictation_always_gets_in() {
        let q = Queue::new(2);
        let _a = q.reserve(app("a")).expect("a");
        let _b = q.reserve(app("b")).expect("b");
        assert_eq!(q.reserve(app("c")).err(), Some(Refused::Full));
        let _d = q.reserve(Who::Dictation).expect("dictation");
        assert_eq!(q.queued(), 3);
        q.set_max(3);
        assert!(q.reserve(app("c")).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_waits_too_long_leaves_with_the_time_ahead() {
        let q = Queue::new(10);
        let _running = q.try_take().expect("slot");
        let b = q.reserve(app("b")).expect("b");
        let b = tokio::spawn(b.turn(secs(7), later(60)));
        tokio::time::sleep(Duration::from_millis(10)).await;
        let c = q.reserve(app("c")).expect("c");
        let started = Instant::now();
        let missed = c.turn(secs(3), later(10)).await.expect_err("timed out");
        assert_eq!(started.elapsed(), secs(10));
        assert_eq!(missed, Missed::TimedOut { ahead: secs(7) });
        assert_eq!(q.queued(), 1, "its place is free");
        assert!(q.reserve(app("c")).is_ok(), "and it may come back");
        b.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_still_uploading_is_skipped_until_ready() {
        let q = Queue::new(10);
        let running = q.try_take().expect("slot");
        let uploading = q.reserve(app("a")).expect("a");
        let ready = q.reserve(app("b")).expect("b");
        let ready = tokio::spawn(ready.turn(secs(1), later(10)));
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(running);
        let p = ready.await.expect("join").expect("b went first");
        drop(p);
        uploading
            .turn(secs(1), later(1))
            .await
            .expect("a gets the free slot once ready");
    }

    #[tokio::test(start_paused = true)]
    async fn leaving_the_line_frees_the_place_and_the_slot_passes_on() {
        let q = Queue::new(1);
        let running = q.try_take().expect("slot");
        let a = q.reserve(app("a")).expect("a");
        let a = tokio::spawn(a.turn(secs(1), later(60)));
        tokio::time::sleep(Duration::from_millis(10)).await;
        a.abort();
        let _ = a.await;
        assert_eq!(q.queued(), 0);
        let b = q.reserve(app("b")).expect("room again");
        drop(running);
        b.turn(secs(1), later(1)).await.expect("b");
        assert!(q.try_take().is_some(), "nobody holds the slot");
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_turns_away_the_line_and_shutdown_closes_it() {
        let q = Queue::new(10);
        let running = q.try_take().expect("slot");
        let a = q.reserve(app("a")).expect("a");
        let a = tokio::spawn(a.turn(secs(1), later(60)));
        let uploading = q.reserve(app("b")).expect("b");
        tokio::time::sleep(Duration::from_millis(10)).await;
        q.turn_away_all();
        assert_eq!(a.await.expect("join").err(), Some(Missed::Closed));
        assert_eq!(
            uploading.turn(secs(1), later(60)).await.err(),
            Some(Missed::Closed)
        );
        assert!(q.reserve(app("c")).is_ok(), "cancel does not close utter");
        q.shut();
        assert_eq!(q.reserve(app("d")).err(), Some(Refused::Closed));
        drop(running);
        assert!(q.try_take().is_none(), "nothing starts while stopping");
    }

    #[tokio::test(start_paused = true)]
    async fn a_warm_up_never_jumps_the_line() {
        let q = Queue::new(10);
        let running = q.try_take().expect("slot");
        let a = q.reserve(app("a")).expect("a");
        let a = tokio::spawn(a.turn(secs(1), later(60)));
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(running);
        let p = a.await.expect("join").expect("a");
        assert!(q.try_take().is_none(), "a job runs");
        drop(p);
        assert!(q.try_take().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_can_see_requests_in_flight() {
        let q = Queue::new(10);
        assert!(!q.active());
        let t = q.reserve(app("a")).expect("a");
        assert!(q.active(), "uploading");
        let p = t.turn(secs(1), later(1)).await.expect("turn");
        assert!(q.active(), "running");
        drop(p);
        assert!(!q.active());
    }

    #[tokio::test(start_paused = true)]
    async fn a_turned_away_request_still_uploading_keeps_counting() {
        let q = Queue::new(1);
        let _running = q.try_take().expect("slot");
        let uploading = q.reserve(app("a")).expect("a");
        q.turn_away_all();
        assert_eq!(q.reserve(app("a")).err(), Some(Refused::AlreadyWaiting));
        assert_eq!(q.reserve(app("b")).err(), Some(Refused::Full));
        drop(uploading);
        assert!(
            q.reserve(app("a")).is_ok(),
            "freed once its handler is done"
        );
    }
}
