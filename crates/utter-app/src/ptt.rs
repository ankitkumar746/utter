//! Push-to-talk on Right Option, as a pure state machine: inputs from the key tap, the
//! key watchdog and the session poller go in with the time; what to do comes out. No
//! clock, thread or macOS call here, so every rule is a table test.
//!
//! ```text
//!   Idle --down--> Pending --TAP, no other key--> Held --up--> Idle (Stop)
//!                   |  up / other key: CancelQuiet     |  other key < GRACE: CancelQuiet
//!                   |                                  |  MAX_HOLD: Stop, then wait for up
//!   any: SessionLost / TapDisabled -> Discard;  KeyNotHeld -> Stop (Held) / CancelQuiet
//! ```

use std::time::{Duration, Instant};

/// A press shorter than this is a tap, not a dictation.
pub const TAP: Duration = Duration::from_millis(250);
/// Another key within this time after the press means a shortcut (⌥←): cancelled.
pub const GRACE: Duration = Duration::from_secs(1);
/// The contract's longest recording: the hold is stopped here.
pub const MAX_HOLD: Duration = Duration::from_secs(300);
/// How often the watchdog checks the key is really still held.
pub const WATCHDOG: Duration = Duration::from_millis(200);

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Right Option went down.
    TriggerDown,
    /// Right Option went up.
    TriggerUp,
    /// Another key was pressed (seen only while the short KeyDown tap is on).
    OtherKey,
    /// macOS switched the key tap off: the release may never be seen.
    TapDisabled,
    /// The watchdog found Right Option not held although no release was seen.
    KeyNotHeld,
    /// The screen locked, the Mac slept or another user took over.
    SessionLost,
    /// Time passed (timers and the watchdog).
    Tick,
}

/// What to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start recording (words before the start sound are kept).
    OpenMic,
    /// The hold is a dictation: load the model; the start sound plays once it is loaded.
    Confirm,
    /// Not a dictation: close the microphone, drop the audio, no sound.
    CancelQuiet,
    /// The dictation ended: close the microphone and transcribe.
    Stop,
    /// Interrupted (locked, asleep, tap lost): close the microphone, drop the audio.
    Discard,
    /// Turn the short KeyDown tap on or off (on only during the first second).
    KeyDownTap(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// Down, not yet a dictation.
    Pending {
        down: Instant,
    },
    /// A dictation; `grace` while the KeyDown tap is still on.
    Held {
        down: Instant,
        grace: bool,
    },
    /// Stopped at MAX_HOLD; the key is still down.
    WaitRelease,
}

/// The push-to-talk state.
#[derive(Debug)]
pub struct Ptt {
    state: State,
}

impl Default for Ptt {
    fn default() -> Self {
        Ptt { state: State::Idle }
    }
}

impl Ptt {
    /// Whether the key is down for a hold (including after MAX_HOLD stopped it).
    pub fn active(&self) -> bool {
        self.state != State::Idle
    }

    /// Whether the microphone should be recording.
    pub fn recording(&self) -> bool {
        matches!(self.state, State::Pending { .. } | State::Held { .. })
    }

    /// Feeds one input; returns the actions, in order.
    pub fn on(&mut self, input: Input, now: Instant) -> Vec<Action> {
        use Action::*;
        let (next, actions) = match (self.state, input) {
            (State::Idle, Input::TriggerDown) => (
                State::Pending { down: now },
                vec![OpenMic, KeyDownTap(true)],
            ),
            // Released past the tap limit before a Tick confirmed it: still a dictation
            // (Ticks may lag; a short "yes" must not be lost).
            (State::Pending { down }, Input::TriggerUp | Input::KeyNotHeld)
                if now.duration_since(down) >= TAP =>
            {
                (State::Idle, vec![Confirm, Stop, KeyDownTap(false)])
            }
            (State::Pending { .. }, Input::TriggerUp | Input::OtherKey | Input::KeyNotHeld) => {
                (State::Idle, vec![CancelQuiet, KeyDownTap(false)])
            }
            (State::Pending { down }, Input::Tick) if now.duration_since(down) >= TAP => {
                (State::Held { down, grace: true }, vec![Confirm])
            }
            (State::Held { grace, .. }, Input::OtherKey) if grace => {
                (State::Idle, vec![CancelQuiet, KeyDownTap(false)])
            }
            (State::Held { down, grace }, Input::Tick) => {
                let held = now.duration_since(down);
                if held >= MAX_HOLD {
                    (State::WaitRelease, with_tap_off(grace, Stop))
                } else if grace && held >= GRACE {
                    (State::Held { down, grace: false }, vec![KeyDownTap(false)])
                } else {
                    (self.state, vec![])
                }
            }
            (State::Held { grace, .. }, Input::TriggerUp | Input::KeyNotHeld) => {
                (State::Idle, with_tap_off(grace, Stop))
            }
            (State::Pending { .. }, Input::TapDisabled | Input::SessionLost) => {
                (State::Idle, vec![Discard, KeyDownTap(false)])
            }
            (State::Held { grace, .. }, Input::TapDisabled | Input::SessionLost) => {
                (State::Idle, with_tap_off(grace, Discard))
            }
            (State::WaitRelease, Input::TriggerUp | Input::KeyNotHeld | Input::SessionLost) => {
                (State::Idle, vec![])
            }
            (state, _) => (state, vec![]),
        };
        self.state = next;
        actions
    }
}

