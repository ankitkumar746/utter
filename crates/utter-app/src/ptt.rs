//! The trigger key, as a pure state machine: inputs from the key tap, the key watchdog
//! and the session poller go in with the time and macOS's count of key presses; what to do
//! comes out. No clock, thread or macOS call here, so every rule is a table test.
//!
//! ```text
//! Hold (the default):
//!   Idle --down--> Pending --TAP, no other key--> Held --up--> Idle (Stop)
//!                   |  up / other key: CancelQuiet     |  other key < GRACE: CancelQuiet
//!                   |                                  |  MAX_HOLD: Stop, then wait for up
//!   any: SessionLost / TapDisabled -> Discard;  KeyNotHeld -> Stop (Held) / CancelQuiet
//!
//! Tap (a clean tap: down and up within TAP_MAX, no other key or click):
//!   Idle --clean tap--> Latched --clean tap--> Idle (Stop)
//!                         |  MAX_HOLD: Stop;  SessionLost: Discard
//!                         |  TapDisabled: keeps recording;  TapGone: Stop
//! ```
//!
//! Quick actions (each only while its switch is on): the dictation key let go with Shift down
//! ends in StopSend, with Control down in Throw; Control + a short tap is Undo. Their keys
//! joining a recording are then no "other key".
//!
//! "Other key" is another modifier, or the count of key presses having moved: utter never
//! receives an ordinary key's event.

use std::time::{Duration, Instant};

pub use utter_core::config::DictationMode as Mode;

/// A press shorter than this is a tap, not a dictation (hold mode).
pub const TAP: Duration = Duration::from_millis(250);
/// A press longer than this is not a tap (tap mode).
pub const TAP_MAX: Duration = Duration::from_millis(500);
/// Another key within this time after the press means a shortcut (⌥←): cancelled.
pub const GRACE: Duration = Duration::from_secs(1);
/// The contract's longest recording: it is stopped here.
pub const MAX_HOLD: Duration = Duration::from_secs(300);

/// Shift or Control let go this long before the dictation key still counts: nobody lets go of
/// two keys at the same instant.
pub const LET_GO: Duration = Duration::from_millis(300);

/// Shift and Control, on either side of the keyboard: which are down, or which do more than
/// they do in other apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Quick {
    /// Shift: press Return after the words.
    pub shift: bool,
    /// Control: throw the words away.
    pub control: bool,
}

impl Quick {
    /// Which of these keys of an event the user holds, not a program: down on the `keyboard`
    /// now, or in the event `before` (the keyboard may be a moment ahead of its events).
    pub fn held(self, keyboard: Quick, before: Quick) -> Quick {
        Quick {
            shift: self.shift && (keyboard.shift || before.shift),
            control: self.control && (keyboard.control || before.control),
        }
    }
}

/// Shift or Control since the trigger went down, or since it went down itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Side {
    /// When it was let go.
    up: Option<Instant>,
    /// macOS's counts at the start, and whether they moved while it was down: then it is part
    /// of a shortcut or a click, and asks utter for nothing.
    from: Counts,
    used: bool,
    /// How many keys utter pressed itself since: macOS may count those too.
    ours: u32,
}

impl Side {
    /// Whether the user pressed another key or clicked since the start.
    fn moved(&self, now: Counts) -> bool {
        self.from.clicks != now.clicks || now.keys.wrapping_sub(self.from.keys) > self.ours
    }
}

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The trigger key went down.
    TriggerDown,
    /// The trigger key went up.
    TriggerUp,
    /// Another modifier key went down.
    OtherKey,
    /// Which of Shift and Control are down now. Comes before the trigger's own inputs too, so
    /// a release nobody saw is never taken for a key still down.
    Quick(Quick),
    /// macOS switched the key tap off: the release may never be seen.
    TapDisabled,
    /// The key tap is gone for good.
    TapGone,
    /// The watchdog found the trigger key not held although no release was seen.
    KeyNotHeld,
    /// The screen locked, the Mac slept or another user took over.
    SessionLost,
    /// Time passed (timers and the watchdog).
    Tick,
}

/// macOS's running counts, read when an input happened. Numbers only: never which key, nor
/// where a click was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Ordinary keys pressed.
    pub keys: u32,
    /// Mouse buttons pressed.
    pub clicks: u32,
}

/// What to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start recording (words before the start sound are kept).
    OpenMic,
    /// It is a dictation: load the model; the start sound plays once it is loaded.
    Confirm,
    /// Not a dictation: close the microphone, drop the audio, no sound.
    CancelQuiet,
    /// The dictation ended: close the microphone and transcribe.
    Stop,
    /// As `Stop`, and press Return after the words.
    StopSend,
    /// The user threw the dictation away: close the microphone, drop the audio.
    Throw,
    /// Take back the last dictation.
    Undo,
    /// Interrupted (locked, asleep, tap lost): close the microphone, drop the audio.
    Discard,
}

/// A press being watched for other keys: when it began and the counts then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Press {
    down: Instant,
    counts: Counts,
    /// Control was down already, and does more.
    control: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// Hold mode: down, not yet a dictation.
    Pending(Press),
    /// Hold mode: a dictation; `grace` while another key still cancels it.
    Held {
        press: Press,
        grace: bool,
    },
    /// Hold mode: stopped at MAX_HOLD; the key is still down.
    WaitRelease,
    /// Tap mode: the first tap's key is down; not recording.
    Arming(Press),
    /// Tap mode: recording. `press` while the key is down for what may be the last tap.
    Latched {
        since: Instant,
        press: Option<Press>,
    },
}

