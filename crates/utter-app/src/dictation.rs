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

use crate::output::{Output, Pasteboard, Pasted, Poster, RESTORE_DELAY, Reason, Restored, clean};
use crate::ptt::{Action, Counts, Input, Ptt};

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
    waiting: u32,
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
    queued: std::collections::VecDeque<String>,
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
            waiting: 0,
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
        if self.waiting > 0 {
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
        // Interrupted: the user is away (locked, asleep); ClipboardNotRestored and
        // Copied: the dictation worked. The menu says why, silently.
        if !matches!(
            failure,
            Failure::Interrupted | Failure::ClipboardNotRestored | Failure::Copied
        ) {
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
        }
    }

    fn step(&mut self, env: &mut dyn Env, event: Event, now: Instant) {
        match event {
            Event::Key(input, counts) => {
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
                    } else if self.ptt.cut() {
                        self.act(env, Action::Stop);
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
                self.waiting = self.waiting.saturating_sub(1);
                if seq <= self.drop_upto {
                    return;
                }
                self.deliver(env, result);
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
                    if samples.iter().any(|&s| s != 0) {
                        self.send(env, samples);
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
                if let Some(text) = self.queued.pop_front() {
                    self.type_text(env, text);
                }
            }
        }
    }

    /// Before utter exits: put the user's clipboard back now.
    pub fn shutdown(&mut self, env: &mut dyn Env) {
        self.drop_hold(env);
        self.queued.clear();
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
                    } else if !self.loaded() && self.waiting == 0 {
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
            Action::Stop => {
                let was = self.hold;
                self.hold = Hold::None;
                if let Hold::Recording { .. } = was {
                    let samples = env.mic_stop();
                    self.play(env, Sound::Stop);
                    match samples {
                        Ok(samples) => self.send(env, samples),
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

    fn send(&mut self, env: &mut dyn Env, mut samples: Vec<i16>) {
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
            self.waiting += 1;
        } else {
            self.fail(env, Failure::Daemon(DictationError::Busy));
        }
    }

    fn deliver(&mut self, env: &mut dyn Env, result: Result<Dictated, DictationError>) {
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
                let (pb, _) = env.output();
                self.output.copy(pb, &text);
            }
            OutputKind::Type | OutputKind::TypeAndCopy if self.output.restore_pending() => {
                self.queued.push_back(text)
            }
            OutputKind::Type | OutputKind::TypeAndCopy => self.type_text(env, text),
        }
    }

    /// Types `text` now, unless the user is away or a password field has focus (read
    /// just before ⌘V: focus may have moved while it was transcribed).
    fn type_text(&mut self, env: &mut dyn Env, text: String) {
        if !env.session_ok() {
            return self.fail(env, Failure::Interrupted);
        }
        if env.secure_input() {
            self.unsent = Some(text);
            return self.fail(env, Failure::SecureInput);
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
