//! The two connection pools (spec 17b).
//!
//! - "Arriving": connections that have not yet been moved on, at most `max_connections`.
//!   Health is answered here. When it is full, the oldest connection that has sent
//!   nothing for at least the grace period is dropped to make room; otherwise the new
//!   connection is refused. A connection that has sent its request is never dropped.
//! - "Working": one slot, for a transcription that passed its checks. It holds the slot
//!   while its upload is read and its job runs.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::time::Instant;

/// The pools. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Pools {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    working: Arc<Semaphore>,
}

#[derive(Debug)]
struct State {
    cap: usize,
    grace: Duration,
    next: u64,
    slots: Vec<Slot>,
}

#[derive(Debug)]
struct Slot {
    id: u64,
    since: Instant,
    spoke: bool,
    evict: Option<oneshot::Sender<()>>,
}

/// A connection's place in "arriving". Leaving is automatic when it is dropped.
#[derive(Debug)]
pub struct Arrival {
    id: u64,
    pools: Pools,
}

/// Fires if the connection is dropped to make room.
pub type Evicted = oneshot::Receiver<()>;

/// The single working slot, held until dropped.
#[derive(Debug)]
pub struct Working {
    _permit: OwnedSemaphorePermit,
}

impl Pools {
    /// Pools with `arriving` places and the given grace before a silent connection may be
    /// dropped.
    pub fn new(arriving: usize, grace: Duration) -> Pools {
        Pools {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    cap: arriving,
                    grace,
                    next: 0,
                    slots: Vec::new(),
                }),
                working: Arc::new(Semaphore::new(1)),
            }),
        }
    }

    /// Takes a place in "arriving", dropping the oldest silent connection past its grace
    /// if full. `None` when there is no room.
    pub fn arrive(&self) -> Option<(Arrival, Evicted)> {
        let mut st = self.state();
        if st.slots.len() >= st.cap {
            let now = Instant::now();
            let grace = st.grace;
            let oldest = st
                .slots
                .iter()
                .enumerate()
                .filter(|(_, s)| !s.spoke && now.duration_since(s.since) >= grace)
                .min_by_key(|(_, s)| s.since)
                .map(|(i, _)| i)?;
            let mut gone = st.slots.remove(oldest);
            if let Some(evict) = gone.evict.take() {
                let _ = evict.send(());
            }
        }
        let id = st.next;
        st.next += 1;
        let (evict, evicted) = oneshot::channel();
        st.slots.push(Slot {
            id,
            since: Instant::now(),
            spoke: false,
            evict: Some(evict),
        });
        Some((
            Arrival {
                id,
                pools: self.clone(),
            },
            evicted,
        ))
    }

    /// Changes the size of "arriving" (a settings reload). Connections already in it stay.
    pub fn set_arriving(&self, cap: usize) {
        self.state().cap = cap;
    }

    /// How many connections are in "arriving".
    pub fn arriving(&self) -> usize {
        self.state().slots.len()
    }

    /// Whether the working slot is taken.
    pub fn working_busy(&self) -> bool {
        self.shared.working.available_permits() == 0
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn leave(&self, id: u64) {
        self.state().slots.retain(|s| s.id != id);
    }
}

impl Arrival {
    /// The connection has sent its request: it is never dropped after this.
    pub fn spoke(&self) {
        if let Some(slot) = self
            .pools
            .state()
            .slots
            .iter_mut()
            .find(|s| s.id == self.id)
        {
            slot.spoke = true;
        }
    }

    /// Leaves "arriving" for the working slot. `None` (and the place kept) when the
    /// working slot is taken.
    pub fn to_working(&self) -> Option<Working> {
        let permit = self.pools.shared.working.clone().try_acquire_owned().ok()?;
        self.pools.leave(self.id);
        Some(Working { _permit: permit })
    }
}

impl Drop for Arrival {
    fn drop(&mut self) {
        self.pools.leave(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_millis(100);

    #[tokio::test]
    async fn arrive_until_full_then_refuse() {
        let p = Pools::new(3, Duration::from_secs(60));
        let held: Vec<_> = (0..3).map(|_| p.arrive().expect("room")).collect();
        assert_eq!(p.arriving(), 3);
        assert!(p.arrive().is_none());
        drop(held);
        assert_eq!(p.arriving(), 0);
        assert!(p.arrive().is_some());
    }

    #[tokio::test]
    async fn full_drops_oldest_silent_after_grace() {
        let p = Pools::new(2, GRACE);
        let (_a, mut a_evicted) = p.arrive().expect("a");
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (_b, mut b_evicted) = p.arrive().expect("b");
        assert!(p.arrive().is_none(), "nobody is past the grace yet");
        tokio::time::sleep(GRACE).await;
        let (_c, _) = p.arrive().expect("room made");
        assert!(a_evicted.try_recv().is_ok(), "the oldest was dropped");
        assert!(b_evicted.try_recv().is_err(), "the younger one stays");
        assert_eq!(p.arriving(), 2);
    }

    #[tokio::test]
    async fn spoken_connection_never_dropped() {
        let p = Pools::new(1, GRACE);
        let (a, mut a_evicted) = p.arrive().expect("a");
        a.spoke();
        tokio::time::sleep(GRACE * 2).await;
        assert!(p.arrive().is_none());
        assert!(a_evicted.try_recv().is_err());
    }

    #[tokio::test]
    async fn to_working_frees_arriving() {
        let p = Pools::new(1, GRACE);
        let (a, _) = p.arrive().expect("a");
        let w = a.to_working().expect("working");
        assert_eq!(p.arriving(), 0);
        assert!(p.working_busy());
        assert!(p.arrive().is_some());
        drop(a);
        assert_eq!(
            p.arriving(),
            0,
            "dropping a moved arrival frees nothing twice"
        );
        drop(w);
        assert!(!p.working_busy());
    }

    #[tokio::test]
    async fn second_working_busy() {
        let p = Pools::new(3, GRACE);
        let (a, _) = p.arrive().expect("a");
        let (b, _) = p.arrive().expect("b");
        let _w = a.to_working().expect("first");
        assert!(b.to_working().is_none());
        assert_eq!(p.arriving(), 1, "b keeps its place");
    }

    #[tokio::test]
    async fn set_arriving_applies() {
        let p = Pools::new(1, GRACE);
        let _a = p.arrive().expect("a");
        p.set_arriving(2);
        assert!(p.arrive().is_some());
    }
}