/// The trigger key's state.
#[derive(Debug)]
pub struct Ptt {
    state: State,
    mode: Mode,
    /// Which of Shift and Control do more.
    quick: Quick,
    /// Which of them are down.
    down: Quick,
    shift: Side,
    control: Side,
    /// When they were last told.
    told: Option<Instant>,
}

impl Default for Ptt {
    fn default() -> Self {
        Ptt::new(Mode::Hold)
    }
}

impl Ptt {
    /// Waiting for the key, in `mode`.
    pub fn new(mode: Mode) -> Ptt {
        Ptt {
            state: State::Idle,
            mode,
            quick: Quick::default(),
            down: Quick::default(),
            shift: Side::default(),
            control: Side::default(),
            told: None,
        }
    }

    /// Changes which of Shift and Control do more, unless the key or a recording is on.
    pub fn set_quick(&mut self, quick: Quick) {
        if !self.active() {
            self.quick = quick;
        }
    }

    /// How the recording would end if the trigger key were let go now, if not as usual: for
    /// the capsule, while Shift or Control is down.
    pub fn will(&self) -> Option<Action> {
        if !matches!(self.state, State::Held { .. } | State::Latched { .. }) {
            None
        } else if self.quick.control && self.down.control && !self.control.used {
            Some(Action::Throw)
        } else if self.quick.shift && self.down.shift && !self.shift.used {
            Some(Action::StopSend)
        } else {
            None
        }
    }

    /// Changes the mode, unless the key or a recording is on (try again after).
    pub fn set_mode(&mut self, mode: Mode) {
        if !self.active() {
            self.mode = mode;
        }
    }

    /// Whether the key or a recording is on (including after MAX_HOLD stopped a hold).
    pub fn active(&self) -> bool {
        self.state != State::Idle
    }

    /// Whether the microphone should be recording.
    pub fn recording(&self) -> bool {
        matches!(
            self.state,
            State::Pending(_) | State::Held { .. } | State::Latched { .. }
        )
    }

    /// Whether a tap started this recording, so no release will end it.
    pub fn latched(&self) -> bool {
        matches!(self.state, State::Latched { .. })
    }

    /// utter pressed a key itself, for an earlier dictation.
    pub fn pressed(&mut self) {
        self.shift.ours += 1;
        self.control.ours += 1;
    }

    /// Forgets the recording (the microphone failed), keeping the mode.
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }

    /// Ends a dictation whose key or tap has not ended it: `Stop` to type it, `Throw` if that
    /// is what the user is asking for. `None`: not yet a dictation, or nothing records. A key
    /// still held is waited for, so its release starts and ends nothing.
    pub fn cut(&mut self) -> Option<Action> {
        let throws = self.will() == Some(Action::Throw);
        let next = match self.state {
            State::Held { .. } => State::WaitRelease,
            State::Latched { .. } => State::Idle,
            _ => return None,
        };
        self.state = next;
        Some(if throws { Action::Throw } else { Action::Stop })
    }

    /// Feeds one input with macOS's counts when it happened; returns the actions, in order.
    pub fn on(&mut self, input: Input, counts: Counts, now: Instant) -> Vec<Action> {
        for (side, down) in [
            (&mut self.shift, self.down.shift),
            (&mut self.control, self.down.control),
        ] {
            side.used |= down && side.moved(counts);
        }
        let throws = self.will() == Some(Action::Throw);
        let input = match input {
            Input::Quick(down) if !self.joined(down, counts, now) => return vec![],
            Input::Quick(_) => Input::OtherKey,
            input => input,
        };
        let watched = match self.state {
            State::Pending(press)
            | State::Held { press, grace: true }
            | State::Arming(press)
            | State::Latched {
                press: Some(press), ..
            } => Some(press),
            _ => None,
        };
        // A lost session or tap matters more than the key.
        let lost = matches!(
            input,
            Input::SessionLost | Input::TapDisabled | Input::TapGone
        );
        let input = match watched {
            Some(press) if !lost && self.disturbed(press.counts, counts) => Input::OtherKey,
            _ => input,
        };
        let let_go = matches!(input, Input::TriggerUp | Input::KeyNotHeld);
        if input == Input::TriggerDown {
            let start = Side {
                from: counts,
                ..Side::default()
            };
            (self.shift, self.control) = (start, start);
        }
        if let_go && let Some(actions) = self.undo(counts, now) {
            self.state = State::Idle;
            return actions;
        }
        let press = Press {
            down: now,
            counts,
            control: self.quick.control && self.down.control,
        };
        let (next, mut actions) = match self.mode {
            Mode::Hold => hold(self.state, input, press),
            Mode::Tap => tap(self.state, input, press),
        };
        self.state = next;
        for action in &mut actions {
            if let_go && *action == Action::Stop {
                *action = self.ending();
            } else if throws && *action == Action::Stop {
                // Stopped by utter (the longest recording) while the capsule says "Throw away".
                *action = Action::Throw;
            }
        }
        actions
    }

    /// Notes which of Shift and Control are down; whether that is another key, as for a
    /// shortcut, because one that went down does nothing more.
    fn joined(&mut self, down: Quick, counts: Counts, now: Instant) -> bool {
        self.told = Some(now);
        let was = std::mem::replace(&mut self.down, down);
        for (side, was, down) in [
            (&mut self.shift, was.shift, down.shift),
            (&mut self.control, was.control, down.control),
        ] {
            if was && !down {
                side.up = Some(now);
            } else if down && !was {
                *side = Side {
                    from: counts,
                    ..Side::default()
                };
            }
        }
        let shift = down.shift && !was.shift;
        let control = down.control && !was.control;
        // ⌥⇧ and ⌃⌥ alone are shortcuts too: they must not start a tap's recording.
        let arming = matches!(self.state, State::Arming(_));
        (shift && (arming || !self.quick.shift)) || (control && (arming || !self.quick.control))
    }

    /// How a recording ends whose key was let go just now.
    fn ending(&self) -> Action {
        // Told with the trigger's own release. A key first seen up then was let go at a time
        // nobody knows: not "just now".
        let just = |up: Option<Instant>| {
            up.zip(self.told)
                .is_some_and(|(up, told)| up < told && told.duration_since(up) <= LET_GO)
        };
        let asks = |down: bool, side: Side| !side.used && (down || just(side.up));
        // Control wins: nothing typed is easier to put right than something sent.
        if self.quick.control && asks(self.down.control, self.control) {
            Action::Throw
        } else if self.quick.shift && asks(self.down.shift, self.shift) {
            Action::StopSend
        } else {
            Action::Stop
        }
    }

    /// What to do if this release of the trigger ends Control + a short tap.
    fn undo(&self, counts: Counts, now: Instant) -> Option<Vec<Action>> {
        let held = |p: Press| now.duration_since(p.down);
        match self.state {
            State::Pending(p) if p.control && p.counts == counts && held(p) < TAP => {
                Some(vec![Action::CancelQuiet, Action::Undo])
            }
            State::Arming(p) if p.control && p.counts == counts && held(p) <= TAP_MAX => {
                Some(vec![Action::Undo])
            }
            _ => None,
        }
    }
}

