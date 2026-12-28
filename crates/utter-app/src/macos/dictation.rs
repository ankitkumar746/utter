//! Runs the dictation flow on the main thread with the real parts: the key tap, the
//! watch, the microphone, the daemon channel, the clipboard and the sounds. Every event
//! is handed to the main queue, so the flow runs on one thread only.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use tokio::sync::{mpsc, oneshot, watch};
use utter_daemon::app_status::{AppStatus, DictationSettings};
use utter_daemon::dictation::{DictationError, DictationMsg, LiveStart, LiveWords, live_words};
use utter_daemon::supervisor::LiveText;

use super::awake::Awake;
use super::keytap::{self, TapError, TriggerKey};
use super::mic::{Feed, Mic};
use super::pasteboard::General;
use super::post::{Keys, Went};
use super::{session, sounds};
use crate::dictation::{Env, Event, FAIL_ICON, Flow, MicError, Sound};
use crate::indicator::{self, Show};
use crate::menu::{Dictation as MenuDictation, Pane};
use crate::other_app::{Answer, App, Offer, Offers};
use crate::output::{Pasteboard, Poster};
use crate::permissions::{self, Grant, Permissions};
use crate::ptt::{Counts, Input};
use crate::quick::Place;

/// The shortest time between two changes of the live words.
const WORDS_PAUSE: Duration = Duration::from_millis(50);

/// The daemon's channels for dictations and for live words.
#[derive(Debug)]
pub struct Channels {
    /// Dictations.
    pub dictation: mpsc::Sender<DictationMsg>,
    /// Live words.
    pub live: mpsc::Sender<LiveStart>,
}

/// Passes live words on until they end. The main thread gets one text at a time, however
/// fast they come, so they can never hold up the key or the screen lock.
async fn show_words(id: u64, texts: &mut watch::Receiver<LiveText>) {
    let mut last = String::new();
    while texts.changed().await.is_ok() {
        let text = crate::live::shown(&texts.borrow_and_update().0);
        if text == last {
            continue;
        }
        last.clone_from(&text);
        let (taken, done) = oneshot::channel();
        mic_event(id, Event::LiveText(LiveText(text)), move || {
            let _ = taken.send(());
        });
        let _ = done.await;
        tokio::time::sleep(WORDS_PAUSE).await;
    }
}

struct MacEnv {
    mic: Mic,
    /// The recording's number, and its live words before [`Env::live_begin`].
    recording: u64,
    live_ready: Option<(LiveWords, LiveStart, oneshot::Receiver<()>)>,
    /// Its live words. Dropping them stops them.
    live: Option<LiveWords>,
    /// The last dictation the daemon answered.
    answered: watch::Sender<u64>,
    to: Channels,
    rt: tokio::runtime::Handle,
    pasteboard: General,
    keys: Keys,
}