fn with_tap_off(grace: bool, last: Action) -> Vec<Action> {
    if grace {
        vec![last, Action::KeyDownTap(false)]
    } else {
        vec![last]
    }
}

#[cfg(test)]
mod tests {
    use super::Action::*;
    use super::Input::*;
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Runs `steps` (input, ms after the start) and returns every step's actions.
    fn run(steps: &[(Input, u64)]) -> (Ptt, Vec<Vec<Action>>) {
        let t0 = Instant::now();
        let mut p = Ptt::default();
        let out = steps.iter().map(|&(i, ms)| p.on(i, t0 + MS(ms))).collect();
        (p, out)
    }

    #[test]
    fn a_hold_records_from_the_press_and_is_confirmed_at_the_tap_limit() {
        let (p, out) = run(&[(TriggerDown, 0), (Tick, 200), (Tick, 250)]);
        assert_eq!(out[0], [OpenMic, KeyDownTap(true)]);
        assert_eq!(out[1], [], "not yet a dictation");
        assert_eq!(out[2], [Confirm]);
        assert!(p.recording());
    }

    #[test]
    fn a_tap_shorter_than_the_limit_is_cancelled_quietly() {
        let (p, out) = run(&[(TriggerDown, 0), (TriggerUp, 249)]);
        assert_eq!(out[1], [CancelQuiet, KeyDownTap(false)]);
        assert!(!p.recording());
    }

    #[test]
    fn another_key_in_the_first_second_is_a_shortcut_not_a_dictation() {
        let (_, before) = run(&[(TriggerDown, 0), (OtherKey, 100)]);
        assert_eq!(before[1], [CancelQuiet, KeyDownTap(false)]);
        let (p, after) = run(&[(TriggerDown, 0), (Tick, 250), (OtherKey, 900)]);
        assert_eq!(after[2], [CancelQuiet, KeyDownTap(false)]);
        assert!(!p.recording());
    }

    #[test]
    fn the_key_down_tap_is_off_after_the_first_second_and_later_keys_change_nothing() {
        let (p, out) = run(&[
            (TriggerDown, 0),
            (Tick, 250),
            (Tick, 999),
            (Tick, 1000),
            (OtherKey, 1500),
            (Tick, 1600),
        ]);
        assert_eq!(out[2], []);
        assert_eq!(out[3], [KeyDownTap(false)]);
        assert_eq!(out[4], [], "the tap is off; a key seen anyway is ignored");
        assert_eq!(out[5], [], "the tap is turned off once");
        assert!(p.recording());
    }

    #[test]
    fn release_stops_and_turns_the_tap_off_if_it_is_still_on() {
        let (_, early) = run(&[(TriggerDown, 0), (Tick, 250), (TriggerUp, 600)]);
        assert_eq!(early[2], [Stop, KeyDownTap(false)]);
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
        assert_eq!(out[7], [OpenMic, KeyDownTap(true)], "the next hold works");
        assert!(p.recording());
    }

    #[test]
    fn a_lost_session_or_tap_discards_the_audio() {
        for lost in [SessionLost, TapDisabled] {
            let (_, pending) = run(&[(TriggerDown, 0), (lost, 100)]);
            assert_eq!(pending[1], [Discard, KeyDownTap(false)], "{lost:?}");
            let (_, held) = run(&[(TriggerDown, 0), (Tick, 250), (lost, 500)]);
            assert_eq!(held[2], [Discard, KeyDownTap(false)], "{lost:?}");
            let (p, later) = run(&[(TriggerDown, 0), (Tick, 250), (Tick, 1000), (lost, 2000)]);
            assert_eq!(later[3], [Discard], "{lost:?}");
            assert!(!p.recording());
        }
    }

    #[test]
    fn a_release_the_tap_missed_is_found_by_the_watchdog() {
        let (_, pending) = run(&[(TriggerDown, 0), (KeyNotHeld, 200)]);
        assert_eq!(pending[1], [CancelQuiet, KeyDownTap(false)]);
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
        assert_eq!(out[2], [Discard, KeyDownTap(false)]);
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
        assert_eq!(out[4], [OpenMic, KeyDownTap(true)]);
        assert!(p.recording());
    }

    #[test]
    fn a_release_past_the_tap_limit_is_a_dictation_even_without_a_tick() {
        let (p, out) = run(&[(TriggerDown, 0), (TriggerUp, 600)]);
        assert_eq!(out[1], [Confirm, Stop, KeyDownTap(false)]);
        assert!(!p.active());
    }

    #[test]
    fn the_watchdog_past_the_tap_limit_is_a_dictation_too() {
        let (_, out) = run(&[(TriggerDown, 0), (KeyNotHeld, 600)]);
        assert_eq!(out[1], [Confirm, Stop, KeyDownTap(false)]);
    }
}