impl Ptt {
    /// Whether something else was pressed since. Clicks matter only to a tap (⌘-click): a
    /// hold may begin with a click into the text field.
    fn disturbed(&self, then: Counts, now: Counts) -> bool {
        then.keys != now.keys || (self.mode == Mode::Tap && then.clicks != now.clicks)
    }
}

fn hold(state: State, input: Input, at: Press) -> (State, Vec<Action>) {
    use Action::*;
    let now = at.down;
    match (state, input) {
        (State::Idle, Input::TriggerDown) => (State::Pending(at), vec![OpenMic]),
        // Released past the tap limit before a Tick confirmed it: still a dictation
        // (Ticks may lag; a short "yes" must not be lost).
        (State::Pending(p), Input::TriggerUp | Input::KeyNotHeld)
            if now.duration_since(p.down) >= TAP =>
        {
            (State::Idle, vec![Confirm, Stop])
        }
        (State::Pending(_), Input::TriggerUp | Input::OtherKey | Input::KeyNotHeld) => {
            (State::Idle, vec![CancelQuiet])
        }
        (State::Pending(press), Input::Tick) if now.duration_since(press.down) >= TAP => {
            (State::Held { press, grace: true }, vec![Confirm])
        }
        (State::Held { grace: true, .. }, Input::OtherKey) => (State::Idle, vec![CancelQuiet]),
        (State::Held { press, grace }, Input::Tick) => {
            let held = now.duration_since(press.down);
            if held >= MAX_HOLD {
                (State::WaitRelease, vec![Stop])
            } else {
                let grace = grace && held < GRACE;
                (State::Held { press, grace }, vec![])
            }
        }
        (State::Held { .. }, Input::TriggerUp | Input::KeyNotHeld) => (State::Idle, vec![Stop]),
        (
            State::Pending(_) | State::Held { .. },
            Input::TapDisabled | Input::TapGone | Input::SessionLost,
        ) => (State::Idle, vec![Discard]),
        (State::WaitRelease, Input::TriggerUp | Input::KeyNotHeld | Input::SessionLost) => {
            (State::Idle, vec![])
        }
        (state, _) => (state, vec![]),
    }
}

fn tap(state: State, input: Input, at: Press) -> (State, Vec<Action>) {
    use Action::*;
    let now = at.down;
    let clean = |p: Press| now.duration_since(p.down) <= TAP_MAX;
    match (state, input) {
        (State::Idle, Input::TriggerDown) => (State::Arming(at), vec![]),
        (State::Arming(p), Input::TriggerUp | Input::KeyNotHeld) if clean(p) => (
            State::Latched {
                since: now,
                press: None,
            },
            vec![OpenMic, Confirm],
        ),
        (State::Arming(_), Input::Tick | Input::TriggerDown) => (state, vec![]),
        (State::Arming(_), _) => (State::Idle, vec![]),
        (State::Latched { .. }, Input::SessionLost) => (State::Idle, vec![Discard]),
        (State::Latched { .. }, Input::TapGone) => (State::Idle, vec![Stop]),
        (State::Latched { since, .. }, Input::Tick) if now.duration_since(since) >= MAX_HOLD => {
            (State::Idle, vec![Stop])
        }
        (State::Latched { since, press: None }, Input::TriggerDown) => (
            State::Latched {
                since,
                press: Some(at),
            },
            vec![],
        ),
        (State::Latched { press: Some(p), .. }, Input::TriggerUp | Input::KeyNotHeld)
            if clean(p) =>
        {
            (State::Idle, vec![Stop])
        }
        // A long press, a shortcut, or a tap macOS cut off: not a tap, keep recording.
        (
            State::Latched { since, .. },
            Input::TriggerUp | Input::KeyNotHeld | Input::OtherKey | Input::TapDisabled,
        ) => (State::Latched { since, press: None }, vec![]),
        (state, _) => (state, vec![]),
    }
}