impl Env for MacEnv {
    fn mic_open(&mut self, live: bool) -> Result<(), MicError> {
        self.live = None;
        self.live_ready = None;
        let mut feed: Option<Feed> = None;
        if live {
            let (mut to_engine, words, start) = live_words();
            // Dropped with the feed, or here when the live words fell behind.
            let (open, stopped) = oneshot::channel::<()>();
            let mut open = Some(open);
            feed = Some(Box::new(move |piece| {
                let on = to_engine.send(piece);
                if !on {
                    open = None;
                }
                on && open.is_some()
            }));
            self.live_ready = Some((words, start, stopped));
        }
        self.recording = self.mic.open(feed);
        Ok(())
    }
    fn mic_stop(&mut self) -> Result<Vec<i16>, MicError> {
        self.live_ready = None;
        let samples = self.mic.stop();
        if !samples.as_ref().is_ok_and(|s| !s.is_empty()) {
            self.live = None; // nothing will be sent
        }
        samples
    }
    fn live_drop(&mut self) {
        self.live_ready = None;
        self.live = None;
    }
    fn mic_discard(&mut self) {
        self.live_ready = None;
        self.live = None;
        self.mic.discard();
    }
    fn play(&mut self, sound: Sound) {
        sounds::play(sound);
    }
    fn secure_input(&self) -> bool {
        session::session().secure_input
    }
    fn session_ok(&self) -> bool {
        let s = session::session();
        s.on_console && !s.locked
    }
    fn warm(&mut self) {
        let _ = self.to.dictation.try_send(DictationMsg::Warm);
    }
    fn live_begin(&mut self, after: u64) {
        let Some((words, start, stopped)) = self.live_ready.take() else {
            return;
        };
        let (id, mut texts) = (self.recording, words.texts.clone());
        self.live = Some(words);
        let to = self.to.live.clone();
        let mut answered = self.answered.subscribe();
        self.rt.spawn(async move {
            if answered.wait_for(|seq| *seq >= after).await.is_err()
                || to.send(start).await.is_err()
            {
                return; // utter is stopping
            }
            tokio::select! {
                () = show_words(id, &mut texts) => {}
                // The microphone's side gave up (it fell too far behind).
                _ = stopped => {}
            }
            // Over: while the recording goes on, the capsule shows bars again.
            mic_event(id, Event::LiveText(LiveText::default()), || {});
        });
    }
    fn transcribe(&mut self, seq: u64, wav: Vec<u8>, paste_live: bool) -> bool {
        let (reply, answer) = oneshot::channel();
        let msg = DictationMsg::Transcribe {
            audio: Arc::from(wav),
            live: self.live.take().map(|words| words.end(paste_live)),
            reply,
        };
        if self.to.dictation.try_send(msg).is_err() {
            return false;
        }
        let answered = self.answered.clone();
        self.rt.spawn(async move {
            let result = answer.await.unwrap_or(Err(DictationError::ShuttingDown));
            answered.send_replace(seq);
            send(Event::Transcribed(seq, result));
        });
        true
    }
    fn output(&mut self) -> (&mut dyn Pasteboard, &dyn Poster) {
        (&mut self.pasteboard, &self.keys)
    }
    fn restore_after(&mut self, delay: Duration, timer: u64) {
        super::indicator::after_main(delay, move || send(Event::RestoreDue(timer)));
    }
    fn settle_after(&mut self, delay: Duration, seq: u64) {
        super::indicator::after_main(delay, move || send(Event::Settled(seq)));
    }
    fn place(&self) -> Place {
        let front = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication();
        Place {
            app: front.map(|app| {
                let id = app.bundleIdentifier();
                let id = id.map(|id| id.to_string()).unwrap_or_default();
                (app.processIdentifier(), id)
            }),
            counts: session::counts(),
        }
    }
}

struct Running {
    flow: Flow,
    env: MacEnv,
    /// The trigger key, as the tap and the watch know it.
    key: TriggerKey,
    /// Where permissions.json goes, and what it last said.
    state_dir: PathBuf,
    granted: Option<Permissions>,
    /// The watch runs fast while a hold is on.
    active: Arc<AtomicBool>,
    /// The watch thread, woken when a hold starts.
    watch: Option<std::thread::Thread>,
    /// The dictation settings last applied.
    settings: DictationSettings,
    /// Keeps the screen awake while a tap's recording runs.
    awake: Option<Awake>,
    /// The failure whose message timer is set.
    message_for: Option<Instant>,
    /// The app the last dictation could not be pasted in, for the menu.
    other_app: Option<App>,
    /// The apps utter offered to add.
    offers: Offers,
}

thread_local! {
    static RUNNING: RefCell<Option<Running>> = const { RefCell::new(None) };
}

/// The key tap gave up (macOS switched it off too often, or access was taken away).
static TAP_STOPPED: AtomicBool = AtomicBool::new(false);

