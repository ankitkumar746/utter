//! The app's dictation flow: trigger key events in, microphone, sounds, the daemon and
//! typed output out. Pure over [`Env`], so every path is tested without a microphone,
//! a key tap or the clipboard.
//!
//! ```text
//! key ─► Ptt ─► Action ─► Flow ─► Env (mic, sounds, tap, daemon, clipboard)
//!                          ▲
//!   daemon status, result, mic failure, restore timer
//! ```

use std::time::{Duration, Instant};

use utter_core::config::{DictationLive, Output as OutputKind};
use utter_daemon::app_status::AppStatus;
use utter_daemon::dictation::{Dictated, DictationError};
use utter_daemon::supervisor::LiveText;

use crate::output::{
    Key, Output, Pasteboard, Pasted, Poster, Press, RESTORE_DELAY, Reason, Restored, clean,
};
use crate::ptt::{Action, Counts, Input, Ptt, Quick};
use crate::quick::{Mark, Moved, NotUndone, Place, SETTLE, UNDO_FOR, switches as quick, terminal};

/// How long the menu bar icon shows a failure (the reason stays in the menu until the
/// next hold), so it is seen with sounds off.
pub const FAIL_ICON: Duration = Duration::from_secs(5);

/// The longest recording sent: 5 minutes of 16 kHz audio (the daemon refuses more).
pub const MAX_SAMPLES: usize = 4_800_000;

/// A sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// Listening (Tink).
    Start,
    /// Stopped listening (Pop).
    Stop,
    /// Something went wrong (Basso).
    Fail,
}

/// Why the microphone gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicError {
    /// No input device.
    NoDevice,
    /// Microphone access is not allowed.
    Denied,
    /// Another app has the mic to itself.
    Busy,
    /// It did not finish opening in time (often Bluetooth).
    SlowStart,
    /// It sent no sound: nothing at all, or it stalled.
    NoSound,
    /// It went away: unplugged, AirPods out of range.
    Disconnected,
    /// The mic in use changed during the recording.
    Changed,
    /// It sent only exact silence (muted, or input volume at zero).
    Muted,
    /// Any other failure.
    Failed,
}

/// Why a dictation gave no text, as the menu tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Microphone problem.
    Mic(MicError),
    /// A password field has focus (macOS secure input): nothing is recorded.
    SecureInput,
    /// The daemon gave no text.
    Daemon(DictationError),
    /// The text was not typed (it is in history: Copy last transcript).
    NotDelivered(Reason),
    /// utter may not press ⌘V in this app: the text is on the clipboard for the user.
    Copied,
    /// Interrupted: locked, asleep, another user, or the key tap was lost.
    Interrupted,
    /// Typed, but the clipboard was too large or slow to save, so it was not put back.
    ClipboardNotRestored,
    /// The user threw it away before it was typed.
    Thrown,
    /// The user took it back after it was typed.
    Undone,
    /// The user wanted to take the last one back, and utter did not press ⌘Z.
    NotUndone(NotUndone),
    /// Typed, without the Return the user asked for: they did something else meanwhile, or
    /// (`None`) the key could not be pressed.
    NotSent(Option<Moved>),
}

impl Failure {
    /// Nothing went wrong with the words: told calmly, not in red and without a sound.
    pub fn calm(self) -> bool {
        matches!(
            self,
            Failure::ClipboardNotRestored
                | Failure::Copied
                | Failure::Thrown
                | Failure::Undone
                | Failure::NotUndone(_)
                | Failure::NotSent(_)
        )
    }
}

/// What the menu shows about dictation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Dictation is turned off in settings.
    Off,
    /// Waiting for the trigger key.
    Idle,
    /// Recording, waiting for the model or the microphone (no start sound yet).
    Loading,
    /// Recording, start sound played.
    Listening,
    /// Waiting for text.
    Transcribing,
    /// The last dictation failed (until the next hold).
    Failed(Failure),
}