#[cfg(test)]
mod tests {
    use super::Action::*;
    use super::Input::*;
    use super::*;
    use crate::ptt::Quick;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Runs `steps` (input, ms after the start) and returns every step's actions.
    fn run(steps: &[(Input, u64)]) -> (Ptt, Vec<Vec<Action>>) {
        let t0 = Instant::now();
        let mut p = Ptt::default();
        let out = steps
            .iter()
            .map(|&(i, ms)| p.on(i, Counts::default(), t0 + MS(ms)))
            .collect();
        (p, out)
    }

    #[test]
    fn a_hold_records_from_the_press_and_is_confirmed_at_the_tap_limit() {
        let (p, out) = run(&[(TriggerDown, 0), (Tick, 200), (Tick, 250)]);
        assert_eq!(out[0], [OpenMic]);
        assert_eq!(out[1], [], "not yet a dictation");
        assert_eq!(out[2], [Confirm]);
        assert!(p.recording());
    }

    #[test]
    fn a_tap_shorter_than_the_limit_is_cancelled_quietly() {
        let (p, out) = run(&[(TriggerDown, 0), (TriggerUp, 249)]);
        assert_eq!(out[1], [CancelQuiet]);
        assert!(!p.recording());
    }

    #[test]
    fn another_key_in_the_first_second_is_a_shortcut_not_a_dictation() {
        let (_, before) = run(&[(TriggerDown, 0), (OtherKey, 100)]);
        assert_eq!(before[1], [CancelQuiet]);
        let (p, after) = run(&[(TriggerDown, 0), (Tick, 250), (OtherKey, 900)]);
        assert_eq!(after[2], [CancelQuiet]);
        assert!(!p.recording());
    }

    #[test]
    fn after_the_first_second_other_keys_change_nothing() {
        let (p, out) = run(&[
            (TriggerDown, 0),
            (Tick, 250),
            (Tick, 999),
            (Tick, 1000),
            (OtherKey, 1500),
            (Tick, 1600),
        ]);
        assert!(out[2..].iter().all(Vec::is_empty), "{out:?}");
        assert!(p.recording());
    }

    fn keys(keys: u32) -> Counts {
        Counts { keys, clicks: 0 }
    }

    #[test]
    fn a_click_with_the_key_is_not_a_tap_but_does_not_cancel_a_hold() {
        let t0 = Instant::now();
        let c = |clicks| Counts { keys: 0, clicks };
        let mut p = Ptt::new(Mode::Tap);
        p.on(TriggerDown, c(1), t0);
        assert_eq!(p.on(TriggerUp, c(2), t0 + MS(200)), [], "⌘-click");
        assert!(!p.active());
        p.on(TriggerDown, c(2), t0 + MS(1000));
        p.on(TriggerUp, c(2), t0 + MS(1100));
        p.on(TriggerDown, c(5), t0 + MS(9000));
        assert_eq!(p.on(TriggerUp, c(6), t0 + MS(9200)), []);
        assert!(p.recording(), "⌘-click while recording");
        let mut p = Ptt::new(Mode::Hold);
        p.on(TriggerDown, c(1), t0);
        assert_eq!(p.on(Tick, c(2), t0 + MS(300)), [Confirm]);
    }

    /// Like [`run`], with macOS's count of key presses at each step.
    fn run_counted(mode: Mode, steps: &[(Input, u32, u64)]) -> (Ptt, Vec<Vec<Action>>) {
        let t0 = Instant::now();
        let mut p = Ptt::new(mode);
        let out = steps
            .iter()
            .map(|&(i, n, ms)| p.on(i, keys(n), t0 + MS(ms)))
            .collect();
        (p, out)
    }

    #[test]
    fn a_key_press_counted_in_the_first_second_cancels_a_hold() {
        // Seen at a tick before and after the dictation is confirmed, and at the release.
        let (_, early) = run_counted(Mode::Hold, &[(TriggerDown, 7, 0), (Tick, 8, 100)]);
        assert_eq!(early[1], [CancelQuiet]);
        let (_, late) = run_counted(
            Mode::Hold,
            &[(TriggerDown, 7, 0), (Tick, 7, 250), (Tick, 8, 900)],
        );
        assert_eq!(late[2], [CancelQuiet]);
        let (_, up) = run_counted(Mode::Hold, &[(TriggerDown, 7, 0), (TriggerUp, 9, 300)]);
        assert_eq!(up[1], [CancelQuiet], "a quick shortcut between ticks");
    }