/// What the microphone did in recording `id`, ignored when that one is already over.
/// `then` runs after it, on the main thread.
fn mic_event(id: u64, event: Event, then: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        let current = RUNNING.with(|r| {
            r.borrow()
                .as_ref()
                .is_some_and(|r| r.env.mic.is_current(id))
        });
        if current {
            handle(event);
        }
        then();
    });
}

/// Hands `event` to the flow on the main thread (from any thread).
fn send(event: Event) {
    DispatchQueue::main().exec_async(move || handle(event));
}

/// Hands a key input over with the time it happened: the main thread may be busy.
fn send_key(input: Input, counts: Counts) {
    let at = Instant::now();
    DispatchQueue::main().exec_async(move || {
        // Shift and Control are measured against each other only, so theirs may lag behind.
        let at = matches!(input, Input::Quick(_)).then_some(at);
        handle_at(Event::Key(input, counts), at);
    });
}

fn handle(event: Event) {
    handle_at(event, None);
}

/// `at`: when it happened, if not now.
fn handle_at(event: Event, at: Option<Instant>) {
    // A modifier pressed for something else, with no key or recording on: nothing to do.
    if let Event::Key(input @ (Input::OtherKey | Input::Quick(_)), counts) = event
        && RUNNING.with(|r| r.borrow().as_ref().is_some_and(|r| !r.flow.key_active()))
    {
        // Shift and Control are only noted, for the dictation key that may follow.
        if let Input::Quick(_) = input {
            RUNNING.with(|r| {
                if let Some(r) = r.borrow_mut().as_mut() {
                    let at = at.unwrap_or_else(Instant::now);
                    r.flow.handle(&mut r.env, Event::Key(input, counts), at);
                }
            });
        }
        return;
    }
    let mut offer = None;
    let failed_now = RUNNING.with(|r| {
        let mut r = r.borrow_mut();
        let r = r.as_mut()?;
        let now = Instant::now();
        let was_recent = r.flow.recent_failure(now);
        let was_active = r.flow.key_active();
        r.flow.handle(&mut r.env, event, at.unwrap_or(now));
        match r.env.keys.take_went() {
            Some(Went::Sent(app)) => {
                r.other_app = None;
                if let Some(app) = app {
                    r.offers.pasted(&app.id);
                }
            }
            Some(Went::NotIn(app)) => {
                // Only to someone who chose some apps: the others copy on purpose.
                if let Some(app) = &app
                    && super::app_access::some_app()
                {
                    offer = r
                        .offers
                        .dictated(&app.id, !super::ask::offer_open())
                        .map(|which| (app.clone(), which));
                }
                r.other_app = app;
            }
            None => {}
        }
        let active = r.flow.key_active();
        r.active.store(active, Ordering::SeqCst);
        if !r.flow.latched() {
            r.awake = None;
        } else if r.awake.is_none() {
            r.awake = Some(Awake::begin());
        }
        if !active {
            r.key.set(r.settings.key);
        }
        if active
            && !was_active
            && let Some(w) = &r.watch
        {
            w.unpark();
        }
        // Every event: the first microphone prompt is often answered after the hold
        // ended (three cheap reads; the file is rewritten only on a change).
        r.refresh_permissions();
        // A new failure: its message ends after the set time.
        let failed_at = r.flow.failed_at();
        let new_message =
            indicator::new_message(failed_at, r.message_for).then_some(r.settings.message_for);
        r.message_for = failed_at;
        Some((!was_recent && r.flow.recent_failure(now), new_message))
    });
    let (failed_now, new_message) = match failed_now {
        Some((f, m)) => (Some(f), m),
        None => (None, None),
    };
    super::tray::refresh();
    refresh_indicator();
    if let Some((app, which)) = offer {
        let name = app.name.clone();
        super::ask::offer(&name, which, move |answer| {
            offer_answered(&app, which, answer)
        });
    }
    if let Some(after) = new_message {
        super::indicator::after_main(after, refresh_indicator);
    }
    if failed_now == Some(true) {
        // Calm the icon down once the failure is no longer recent.
        super::indicator::after_main(FAIL_ICON, super::tray::refresh);
    }
}