/// What happened, besides keys.
#[derive(Debug)]
pub enum Event {
    /// A trigger key input, with macOS's counts when it happened.
    Key(Input, Counts),
    /// The daemon's status changed.
    Status(AppStatus),
    /// The daemon answered dictation `seq`.
    Transcribed(u64, Result<Dictated, DictationError>),
    /// The live words of the recording that is on; empty when they stopped.
    LiveText(LiveText),
    /// The microphone is open and recording.
    MicReady,
    /// The microphone could not open, or failed during a recording.
    MicFailed(MicError),
    /// The time of [`Env::restore_after`]'s timer `n` has come.
    RestoreDue(u64),
    /// The app has had [`SETTLE`] to take the paste of dictation `seq`.
    Settled(u64),
    /// "Undo last dictation" was chosen in the menu.
    Undo,
}

/// Everything the flow acts on.
pub trait Env {
    /// Opens the microphone and starts recording. It may also fail later, through
    /// [`Event::MicFailed`] (opening a device can take seconds). `live`: keep it ready for
    /// [`Env::live_begin`] too.
    fn mic_open(&mut self, live: bool) -> Result<(), MicError>;
    /// Stops recording: 16 kHz mono samples (what was captured before a failure too).
    fn mic_stop(&mut self) -> Result<Vec<i16>, MicError>;
    /// Stops recording and drops the audio.
    fn mic_discard(&mut self);
    /// Plays a sound.
    fn play(&mut self, sound: Sound);
    /// Whether a password field has focus (secure input on).
    fn secure_input(&self) -> bool;
    /// Whether this user's session is on screen and unlocked (read just before typing).
    fn session_ok(&self) -> bool;
    /// Asks the daemon to load the model.
    fn warm(&mut self);
    /// Asks the daemon for live words of the recording that is on, from its start, as
    /// [`Event::LiveText`]. It also loads the model. They wait until the dictations up to
    /// `after` are answered: those need the engine first.
    fn live_begin(&mut self, after: u64);
    /// Ends this recording's live words without a text: nothing will be sent.
    fn live_drop(&mut self);
    /// Sends a recording; false if the daemon's queue is full. `paste_live`: its live
    /// words are the text, if they worked.
    fn transcribe(&mut self, seq: u64, wav: Vec<u8>, paste_live: bool) -> bool;
    /// The clipboard and the key poster.
    fn output(&mut self) -> (&mut dyn Pasteboard, &dyn Poster);
    /// Sends [`Event::RestoreDue`]`(timer)` after `delay`.
    fn restore_after(&mut self, delay: Duration, timer: u64);
    /// Sends [`Event::Settled`]`(seq)` after `delay`.
    fn settle_after(&mut self, delay: Duration, seq: u64);
    /// Where the user is now.
    fn place(&self) -> Place;
}

/// A dictation's text on its way to be typed.
struct Words {
    seq: u64,
    text: String,
    /// The user asked for Return, and was here then.
    send: Option<Mark>,
}

/// The last dictation that was typed, for Return and undo.
struct Typed {
    seq: u64,
    at: Instant,
    mark: Mark,
    /// Return follows once the app has taken the paste.
    send: bool,
    /// Return was pressed.
    sent: bool,
}

/// This hold's microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// No hold.
    None,
    /// Not recording; the reason shows once the hold is confirmed.
    Refused(Failure),
    /// Recording.
    Recording {
        /// It is a dictation.
        confirmed: bool,
        /// The microphone is open.
        ready: bool,
        /// The start sound played.
        started: bool,
    },
}

/// The flow's state. Its `Debug` shows no text.
pub struct Flow {
    ptt: Ptt,
    hold: Hold,
    /// Live words for this recording, as set when it began.
    live: DictationLive,
    /// Its live words so far, as one line.
    words: String,
    status: Option<AppStatus>,
    output: Output,
    /// The last dictation the daemon took.
    sent: u64,
    /// The last dictation sent.
    seq: u64,
    /// Results up to this one are not typed (interrupted after they were sent).
    drop_upto: u64,
    /// Sent and not answered.
    waiting: Vec<u64>,
    /// Those of them the user threw away.
    thrown: Vec<u64>,
    /// Those that end with Return, and where the user was when they asked for it.
    sends: Vec<(u64, Mark)>,
    /// The last one typed, while a quick action may still need it.
    typed: Option<Typed>,
    /// How many keys utter pressed.
    presses: u32,
    /// macOS's counts at the last key event.
    counts: Counts,
    failed: Option<Failure>,
    /// When `failed` happened (for the icon); `None` before any `handle` call set it.
    failed_at: Option<Instant>,
    /// The time of the event being handled.
    now: Option<Instant>,
    /// Text that could not be typed, for "Copy last transcript" when history keeps
    /// nothing; dropped at the next confirmed dictation.
    unsent: Option<String>,
    /// The restore timer that counts (older ones are ignored).
    timer: u64,
    /// Texts waiting for the pending restore before they are typed (so a restore never
    /// lands right after another paste's ⌘V).
    queued: std::collections::VecDeque<Words>,
}