    #[test]
    fn keys_counted_before_the_press_or_after_the_first_second_do_not_matter() {
        let (p, out) = run_counted(
            Mode::Hold,
            &[
                (Tick, 3, 0),
                (TriggerDown, 7, 10),
                (Tick, 7, 260),
                (Tick, 7, 1010),
                (Tick, 12, 1500),
                (TriggerUp, 13, 3000),
            ],
        );
        assert_eq!(out[1], [OpenMic]);
        assert_eq!(out[4], []);
        assert_eq!(out[5], [Stop]);
        assert!(!p.active());
    }

    #[test]
    fn the_count_may_wrap_around() {
        let (_, out) = run_counted(Mode::Hold, &[(TriggerDown, u32::MAX, 0), (Tick, 0, 100)]);
        assert_eq!(out[1], [CancelQuiet]);
    }

    #[test]
    fn a_lost_session_discards_even_if_a_key_was_counted() {
        let (_, out) = run_counted(
            Mode::Hold,
            &[(TriggerDown, 1, 0), (Tick, 1, 250), (SessionLost, 2, 400)],
        );
        assert_eq!(out[2], [Discard]);
    }

    fn tap_run(steps: &[(Input, u64)]) -> (Ptt, Vec<Vec<Action>>) {
        let steps: Vec<_> = steps.iter().map(|&(i, ms)| (i, 0, ms)).collect();
        run_counted(Mode::Tap, &steps)
    }

    #[test]
    fn tap_mode_starts_at_the_first_release_and_stops_at_the_second() {
        let (p, out) = tap_run(&[
            (TriggerDown, 0),
            (TriggerUp, 100),
            (Tick, 150),
            (KeyNotHeld, 200),
            (TriggerUp, 220),
        ]);
        assert_eq!(out[0], [], "the mic stays off until it is a tap");
        assert_eq!(out[1], [OpenMic, Confirm]);
        assert!(out[2..].iter().all(Vec::is_empty), "{out:?}");
        assert!(p.recording() && p.latched());
        let (p, out) = tap_run(&[
            (TriggerDown, 0),
            (TriggerUp, 100),
            (TriggerDown, 60_000),
            (TriggerUp, 60_100),
        ]);
        assert_eq!(out[2], []);
        assert_eq!(out[3], [Stop]);
        assert!(!p.active());
    }

    #[test]
    fn a_long_press_is_not_a_tap() {
        let (p, out) = tap_run(&[(TriggerDown, 0), (Tick, 300), (TriggerUp, 501)]);
        assert!(out.iter().all(Vec::is_empty), "{out:?}");
        assert!(!p.active());
        let (p, out) = tap_run(&[
            (TriggerDown, 0),
            (TriggerUp, 100),
            (TriggerDown, 5000),
            (TriggerUp, 5501),
        ]);
        assert_eq!(out[3], []);
        assert!(p.recording(), "still recording");
    }

    #[test]
    fn a_shortcut_neither_starts_nor_stops_a_tap_recording() {
        let (p, out) = run_counted(Mode::Tap, &[(TriggerDown, 1, 0), (TriggerUp, 2, 100)]);
        assert_eq!(out[1], []);
        assert!(!p.active());
        let (p, out) = run_counted(
            Mode::Tap,
            &[
                (TriggerDown, 1, 0),
                (TriggerUp, 1, 100),
                // Typing while it records is fine.
                (Tick, 9, 2000),
                (TriggerDown, 9, 5000),
                (Tick, 10, 5050),
                (TriggerUp, 10, 5100),
                (TriggerDown, 10, 6000),
                (OtherKey, 10, 6020),
                (TriggerUp, 10, 6100),
            ],
        );
        assert!(out[2..].iter().all(Vec::is_empty), "{out:?}");
        assert!(p.recording());
    }

    #[test]
    fn tap_mode_stops_at_the_longest_recording_and_the_next_tap_starts_again() {
        let (p, out) = tap_run(&[
            (TriggerDown, 0),
            (TriggerUp, 100),
            (Tick, 300_000),
            (Tick, 300_100),
            (TriggerDown, 301_000),
            (TriggerUp, 301_100),
        ]);
        assert_eq!(out[2], []);
        assert_eq!(out[3], [Stop]);
        assert_eq!(out[5], [OpenMic, Confirm]);
        assert!(p.recording());
    }

    #[test]
    fn tap_mode_keeps_recording_when_the_key_tap_is_remade_and_stops_when_it_is_gone() {
        let start = [(TriggerDown, 0), (TriggerUp, 100)];
        let (p, out) = tap_run(&[start[0], start[1], (TapDisabled, 5000)]);
        assert_eq!(out[2], []);
        assert!(p.recording());
        let (p, out) = tap_run(&[start[0], start[1], (TapGone, 5000)]);
        assert_eq!(out[2], [Stop], "what was said is not lost");
        assert!(!p.active());
        let (p, out) = tap_run(&[start[0], start[1], (SessionLost, 5000)]);
        assert_eq!(out[2], [Discard]);
        assert!(!p.active());
    }

    #[test]
    fn the_mode_changes_only_between_dictations() {
        let t0 = Instant::now();
        let mut p = Ptt::new(Mode::Tap);
        p.on(TriggerDown, keys(0), t0);
        p.on(TriggerUp, keys(0), t0 + MS(100));
        p.set_mode(Mode::Hold);
        p.on(TriggerDown, keys(0), t0 + MS(5000));
        assert_eq!(
            p.on(TriggerUp, keys(0), t0 + MS(5100)),
            [Stop],
            "still tap mode"
        );
        p.set_mode(Mode::Hold);
        assert_eq!(p.on(TriggerDown, keys(0), t0 + MS(9000)), [OpenMic]);
    }