/// The user answered the offer to let utter paste in `app`; `None`: its window could not
/// be shown (main thread).
fn offer_answered(app: &App, which: Offer, answer: Option<Answer>) {
    RUNNING.with(|r| {
        if let Ok(mut r) = r.try_borrow_mut()
            && let Some(r) = r.as_mut()
        {
            match answer {
                Some(answer) if answer.never => r.offers.never(&app.id),
                Some(_) => {}
                None => r.offers.not_shown(&app.id, which),
            }
        }
    });
    if answer.is_some_and(|a| a.open) {
        super::tray::open_pane(Pane::Accessibility);
    }
}

/// Shows dictation's state in the floating capsule (main thread).
fn refresh_indicator() {
    let hidden = (Show::Hidden, String::new());
    let (what, words) = if TAP_STOPPED.load(Ordering::SeqCst) {
        hidden
    } else {
        RUNNING.with(|r| match r.try_borrow().ok().as_deref() {
            Some(Some(r)) if r.settings.indicator => {
                let words = r.flow.live_words();
                let what = indicator::show(
                    Some(r.flow.phase()),
                    r.flow.failed_within(Instant::now(), r.settings.message_for),
                    words.is_some(),
                    r.flow.will(),
                );
                (what, words.unwrap_or_default().to_owned())
            }
            _ => hidden,
        })
    };
    super::indicator::set(what, &words, refresh_indicator);
}

/// The menu's dictation side now (main thread). Before dictation starts, or when it
/// could not: no phase.
pub fn menu_state() -> MenuDictation {
    if TAP_STOPPED.load(Ordering::SeqCst) {
        return MenuDictation {
            phase: None,
            keys: objc2_core_graphics::CGPreflightListenEventAccess(),
            ..MenuDictation::default()
        };
    }
    RUNNING.with(|r| match r.borrow().as_ref() {
        Some(r) => MenuDictation {
            phase: Some(r.flow.phase()),
            latched: r.flow.latched(),
            recent_failure: r.flow.recent_failure(Instant::now()),
            unsent: r.flow.unsent().is_some(),
            keys: objc2_core_graphics::CGPreflightListenEventAccess(),
            microphone: r
                .granted
                .as_ref()
                .is_none_or(|g| g.microphone != Grant::Denied),
            post: r
                .granted
                .as_ref()
                .is_none_or(|g| g.post_events != Grant::Denied),
            chosen_apps: super::app_access::available(),
            other_app: r.other_app.as_ref().map(|app| app.name.clone()),
            mic: r.env.mic.name(),
        },
        None => MenuDictation {
            phase: None,
            keys: objc2_core_graphics::CGPreflightListenEventAccess(),
            ..MenuDictation::default()
        },
    })
}

/// What macOS grants utter now. Never prompts.
pub(crate) fn granted() -> Permissions {
    use handy_recorder::Permission;
    let yes_no = |on: bool| if on { Grant::Allowed } else { Grant::Denied };
    Permissions {
        pid: std::process::id(),
        build: utter_core::FULL_VERSION.to_owned(),
        microphone: match handy_recorder::permission_status() {
            Permission::Granted => Grant::Allowed,
            Permission::Denied => Grant::Denied,
            Permission::NotDetermined => Grant::NotAsked,
            _ => Grant::Unknown,
        },
        // macOS only says granted or not (not whether it has asked).
        input_monitoring: yes_no(objc2_core_graphics::CGPreflightListenEventAccess()),
        // In every app, or in the apps the user chose (macOS 27.3).
        post_events: yes_no(
            objc2_core_graphics::CGPreflightPostEventAccess() || super::app_access::some_app(),
        ),
    }
}