impl std::fmt::Debug for Flow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flow")
            .field("ptt", &self.ptt)
            .field("hold", &self.hold)
            .field("words", &self.words.chars().count())
            .field("seq", &self.seq)
            .field("waiting", &self.waiting)
            .field("failed", &self.failed)
            .field("unsent", &self.unsent.as_ref().map(|t| t.chars().count()))
            .field("queued", &self.queued.len())
            .finish_non_exhaustive()
    }
}

impl Default for Flow {
    fn default() -> Self {
        Flow {
            ptt: Ptt::default(),
            hold: Hold::None,
            live: DictationLive::Off,
            words: String::new(),
            status: None,
            output: Output::default(),
            sent: 0,
            seq: 0,
            drop_upto: 0,
            waiting: Vec::new(),
            thrown: Vec::new(),
            sends: Vec::new(),
            typed: None,
            presses: 0,
            counts: Counts::default(),
            failed: None,
            failed_at: None,
            now: None,
            unsent: None,
            timer: 0,
            queued: std::collections::VecDeque::new(),
        }
    }
}

impl Flow {
    /// What the menu shows.
    pub fn phase(&self) -> Phase {
        if !self.on() {
            return Phase::Off;
        }
        match self.hold {
            Hold::Recording {
                confirmed: true,
                started,
                ..
            } => {
                return if started {
                    Phase::Listening
                } else {
                    Phase::Loading
                };
            }
            Hold::None | Hold::Refused(_) | Hold::Recording { .. } => {}
        }
        if self.waiting.len() > self.thrown.len() {
            return Phase::Transcribing;
        }
        match self.failed {
            Some(f) => Phase::Failed(f),
            None => Phase::Idle,
        }
    }

    /// Whether a failure happened less than [`FAIL_ICON`] before `now`.
    pub fn recent_failure(&self, now: Instant) -> bool {
        self.failed_within(now, FAIL_ICON)
    }

    /// Whether the last dictation failed less than `window` before `now`.
    pub fn failed_within(&self, now: Instant, window: Duration) -> bool {
        self.failed_at()
            .is_some_and(|at| now.saturating_duration_since(at) < window)
    }

    /// When the last dictation failed (none once a new hold starts).
    pub fn failed_at(&self) -> Option<Instant> {
        self.failed.and(self.failed_at)
    }

    /// The live words to show: while recording, once there are any.
    pub fn live_words(&self) -> Option<&str> {
        (self.phase() == Phase::Listening && !self.words.is_empty()).then_some(&self.words)
    }

    /// Text that could not be typed (until the next dictation).
    pub fn unsent(&self) -> Option<&str> {
        self.unsent.as_deref()
    }

    /// Whether the key or a recording is on (the key watch runs fast only then).
    pub fn key_active(&self) -> bool {
        self.ptt.active()
    }

    /// Whether a tap started this recording (another tap ends it).
    pub fn latched(&self) -> bool {
        self.ptt.latched()
    }

    /// How the recording will end if the key is let go now, if not as usual.
    pub fn will(&self) -> Option<Action> {
        let recording = matches!(
            self.hold,
            Hold::Recording {
                confirmed: true,
                ..
            }
        );
        self.ptt.will().filter(|_| recording)
    }

    /// The menu is opening, by a click: whether the last dictation can be taken back.
    pub fn menu_opens(&mut self, env: &dyn Env, now: Instant) -> bool {
        if !self.on() || self.stopping() || !self.quick().control {
            return false;
        }
        if self.writing().is_some() || !self.queued.is_empty() {
            return true;
        }
        let place = env.place();
        if self.undoable(&place, now, 1).is_err() {
            return false;
        }
        if let Some(typed) = &mut self.typed {
            // The click on the menu bar icon is no reason to say "You clicked since".
            typed.mark = Mark {
                place,
                presses: self.presses,
                since: None,
            };
        }
        true
    }