    const NONE: Quick = Quick {
        shift: false,
        control: false,
    };
    const SHIFT: Input = Input::Quick(Quick {
        shift: true,
        control: false,
    });
    const CONTROL: Input = Input::Quick(Quick {
        shift: false,
        control: true,
    });
    const BOTH: Input = Input::Quick(Quick {
        shift: true,
        control: true,
    });
    const UP: Input = Input::Quick(NONE);

    /// Every action of `steps` in `mode` with these switches, in one list, and the state after.
    fn quick(mode: Mode, shift: bool, control: bool, steps: &[(Input, u64)]) -> (Ptt, Vec<Action>) {
        let t0 = Instant::now();
        let mut p = Ptt::new(mode);
        p.set_quick(Quick { shift, control });
        let mut done = vec![];
        for &(input, ms) in steps {
            // The trigger's own event tells them again, as in `keys.rs`.
            if matches!(input, TriggerDown | TriggerUp | KeyNotHeld) {
                done.extend(p.on(Input::Quick(p.down), Counts::default(), t0 + MS(ms)));
            }
            done.extend(p.on(input, Counts::default(), t0 + MS(ms)));
        }
        (p, done)
    }

    #[test]
    fn shift_with_a_key_or_a_click_was_for_something_else() {
        // ⌥⇧ and a click held for a second, and a shortcut in the middle of a dictation.
        for key in [SHIFT, CONTROL] {
            for moved in [Counts { keys: 0, clicks: 1 }, Counts { keys: 1, clicks: 0 }] {
                let t0 = Instant::now();
                let mut p = Ptt::new(Mode::Hold);
                p.set_quick(Quick {
                    shift: true,
                    control: true,
                });
                let mut on = |i, c, ms| p.on(i, c, t0 + MS(ms));
                on(TriggerDown, Counts::default(), 0);
                on(Tick, Counts::default(), 250);
                on(Tick, Counts::default(), 1100);
                on(key, Counts::default(), 2000);
                on(Tick, moved, 2100);
                on(key, moved, 2900);
                assert_eq!(on(TriggerUp, moved, 2900), [Stop], "{key:?} {moved:?}");
                assert_eq!(p.will(), None);
            }
        }
    }

    #[test]
    fn a_programs_shift_is_not_the_users_and_a_fast_release_is_not_lost() {
        let on = Quick {
            shift: true,
            control: true,
        };
        assert_eq!(on.held(NONE, NONE), NONE, "a program holds them");
        assert_eq!(on.held(on, NONE), on);
        assert_eq!(on.held(NONE, on), on, "let go just after the trigger key");
        assert_eq!(NONE.held(on, on), NONE);
    }

    #[test]
    fn a_release_first_seen_with_the_triggers_is_not_just_now() {
        let steps = [
            (TriggerDown, 0),
            (Tick, 250),
            (SHIFT, 1500),
            (UP, 3000),
            (TriggerUp, 3000),
        ];
        assert_eq!(
            quick(Mode::Hold, true, true, &steps).1,
            [OpenMic, Confirm, Stop]
        );
    }

    #[test]
    fn what_is_being_thrown_away_is_never_typed_when_utter_ends_it() {
        let hold = [(TriggerDown, 0), (Tick, 250), (Tick, 1000), (CONTROL, 2000)];
        let steps = [&hold[..], &[(Tick, 300_000)]].concat();
        let (_, done) = quick(Mode::Hold, true, true, &steps);
        assert_eq!(done, [OpenMic, Confirm, Throw]);
        let (mut p, _) = quick(Mode::Hold, true, true, &hold);
        assert_eq!(p.cut(), Some(Throw));
        let (mut p, _) = quick(Mode::Hold, true, true, &hold[..3]);
        assert_eq!(p.cut(), Some(Stop));
    }

    #[test]
    fn shift_or_control_at_the_release_says_how_a_hold_ends() {
        let start = [(TriggerDown, 0), (Tick, 250)];
        for (keys, end) in [
            (vec![(SHIFT, 2000), (TriggerUp, 3000)], StopSend),
            (vec![(CONTROL, 2000), (TriggerUp, 3000)], Throw),
            (vec![(BOTH, 2000), (TriggerUp, 3000)], Throw),
            // Joining in the first second is no shortcut then.
            (vec![(SHIFT, 400), (TriggerUp, 3000)], StopSend),
            // Let go just before the trigger key, and too long before it.
            (vec![(SHIFT, 2000), (UP, 2700), (TriggerUp, 3000)], StopSend),
            (vec![(CONTROL, 2000), (UP, 2700), (TriggerUp, 3000)], Throw),
            (vec![(SHIFT, 2000), (UP, 2699), (TriggerUp, 3000)], Stop),
            (
                vec![(BOTH, 2000), (SHIFT, 2100), (TriggerUp, 3000)],
                StopSend,
            ),
            // The watch saw the release first.
            (vec![(SHIFT, 2000), (KeyNotHeld, 3000)], StopSend),
            (vec![(TriggerUp, 3000)], Stop),
        ] {
            let steps = [&start[..], &keys].concat();
            let (p, done) = quick(Mode::Hold, true, true, &steps);
            assert_eq!(done, [OpenMic, Confirm, end], "{keys:?}");
            assert!(!p.active());
        }
        // Held from before the trigger key, and confirmed only at the release.
        let (_, done) = quick(
            Mode::Hold,
            true,
            true,
            &[(SHIFT, 0), (TriggerDown, 100), (TriggerUp, 700)],
        );
        assert_eq!(done, [OpenMic, Confirm, StopSend]);
    }