impl Running {
    /// Rewrites permissions.json when a grant changed (for `utter status`/doctor).
    fn refresh_permissions(&mut self) {
        let now = granted();
        if self.granted.as_ref() != Some(&now) {
            let _ = permissions::write(&self.state_dir, &now);
            self.granted = Some(now);
        }
    }
}

/// Starts dictation. Main thread only, after the menu bar icon is up. Fails if macOS
/// refuses the key tap (no Input Monitoring).
pub fn start(
    first: &AppStatus,
    to: Channels,
    rt: tokio::runtime::Handle,
    state_dir: PathBuf,
) -> Result<(), TapError> {
    let _ = permissions::write(&state_dir, &granted());
    // No prompt here: `utter setup` asks for every permission before utter starts, and
    // the menu's fix line opens Settings (user, 2026-12-12).
    let key = TriggerKey::new(first.dictation.key);
    keytap::start(key.clone(), Arc::new(send_key), |_why| {
        // The key no longer works; the menu says dictation needs access or a restart.
        // A hold is dropped; a tap's recording is typed.
        TAP_STOPPED.store(true, Ordering::SeqCst);
        send(Event::Key(Input::TapGone, Counts::default()));
    })?;
    let mic = Mic::start(
        Arc::new(|id| mic_event(id, Event::MicReady, || {})),
        Arc::new(|id, e| mic_event(id, Event::MicFailed(e), || {})),
    );
    // Built now, hidden, inside the menu's crash guard (a crash here turns the menu bar
    // app off for the next start, rather than at every dictation).
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        super::indicator::install(mtm, mic.level());
        super::indicator::set_capturable(first.dictation.capturable);
    }
    let active = Arc::new(AtomicBool::new(false));
    let watch = session::watch(active.clone(), key.clone(), |input, counts| {
        send_key(input, counts);
    });
    let mut running = Running {
        flow: Flow::default(),
        env: MacEnv {
            mic,
            recording: 0,
            live_ready: None,
            live: None,
            answered: watch::Sender::new(0),
            to,
            rt,
            pasteboard: General,
            keys: Keys::default(),
        },
        key,
        active,
        watch,
        offers: Offers::load(&state_dir),
        other_app: None,
        state_dir,
        granted: None,
        settings: first.dictation,
        awake: None,
        message_for: None,
    };
    running.refresh_permissions();
    running.flow.handle(
        &mut running.env,
        Event::Status(first.clone()),
        Instant::now(),
    );
    RUNNING.with(|r| *r.borrow_mut() = Some(running));
    super::tray::refresh();
    Ok(())
}

/// The daemon's status changed (main thread).
pub fn status(next: &AppStatus) {
    RUNNING.with(|r| {
        if let Ok(mut r) = r.try_borrow_mut()
            && let Some(r) = r.as_mut()
        {
            r.settings = next.dictation;
        }
    });
    super::indicator::set_capturable(next.dictation.capturable);
    handle(Event::Status(next.clone()));
}

/// Text that could not be typed, for "Copy last transcript" (main thread).
pub fn unsent() -> Option<String> {
    RUNNING.with(|r| {
        r.borrow()
            .as_ref()
            .and_then(|r| r.flow.unsent().map(str::to_owned))
    })
}

/// The menu is opening, by a click: whether "Undo last dictation" can work (main thread).
pub fn menu_opens() -> bool {
    RUNNING.with(|r| match r.try_borrow_mut().ok().as_deref_mut() {
        Some(Some(r)) => r.flow.menu_opens(&r.env, Instant::now()),
        _ => false,
    })
}

/// "Undo last dictation" was chosen; done once the menu is gone.
pub fn undo() {
    send(Event::Undo);
}

/// Before utter exits (main thread): drop any hold and put the clipboard back.
pub fn shutdown() {
    RUNNING.with(|r| {
        if let Some(r) = r.borrow_mut().as_mut() {
            r.flow.shutdown(&mut r.env);
        }
    });
    super::indicator::set(Show::Hidden, "", refresh_indicator);
}