    fn quick(&self) -> Quick {
        self.status
            .as_ref()
            .map_or(Quick::default(), |s| quick(&s.dictation))
    }

    /// The newest dictation still being written that will be typed.
    fn writing(&self) -> Option<u64> {
        let typed = |s: &u64| *s > self.drop_upto && !self.thrown.contains(s);
        self.waiting.iter().copied().filter(typed).max()
    }

    fn on(&self) -> bool {
        self.status.as_ref().is_none_or(|s| s.dictation.on)
    }

    fn stopping(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s.phase == utter_daemon::app_status::DaemonPhase::Stopping)
    }

    fn sounds(&self) -> bool {
        self.status.as_ref().is_none_or(|s| s.dictation.sounds)
    }

    fn loaded(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.loaded)
    }

    fn play(&self, env: &mut dyn Env, sound: Sound) {
        if self.sounds() {
            env.play(sound);
        }
    }

    fn fail(&mut self, env: &mut dyn Env, failure: Failure) {
        self.failed = Some(failure);
        self.failed_at = self.now;
        // Interrupted: the user is away (locked, asleep). The menu says why, silently.
        if failure != Failure::Interrupted && !failure.calm() {
            self.play(env, Sound::Fail);
        }
    }

    /// Handles one event.
    pub fn handle(&mut self, env: &mut dyn Env, event: Event, now: Instant) {
        self.now = Some(now);
        self.step(env, event, now);
        // A tap's recording with no microphone (refused, unplugged) has no release to end
        // it: the next tap must start a new one.
        if self.ptt.latched() && !matches!(self.hold, Hold::Recording { .. }) {
            self.ptt.reset();
            self.hold = Hold::None;
        }
        if !matches!(self.hold, Hold::Recording { .. }) {
            // Nothing said stays in memory longer than the recording.
            self.words = String::new();
        }
        if let Some(status) = &self.status {
            self.ptt.set_mode(status.dictation.mode);
            self.ptt.set_quick(quick(&status.dictation));
        }
    }

    fn step(&mut self, env: &mut dyn Env, event: Event, now: Instant) {
        match event {
            Event::Key(input, counts) => {
                self.counts = counts;
                if (!self.on() || self.stopping()) && self.hold == Hold::None {
                    return;
                }
                // A password field took focus during a recording: end it here, so what is
                // said into that field is not recorded. The lock screen has one too, perhaps
                // seen before the lock itself; locking drops the recording.
                let mut input = input;
                if input != Input::SessionLost
                    && matches!(self.hold, Hold::Recording { .. })
                    && env.secure_input()
                {
                    if !env.session_ok() {
                        input = Input::SessionLost;
                    } else if let Some(end) = self.ptt.cut() {
                        self.act(env, end);
                        if matches!(input, Input::TriggerUp | Input::KeyNotHeld) {
                            self.ptt.on(input, counts, now);
                        }
                        return;
                    } else {
                        env.mic_discard();
                        self.hold = Hold::Refused(Failure::SecureInput);
                    }
                }
                for action in self.ptt.on(input, counts, now) {
                    self.act(env, action);
                }
            }
            Event::Status(status) => {
                let was_on = self.on() && !self.stopping();
                self.status = Some(status);
                if was_on && (!self.on() || self.stopping()) {
                    self.drop_hold(env);
                }
                self.maybe_start(env);
            }
            Event::Transcribed(seq, result) => {
                self.waiting.retain(|&s| s != seq);
                let send = self.sends.iter().position(|(s, _)| *s == seq);
                let send = send.map(|i| self.sends.remove(i).1);
                let thrown = self.thrown.contains(&seq);
                self.thrown.retain(|&s| s != seq);
                if thrown || seq <= self.drop_upto {
                    return;
                }
                self.deliver(env, seq, send, result);
            }
            Event::LiveText(text) => {
                if let Hold::Recording { .. } = self.hold {
                    self.words = crate::live::shown(&text.0);
                }
            }
            Event::MicReady => {
                if let Hold::Recording { ready, .. } = &mut self.hold {
                    *ready = true;
                }
                self.maybe_start(env);
            }
            // Minutes may have been said hands-free: type what was captured.
            Event::MicFailed(e) if self.ptt.latched() => {
                if let Hold::Recording { .. } = self.hold {
                    self.hold = Hold::None;
                    let samples = env.mic_stop().unwrap_or_default();
                    self.fail(env, Failure::Mic(e));
                    // Only real sound is worth sending; else the mic's failure stands.
                    let thrown = self.ptt.will() == Some(Action::Throw);
                    if !thrown && samples.iter().any(|&s| s != 0) {
                        self.send(env, samples, None);
                    } else {
                        env.live_drop();
                    }
                }
            }
            Event::MicFailed(e) => {
                if let Hold::Recording { confirmed, .. } = self.hold {
                    env.mic_discard();
                    self.hold = Hold::Refused(Failure::Mic(e));
                    if confirmed {
                        self.fail(env, Failure::Mic(e));
                    }
                }
            }
            Event::RestoreDue(timer) => {
                if timer != self.timer {
                    return;
                }
                let (pb, _) = env.output();
                if self.output.restore(pb) == Some(Restored::NotSaved) {
                    self.fail(env, Failure::ClipboardNotRestored);
                }
                if let Some(words) = self.queued.pop_front() {
                    self.type_text(env, words);
                }
            }
            Event::Settled(seq) => self.settled(env, seq),
            Event::Undo => self.undo(env, 1),
        }
    }

    /// Before utter exits: put the user's clipboard back now.
    pub fn shutdown(&mut self, env: &mut dyn Env) {
        self.drop_hold(env);
        self.queued.clear();
        self.typed = None;
        self.drop_upto = self.seq;
        let (pb, _) = env.output();
        self.output.restore(pb);
    }

    fn drop_hold(&mut self, env: &mut dyn Env) {
        if matches!(self.hold, Hold::Recording { .. }) {
            env.mic_discard();
        }
        self.hold = Hold::None;
        self.ptt.reset();
    }

    fn act(&mut self, env: &mut dyn Env, action: Action) {
        match action {
            Action::OpenMic => {
                self.failed = None;
                self.words.clear();
                self.live = self
                    .status
                    .as_ref()
                    .map_or(DictationLive::Off, |s| crate::live::wanted(&s.dictation));
                self.hold = if env.secure_input() {
                    Hold::Refused(Failure::SecureInput)
                } else {
                    match env.mic_open(self.live != DictationLive::Off) {
                        Ok(()) => Hold::Recording {
                            confirmed: false,
                            ready: false,
                            started: false,
                        },
                        Err(e) => Hold::Refused(Failure::Mic(e)),
                    }
                };
            }
            Action::Confirm => match self.hold {
                Hold::Refused(f) => self.fail(env, f),
                Hold::Recording { ready, .. } => {
                    self.unsent = None;
                    self.hold = Hold::Recording {
                        confirmed: true,
                        ready,
                        started: false,
                    };
                    // A dictation in flight already loads the model, and a Warm would
                    // take the daemon's one queue slot from the next recording.
                    if self.live != DictationLive::Off {
                        env.live_begin(self.sent);
                    } else if !self.loaded() && self.waiting.is_empty() {
                        env.warm();
                    }
                    self.maybe_start(env);
                }
                Hold::None => {}
            },
            Action::CancelQuiet => {
                if matches!(self.hold, Hold::Recording { .. }) {
                    env.mic_discard();
                }
                self.hold = Hold::None;
            }
            Action::Discard => {
                let was = self.hold;
                if matches!(was, Hold::Recording { .. }) {
                    env.mic_discard();
                }
                self.hold = Hold::None;
                self.drop_upto = self.seq;
                if matches!(
                    was,
                    Hold::Recording {
                        confirmed: true,
                        ..
                    }
                ) {
                    self.fail(env, Failure::Interrupted);
                }
            }
            Action::Undo => self.undo(env, 0),
            Action::Throw => {
                let was = std::mem::replace(&mut self.hold, Hold::None);
                if matches!(was, Hold::Recording { .. }) {
                    env.mic_discard();
                    self.play(env, Sound::Stop);
                    self.fail(env, Failure::Thrown);
                }
            }
            Action::Stop | Action::StopSend => {
                let was = self.hold;
                self.hold = Hold::None;
                if let Hold::Recording { .. } = was {
                    // Before the microphone: closing it may take a while.
                    let send = (action == Action::StopSend).then(|| {
                        let mut mark = self.mark(env);
                        mark.place.counts = self.counts;
                        mark
                    });
                    let samples = env.mic_stop();
                    self.play(env, Sound::Stop);
                    match samples {
                        Ok(samples) => self.send(env, samples, send),
                        Err(e) => self.fail(env, Failure::Mic(e)),
                    }
                }
            }
        }
    }

    fn maybe_start(&mut self, env: &mut dyn Env) {
        if let Hold::Recording {
            confirmed: true,
            ready: true,
            started: false,
        } = self.hold
            && self.loaded()
        {
            self.hold = Hold::Recording {
                confirmed: true,
                ready: true,
                started: true,
            };
            self.play(env, Sound::Start);
        }
    }

    fn mark(&self, env: &dyn Env) -> Mark {
        Mark {
            place: env.place(),
            presses: self.presses,
            since: None,
        }
    }

    /// What the user did while dictations that end with Return were on their way.
    fn look(&mut self, place: &Place) {
        let waiting = self.sends.iter_mut().map(|(_, mark)| mark);
        let queued = self.queued.iter_mut().filter_map(|w| w.send.as_mut());
        for mark in waiting.chain(queued) {
            mark.look(place, self.presses);
        }
    }

    /// Sends a recording. `with_return`: Return follows the text, if the user is still here.
    fn send(&mut self, env: &mut dyn Env, mut samples: Vec<i16>, with_return: Option<Mark>) {
        samples.truncate(MAX_SAMPLES);
        // A working mic always picks up some sound, even in a quiet room.
        let unusable = if samples.is_empty() {
            Some(MicError::NoSound)
        } else if samples.iter().all(|&s| s == 0) {
            Some(MicError::Muted)
        } else {
            None
        };
        if let Some(e) = unusable {
            env.live_drop(); // nothing is sent, so nothing else ends them
            self.fail(env, Failure::Mic(e));
            return;
        }
        self.seq += 1;
        let paste_live = self.live == DictationLive::Paste;
        if env.transcribe(self.seq, utter_core::wav::wav_bytes(&samples), paste_live) {
            self.sent = self.seq;
            self.waiting.push(self.seq);
            self.sends.extend(with_return.map(|mark| (self.seq, mark)));
        } else {
            self.fail(env, Failure::Daemon(DictationError::Busy));
        }
    }

    fn deliver(
        &mut self,
        env: &mut dyn Env,
        seq: u64,
        send: Option<Mark>,
        result: Result<Dictated, DictationError>,
    ) {
        let text = match result {
            Ok(done) => clean(&done.text),
            Err(e) => return self.fail(env, Failure::Daemon(e)),
        };
        if text.is_empty() {
            return self.fail(env, Failure::Daemon(DictationError::Empty));
        }
        let kind = self
            .status
            .as_ref()
            .map_or(OutputKind::Type, |s| s.dictation.output);
        match kind {
            OutputKind::Clipboard => {
                self.typed = None;
                let (pb, _) = env.output();
                self.output.copy(pb, &text);
            }
            OutputKind::Type | OutputKind::TypeAndCopy => {
                let words = Words { seq, text, send };
                if self.output.restore_pending() {
                    self.queued.push_back(words);
                } else {
                    self.type_text(env, words);
                }
            }
        }
    }

    /// The app had time to take the paste of dictation `seq`: Return, if asked for.
    fn settled(&mut self, env: &mut dyn Env, seq: u64) {
        let place = env.place();
        self.look(&place);
        let presses = self.presses;
        let Some(typed) = self.typed.as_mut().filter(|t| t.seq == seq) else {
            return;
        };
        let moved = typed.mark.moved(&place, presses, 0);
        if moved.is_none() {
            // From here on every key counts, utter's own ⌘V no more.
            typed.mark.place = place;
            typed.mark.presses = presses;
        }
        if !std::mem::take(&mut typed.send) {
            return;
        }
        if moved.is_some() {
            return self.fail(env, Failure::NotSent(moved));
        }
        let sent = self.press(env, Key::Return);
        if let Some(typed) = &mut self.typed {
            typed.sent = sent;
        }
        if sent {
            env.settle_after(SETTLE, seq);
        } else {
            self.fail(env, Failure::NotSent(None));
        }
    }

    /// Presses `key`, unless the user is away or a password field has focus; whether it was
    /// sent.
    fn press(&mut self, env: &mut dyn Env, key: Key) -> bool {
        let sent =
            env.session_ok() && !env.secure_input() && env.output().1.press(key) == Press::Sent;
        if sent {
            self.pressed();
        }
        sent
    }

    /// utter pressed a key.
    fn pressed(&mut self) {
        self.presses = self.presses.wrapping_add(1);
        self.ptt.pressed();
    }

    /// Whether ⌘Z would take back the last dictation, and only that. `clicks`: how many the
    /// user made to ask for it.
    fn undoable(&self, place: &Place, now: Instant, clicks: u32) -> Result<(), NotUndone> {
        let typed = self.typed.as_ref().ok_or(NotUndone::Nothing)?;
        let app = typed.mark.place.app.as_ref();
        if app.is_some_and(|(_, id)| terminal(id)) {
            Err(NotUndone::Terminal)
        } else if typed.sent {
            Err(NotUndone::Sent)
        } else if now.saturating_duration_since(typed.at) > UNDO_FOR {
            Err(NotUndone::TooLate)
        } else {
            match typed.mark.moved(place, self.presses, clicks) {
                Some(moved) => Err(NotUndone::Moved(moved)),
                None => Ok(()),
            }
        }
    }

    /// Takes back the last dictation: never typed if it is still being written, else ⌘Z.
    fn undo(&mut self, env: &mut dyn Env, clicks: u32) {
        if let Some(seq) = self.writing() {
            self.thrown.push(seq);
            return self.fail(env, Failure::Thrown);
        }
        if self.queued.pop_back().is_some() {
            return self.fail(env, Failure::Thrown);
        }
        let now = self.now.unwrap_or_else(Instant::now);
        let told = match self.undoable(&env.place(), now, clicks) {
            Err(why) => Failure::NotUndone(why),
            Ok(()) => {
                self.typed = None;
                if self.press(env, Key::Undo) {
                    Failure::Undone
                } else {
                    Failure::NotUndone(NotUndone::NotPressed)
                }
            }
        };
        self.fail(env, told);
    }

    /// Types `text` now, unless the user is away or a password field has focus (read
    /// just before ⌘V: focus may have moved while it was transcribed).
    fn type_text(&mut self, env: &mut dyn Env, words: Words) {
        let Words { seq, text, send } = words;
        self.typed = None;
        if !env.session_ok() {
            return self.fail(env, Failure::Interrupted);
        }
        if env.secure_input() {
            self.unsent = Some(text);
            return self.fail(env, Failure::SecureInput);
        }
        let on = send.is_some() || self.quick() != Quick::default();
        let before = on.then(|| self.mark(env));
        if let Some(now) = &before {
            self.look(&now.place);
        }
        let (pb, post) = env.output();
        let keep = self
            .status
            .as_ref()
            .is_some_and(|s| s.dictation.output == OutputKind::TypeAndCopy);
        let pasted = if keep {
            self.output.paste_and_keep(pb, post, &text)
        } else {
            self.output.paste(pb, post, &text)
        };
        match pasted {
            Pasted::Typed => {
                self.timer += 1;
                env.restore_after(RESTORE_DELAY, self.timer);
                self.pressed();
                let Some(mark) = before else { return };
                let presses = mark.presses;
                let moved = send.as_ref().and_then(|s| s.moved(&mark.place, presses, 0));
                self.typed = Some(Typed {
                    seq,
                    at: self.now.unwrap_or_else(Instant::now),
                    mark,
                    send: send.is_some() && moved.is_none(),
                    sent: false,
                });
                env.settle_after(SETTLE, seq);
                if moved.is_some() {
                    self.fail(env, Failure::NotSent(moved));
                }
            }
            Pasted::OnClipboard(_) => self.fail(env, Failure::Copied),
            Pasted::NotDelivered(reason) => {
                self.unsent = Some(text);
                self.fail(env, Failure::NotDelivered(reason));
            }
        }
    }
}

#[cfg(test)]
mod tests;