    #[test]
    fn a_switch_that_is_off_changes_nothing() {
        for (shift, control, key) in [(false, true, SHIFT), (true, false, CONTROL)] {
            let (_, early) = quick(
                Mode::Hold,
                shift,
                control,
                &[(TriggerDown, 0), (Tick, 250), (key, 400)],
            );
            assert_eq!(early, [OpenMic, Confirm, CancelQuiet], "a shortcut");
            let (_, late) = quick(
                Mode::Hold,
                shift,
                control,
                &[
                    (TriggerDown, 0),
                    (Tick, 250),
                    (Tick, 1000),
                    (key, 2000),
                    (TriggerUp, 3000),
                ],
            );
            assert_eq!(late, [OpenMic, Confirm, Stop]);
        }
    }

    #[test]
    fn only_the_users_own_release_sends_or_throws_away() {
        let start = [(TriggerDown, 0), (Tick, 250), (Tick, 1000), (SHIFT, 2000)];
        let steps = [&start[..], &[(Tick, 300_000), (TriggerUp, 301_000)]].concat();
        let (_, done) = quick(Mode::Hold, true, true, &steps);
        assert_eq!(done, [OpenMic, Confirm, Stop], "the longest recording");
        let steps = [&start[..], &[(SessionLost, 3000)]].concat();
        let (_, done) = quick(Mode::Hold, true, true, &steps);
        assert_eq!(done, [OpenMic, Confirm, Discard]);
    }

    #[test]
    fn an_ordinary_key_still_makes_it_a_shortcut() {
        // ⌥⇧←, and ⌃⌥← as window tools have it.
        for key in [SHIFT, CONTROL] {
            let t0 = Instant::now();
            let mut p = Ptt::new(Mode::Hold);
            p.set_quick(Quick {
                shift: true,
                control: true,
            });
            p.on(key, keys(1), t0);
            p.on(TriggerDown, keys(1), t0 + MS(10));
            assert_eq!(p.on(TriggerUp, keys(2), t0 + MS(150)), [CancelQuiet]);
        }
    }

    #[test]
    fn control_and_a_short_tap_takes_back_the_last_one() {
        let tap = [(CONTROL, 0), (TriggerDown, 100), (TriggerUp, 200)];
        let (p, done) = quick(Mode::Hold, false, true, &tap);
        assert_eq!(done, [OpenMic, CancelQuiet, Undo]);
        assert!(!p.active());
        let (p, done) = quick(Mode::Tap, false, true, &tap);
        assert_eq!(done, [Undo], "and records nothing");
        assert!(!p.active());
        // Switched off, or Control joining after the trigger key.
        let (_, done) = quick(Mode::Hold, true, false, &tap);
        assert_eq!(done, [OpenMic, CancelQuiet]);
        let late = [(TriggerDown, 0), (CONTROL, 50), (TriggerUp, 200)];
        let (_, done) = quick(Mode::Hold, true, true, &late);
        assert_eq!(done, [OpenMic, CancelQuiet]);
        let (p, done) = quick(Mode::Tap, true, true, &late);
        assert_eq!(done, [], "⌃⌥ alone starts no recording");
        assert!(!p.active());
        // With a click in between it was for another app.
        let t0 = Instant::now();
        let mut p = Ptt::new(Mode::Hold);
        p.set_quick(Quick {
            shift: false,
            control: true,
        });
        let c = |clicks| Counts { keys: 0, clicks };
        p.on(CONTROL, c(1), t0);
        p.on(TriggerDown, c(1), t0 + MS(100));
        assert_eq!(p.on(TriggerUp, c(2), t0 + MS(200)), [CancelQuiet]);
    }

    #[test]
    fn the_last_tap_says_how_a_taps_recording_ends() {
        let start = [(TriggerDown, 0), (TriggerUp, 100)];
        for (key, end) in [(SHIFT, StopSend), (CONTROL, Throw), (UP, Stop)] {
            let before = [(key, 4900), (TriggerDown, 5000), (TriggerUp, 5100)];
            let during = [(TriggerDown, 5000), (key, 5050), (TriggerUp, 5100)];
            for last in [before, during] {
                let steps = [&start[..], &last].concat();
                let (p, done) = quick(Mode::Tap, true, true, &steps);
                assert_eq!(done, [OpenMic, Confirm, end], "{last:?}");
                assert!(!p.active());
            }
        }
        // Capital letters typed while it records end nothing.
        let steps = [&start[..], &[(SHIFT, 3000), (UP, 3100)]].concat();
        let (p, done) = quick(Mode::Tap, true, true, &steps);
        assert_eq!(done, [OpenMic, Confirm]);
        assert!(p.recording());
    }

    #[test]
    fn the_capsule_knows_how_it_will_end_while_the_key_is_down() {
        let start = [(TriggerDown, 0), (Tick, 250)];
        for (key, will) in [
            (UP, None),
            (SHIFT, Some(StopSend)),
            (CONTROL, Some(Throw)),
            (BOTH, Some(Throw)),
        ] {
            let steps = [&start[..], &[(key, 2000)]].concat();
            assert_eq!(quick(Mode::Hold, true, true, &steps).0.will(), will);
            let steps = [&start[..], &[(Tick, 1000), (key, 2000)]].concat();
            assert_eq!(quick(Mode::Hold, false, false, &steps).0.will(), None);
        }
        assert_eq!(quick(Mode::Hold, true, true, &[(SHIFT, 0)]).0.will(), None);
    }

    #[test]
    fn a_release_stops() {
        let (_, early) = run(&[(TriggerDown, 0), (Tick, 250), (TriggerUp, 600)]);
        assert_eq!(early[2], [Stop]);
        let (p, late) = run(&[
            (TriggerDown, 0),
            (Tick, 250),
            (Tick, 1000),
            (TriggerUp, 3000),
        ]);
        assert_eq!(late[3], [Stop]);
        assert!(!p.recording());
    }

    #[test]
    fn the_longest_hold_is_stopped_and_the_later_release_does_nothing() {
        let (p, out) = run(&[
            (TriggerDown, 0),
            (Tick, 250),
            (Tick, 1000),
            (Tick, 299_999),
            (Tick, 300_000),
            (Tick, 300_200),
            (TriggerUp, 301_000),
            (TriggerDown, 302_000),
        ]);
        assert_eq!(out[3], []);
        assert_eq!(out[4], [Stop]);
        assert_eq!(out[5], []);
        assert_eq!(out[6], [], "already stopped");
        assert_eq!(out[7], [OpenMic], "the next hold works");
        assert!(p.recording());
    }

    #[test]
    fn a_lost_session_or_tap_discards_the_audio() {
        for lost in [SessionLost, TapDisabled, TapGone] {
            let (_, pending) = run(&[(TriggerDown, 0), (lost, 100)]);
            assert_eq!(pending[1], [Discard], "{lost:?}");
            let (_, held) = run(&[(TriggerDown, 0), (Tick, 250), (lost, 500)]);
            assert_eq!(held[2], [Discard], "{lost:?}");
            let (p, later) = run(&[(TriggerDown, 0), (Tick, 250), (Tick, 1000), (lost, 2000)]);
            assert_eq!(later[3], [Discard], "{lost:?}");
            assert!(!p.recording());
        }
    }

    #[test]
    fn a_release_the_tap_missed_is_found_by_the_watchdog() {
        let (_, pending) = run(&[(TriggerDown, 0), (KeyNotHeld, 200)]);
        assert_eq!(pending[1], [CancelQuiet]);
        let (p, held) = run(&[
            (TriggerDown, 0),
            (Tick, 250),
            (Tick, 1000),
            (KeyNotHeld, 1200),
        ]);
        assert_eq!(held[3], [Stop]);
        assert!(!p.recording());
    }

    #[test]
    fn a_lost_session_and_a_missing_key_in_one_tick_discard() {
        // The session is checked before the key, so waking from sleep never transcribes.
        let (p, out) = run(&[
            (TriggerDown, 0),
            (Tick, 250),
            (SessionLost, 5000),
            (KeyNotHeld, 5000),
        ]);
        assert_eq!(out[2], [Discard]);
        assert_eq!(out[3], []);
        assert!(!p.recording());
    }

    #[test]
    fn stray_inputs_while_idle_or_repeated_presses_change_nothing() {
        let (p, idle) = run(&[
            (Tick, 0),
            (TriggerUp, 10),
            (OtherKey, 20),
            (KeyNotHeld, 30),
            (SessionLost, 40),
            (TapDisabled, 50),
        ]);
        assert!(idle.iter().all(Vec::is_empty), "{idle:?}");
        assert!(!p.recording());
        let (p, again) = run(&[
            (TriggerDown, 0),
            (TriggerDown, 100),
            (Tick, 250),
            (TriggerDown, 400),
        ]);
        assert_eq!(again[1], []);
        assert_eq!(again[2], [Confirm]);
        assert_eq!(again[3], []);
        assert!(p.recording());
    }

    #[test]
    fn after_a_discard_the_next_hold_works() {
        let (p, out) = run(&[
            (TriggerDown, 0),
            (Tick, 250),
            (SessionLost, 500),
            (TriggerUp, 600),
            (TriggerDown, 9000),
        ]);
        assert_eq!(out[3], []);
        assert_eq!(out[4], [OpenMic]);
        assert!(p.recording());
    }

    #[test]
    fn a_release_past_the_tap_limit_is_a_dictation_even_without_a_tick() {
        let (p, out) = run(&[(TriggerDown, 0), (TriggerUp, 600)]);
        assert_eq!(out[1], [Confirm, Stop]);
        assert!(!p.active());
    }

    #[test]
    fn the_watchdog_past_the_tap_limit_is_a_dictation_too() {
        let (_, out) = run(&[(TriggerDown, 0), (KeyNotHeld, 600)]);
        assert_eq!(out[1], [Confirm, Stop]);
    }
}
