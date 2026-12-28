//! The floating indicator's decisions and drawing maths, without AppKit: what it shows
//! for each dictation phase, and the sizes and colours of its bars and dots.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use crate::dictation::Phase;
use crate::ptt::Action;

/// Bars in the listening view.
pub const BAR_COUNT: usize = 9;
/// Shortest and tallest bar, in points.
pub const BAR_MIN: f32 = 3.0;
pub const BAR_MAX: f32 = 20.0;
/// The bars' colours, left to right.
pub const TEAL: (u8, u8, u8) = (24, 150, 160);
pub const INDIGO: (u8, u8, u8) = (150, 140, 255);

/// What the capsule shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    /// Nothing (no window on screen, no timer).
    Hidden,
    /// Recording while the model loads.
    Loading,
    /// Recording: bars follow the voice.
    Listening,
    /// Recording, with live words above the bars (the words come separately).
    Words,
    /// Waiting for the text: three pulsing dots.
    Transcribing,
    /// A short message, with the logo red when `failed`.
    Message { text: &'static str, failed: bool },
}

/// Shown while the model loads when macOS's Reduce motion is on (user, 2026-12-12).
pub const LOADING_TEXT: &str = "loading…";

/// What to show for the dictation `phase` (`None`: dictation not running);
/// `failed_recently`: the last failure is newer than the message time (setting
/// `indicator_message_seconds`); `words`: there are live words; `will`: how the recording
/// ends if the key is let go now, if not as usual (seen before it happens).
pub fn show(
    phase: Option<Phase>,
    failed_recently: bool,
    words: bool,
    will: Option<Action>,
) -> Show {
    if let Some(Phase::Loading | Phase::Listening) = phase
        && let Some(text) = match will {
            Some(Action::Throw) => Some("Throw away"),
            Some(Action::StopSend) => Some("Return after"),
            _ => None,
        }
    {
        return Show::Message {
            text,
            failed: false,
        };
    }
    match phase {
        None | Some(Phase::Off | Phase::Idle) => Show::Hidden,
        Some(Phase::Loading) => Show::Loading,
        Some(Phase::Listening) if words => Show::Words,
        Some(Phase::Listening) => Show::Listening,
        Some(Phase::Transcribing) => Show::Transcribing,
        Some(Phase::Failed(f)) if failed_recently => Show::Message {
            text: crate::menu::failure_text(f),
            failed: !f.calm(),
        },
        Some(Phase::Failed(_)) => Show::Hidden,
    }
}

/// The capsule's size in points: its usual width, height, and widest for a message.
pub const WIDTH: f64 = 170.0;
pub const HEIGHT: f64 = 38.0;
pub const MAX_WIDTH: f64 = 360.0;
/// Where a message's text starts (right of the logo), and the room kept after it.
pub const TEXT_X: f64 = 44.0;
pub const TEXT_RIGHT: f64 = 16.0;

/// The capsule with live words: a line of words above the bars (user, 2026-12-20).
pub const WORDS_WIDTH: f64 = 360.0;
pub const WORDS_HEIGHT: f64 = 56.0;
/// The room kept on each side of the words.
pub const WORDS_MARGIN: f64 = 20.0;
/// The middle of the bars, and of the line of words, from the bottom.
pub const WORDS_BARS_Y: f64 = 17.0;
pub const WORDS_TEXT_Y: f64 = 37.0;

/// Where a line of words `text_width` wide starts in a room `room` wide: centred while
/// it fits, then its end against the right edge (older words go out on the left).
pub fn words_x(text_width: f64, room: f64) -> f64 {
    if text_width <= room {
        ((room - text_width) / 2.0).round()
    } else {
        room - text_width.ceil()
    }
}

/// Where `old` text goes on in `new`: the first byte of `old` from which the rest of it
/// starts `new` (its words that are still shown). At least half of `old` must go on, so
/// a letter or two that happen to match do not count. `None` if not.
pub fn kept_from(old: &str, new: &str) -> Option<usize> {
    old.char_indices()
        .map(|(i, _)| i)
        .take_while(|&i| i <= old.len() / 2)
        .find(|&i| new.starts_with(&old[i..]))
}

/// One frame of the words sliding to `target`: about 95 % of the way in 0.27 s, at any
/// frame rate, landing on it exactly.
pub fn slide(x: f64, target: f64, dt: f64) -> f64 {
    let next = x + (target - x) * (1.0 - (-dt.max(0.0) / 0.09).exp());
    if (target - next).abs() < 0.25 {
        target
    } else {
        next
    }
}

/// The capsule's height for `what`.
pub fn capsule_height(what: Show) -> f64 {
    if what == Show::Words {
        WORDS_HEIGHT
    } else {
        HEIGHT
    }
}

/// The capsule's width: the usual one, or wider for a message `text_width` points wide,
/// up to [`MAX_WIDTH`] (the text is then cut short with "…").
pub fn capsule_width(text_width: Option<f64>) -> f64 {
    match text_width {
        // Whole points, so the rim stays sharp on a 1x display.
        Some(w) if w.is_finite() && w > 0.0 => {
            (TEXT_X + w.ceil() + TEXT_RIGHT).clamp(WIDTH, MAX_WIDTH)
        }
        _ => WIDTH,
    }
}

/// The capsule's left edge: centred in an area starting at `area_x`, `area_width` wide,
/// on a whole point.
pub fn centred_x(area_x: f64, area_width: f64, width: f64) -> f64 {
    (area_x + (area_width - width) / 2.0).round()
}

/// Whether a failure needs a message timer: `failed_at` is the flow's last failure,
/// `timed` the one whose timer is already set.
pub fn new_message(failed_at: Option<Instant>, timed: Option<Instant>) -> bool {
    failed_at.is_some() && failed_at != timed
}

/// The chain of frame timers: at most one runs, and only while something moves.
#[derive(Debug, Default)]
pub struct Ticker {
    ticking: bool,
}

impl Ticker {
    /// After a change was drawn: whether to start a chain (`animated`: it moves).
    pub fn shown(&mut self, animated: bool) -> bool {
        let start = animated && !self.ticking;
        self.ticking |= animated;
        start
    }

    /// On a timer: whether to set the next one.
    pub fn ticked(&mut self, animated: bool) -> bool {
        self.ticking = animated;
        animated
    }
}

/// How wide the text may be in a capsule `width` points wide.
pub fn text_room(width: f64) -> f64 {
    (width - TEXT_X - TEXT_RIGHT).max(0.0)
}

/// Loudness mapped to 0..1: −50 dBFS and below is 0, −10 dBFS and above is 1.
const QUIET_DB: f32 = -50.0;
const LOUD_DB: f32 = -10.0;

/// How loud `samples` (−1..1) are, 0..1. Non-finite samples are skipped.
pub fn level(samples: &[f32]) -> f32 {
    let (sum, n) = samples
        .iter()
        .filter(|s| s.is_finite())
        .fold((0.0f64, 0usize), |(sum, n), &s| {
            (sum + f64::from(s) * f64::from(s), n + 1)
        });
    if n == 0 || sum <= 0.0 {
        return 0.0;
    }
    let rms = (sum / n as f64).sqrt();
    let db = 20.0 * rms.log10() as f32;
    ((db - QUIET_DB) / (LOUD_DB - QUIET_DB)).clamp(0.0, 1.0)
}

/// The voice level, shared between the microphone's thread and the main thread. Holds
/// one number, never audio.
#[derive(Debug, Clone, Default)]
pub struct Level(Arc<AtomicU32>);

impl Level {
    /// Stores `v`, clamped to 0..1 (NaN is 0).
    pub fn set(&self, v: f32) {
        let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
    /// The last level stored.
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// Attack fast, release slow, so bars jump with the voice and settle gently.
pub fn smooth(previous: f32, level: f32) -> f32 {
    let k = if level > previous { 0.6 } else { 0.18 };
    previous + (level - previous) * k
}

/// Listening: level, times a centre-weighted envelope, times a per-bar wobble so the bars
/// do not move as one block. `t` in seconds.
pub fn listening_height(i: usize, t: f32, level: f32) -> f32 {
    let mid = (BAR_COUNT as f32 - 1.0) / 2.0;
    let d = (i as f32 - mid) / mid;
    let envelope = 1.0 - 0.45 * d * d;
    let wobble = 0.72 + 0.28 * (t * (9.0 + 1.7 * i as f32) + i as f32 * 1.3).sin();
    let v = (level * envelope * wobble * 1.2).clamp(0.0, 1.0);
    BAR_MIN + (BAR_MAX - BAR_MIN) * v
}

/// Loading: a bump travelling left to right, 0.9 s per pass.
pub fn loading_height(i: usize, t: f32) -> f32 {
    let phase = TAU * (t / 0.9) - i as f32 * 0.6;
    (4.0 + 8.0 * phase.sin().max(0.0)).clamp(BAR_MIN, BAR_MAX)
}

/// Transcribing: each of three dots fades between 0.3 and 1.0, one after the other.
pub fn dot_opacity(i: usize, t: f32) -> f32 {
    0.3 + 0.7 * (0.5 + 0.5 * (TAU * (t / 0.9) - i as f32 * 0.9).sin())
}

/// Bar `i`'s colour: teal on the left to indigo on the right.
pub fn bar_colour(i: usize) -> (u8, u8, u8) {
    let f = i as f32 / (BAR_COUNT as f32 - 1.0);
    let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * f).round() as u8;
    (
        mix(TEAL.0, INDIGO.0),
        mix(TEAL.1, INDIGO.1),
        mix(TEAL.2, INDIGO.2),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sine(amplitude: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| amplitude * (i as f32 * 0.3).sin()).collect()
    }

    use crate::dictation::{Failure, MicError};
    use utter_daemon::dictation::DictationError;

    #[test]
    fn messages_default_to_two_seconds() {
        // User, 2026-12-13: 2 s by default, settable.
        assert_eq!(
            utter_daemon::app_status::DictationSettings::default().message_for,
            Duration::from_secs(2)
        );
    }

    #[test]
    fn each_phase_has_its_view() {
        assert_eq!(show(None, false, false, None), Show::Hidden);
        assert_eq!(show(Some(Phase::Off), false, false, None), Show::Hidden);
        assert_eq!(show(Some(Phase::Idle), false, false, None), Show::Hidden);
        assert_eq!(
            show(Some(Phase::Loading), false, false, None),
            Show::Loading
        );
        assert_eq!(
            show(Some(Phase::Listening), false, false, None),
            Show::Listening
        );
        assert_eq!(
            show(Some(Phase::Transcribing), false, false, None),
            Show::Transcribing
        );
    }

    #[test]
    fn words_are_centred_until_full_then_keep_their_end_in_view() {
        assert_eq!(words_x(100.0, 320.0), 110.0);
        assert_eq!(words_x(320.0, 320.0), 0.0);
        assert_eq!(words_x(500.4, 320.0), -181.0);
    }

    #[test]
    fn words_still_shown_are_found_in_the_new_text() {
        assert_eq!(kept_from("so let's", "so let's move"), Some(0));
        assert_eq!(
            kept_from("é so let's", "so let's move"),
            Some(3),
            "front cut off"
        );
        assert_eq!(
            kept_from("so let's", "so lets move"),
            None,
            "a word changed"
        );
        assert_eq!(
            kept_from("ab cd", "d is new"),
            None,
            "one letter is no match"
        );
        assert_eq!(kept_from("", "a"), None);
    }

    #[test]
    fn words_slide_smoothly_and_land_exactly() {
        let mut x = 0.0;
        let mut seen = vec![];
        // Two thirds of a second at 60 frames a second.
        for _ in 0..40 {
            x = slide(x, -60.0, 1.0 / 60.0);
            seen.push(x);
        }
        assert!(seen.windows(2).all(|w| w[1] <= w[0]), "one way only");
        assert!(
            (seen[0] - -10.4).abs() < 1.0,
            "a small first step: {}",
            seen[0]
        );
        assert_eq!(*seen.last().expect("last"), -60.0);
        assert_eq!(slide(5.0, 5.0, 0.016), 5.0);
        assert_eq!(slide(0.0, -60.0, -1.0), 0.0, "time never runs back");
    }

    #[test]
    fn live_words_change_the_capsule_only_while_listening() {
        assert_eq!(show(Some(Phase::Listening), false, true, None), Show::Words);
        for phase in [Phase::Idle, Phase::Loading, Phase::Transcribing] {
            assert_eq!(
                show(Some(phase), false, true, None),
                show(Some(phase), false, false, None)
            );
        }
        assert!(capsule_height(Show::Words) > capsule_height(Show::Listening));
        // The tallest bar stays below the words (13 pt text is about 16 pt high).
        assert!(WORDS_BARS_Y + f64::from(BAR_MAX) / 2.0 <= WORDS_TEXT_Y - 8.0);
        assert!(WORDS_BARS_Y - f64::from(BAR_MAX) / 2.0 >= 6.0);
    }

    #[test]
    fn failures_show_the_menus_words_while_recent() {
        let empty = Phase::Failed(Failure::Daemon(DictationError::Empty));
        assert_eq!(
            show(Some(empty), true, false, None),
            Show::Message {
                text: "Heard but no speech detected",
                failed: true
            }
        );
        assert_eq!(
            show(Some(empty), false, false, None),
            Show::Hidden,
            "after 5 s"
        );
        for f in [
            Failure::SecureInput,
            Failure::Mic(MicError::NoSound),
            Failure::Interrupted,
            Failure::Daemon(DictationError::Busy),
            Failure::NotDelivered(crate::output::Reason::NoPostAccess),
        ] {
            let Show::Message { text, failed } = show(Some(Phase::Failed(f)), true, false, None)
            else {
                panic!("{f:?} must show");
            };
            assert!(failed, "{f:?}");
            assert_eq!(text, crate::menu::failure_text(f));
        }
    }

    #[test]
    fn copied_text_is_not_shown_as_a_failure() {
        assert_eq!(
            show(Some(Phase::Failed(Failure::Copied)), true, false, None),
            Show::Message {
                text: "Copied: press ⌘V to paste",
                failed: false
            }
        );
    }

    #[test]
    fn a_clipboard_not_put_back_is_not_shown_as_a_failure() {
        // The text was typed (user, 2026-12-12: white logo).
        let Show::Message { failed, .. } = show(
            Some(Phase::Failed(Failure::ClipboardNotRestored)),
            true,
            false,
            None,
        ) else {
            panic!("shown");
        };
        assert!(!failed);
    }

    #[test]
    fn each_new_failure_gets_its_own_message_timer() {
        let t0 = std::time::Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        assert!(!new_message(None, None), "no failure");
        assert!(new_message(Some(t0), None), "first failure");
        assert!(!new_message(Some(t0), Some(t0)), "already timed");
        assert!(new_message(Some(t1), Some(t0)), "a second failure in a row");
        assert!(!new_message(None, Some(t0)), "cleared by a new hold");
    }

    #[test]
    fn only_one_frame_chain_runs_and_it_stops_when_nothing_moves() {
        let mut t = Ticker::default();
        assert!(t.shown(true), "starts a chain");
        assert!(!t.shown(true), "never a second one");
        assert!(t.ticked(true), "goes on while animated");
        assert!(!t.ticked(false), "stops when hidden or still");
        assert!(!t.shown(false), "still: no chain");
        assert!(t.shown(true), "animated again: a new chain");
    }

    #[test]
    fn the_capsule_is_centred_on_whole_points() {
        assert_eq!(centred_x(0.0, 1440.0, 170.0), 635.0);
        assert_eq!(centred_x(1440.0, 1920.0, 171.0), 1440.0 + 875.0);
        assert_eq!(centred_x(-1920.0, 1920.0, 360.0), -1920.0 + 780.0);
    }

    #[test]
    fn level_follows_loudness_in_decibels() {
        assert_eq!(level(&[0.0; 480]), 0.0, "silence");
        assert_eq!(level(&[]), 0.0, "nothing");
        // Full-scale sine is about -3 dBFS: past -10 dB, so full.
        assert_eq!(level(&sine(1.0, 480)), 1.0);
        // -30 dBFS (rms 0.0316) is half way between -50 and -10.
        let half = level(&[0.031_623; 480]);
        assert!((half - 0.5).abs() < 0.01, "{half}");
        // Below -50 dB: nothing.
        assert_eq!(level(&[0.001; 480]), 0.0);
    }

    #[test]
    fn level_ignores_broken_samples() {
        assert_eq!(level(&[f32::NAN; 480]), 0.0);
        let mut v = vec![0.031_623; 480];
        v[3] = f32::INFINITY;
        let l = level(&v);
        assert!((0.0..=1.0).contains(&l), "{l}");
    }

    #[test]
    fn level_survives_a_round_trip_through_bits() {
        let shared = Level::default();
        assert_eq!(shared.get(), 0.0);
        shared.set(0.42);
        assert_eq!(shared.get(), 0.42);
        shared.set(f32::NAN);
        assert_eq!(shared.get(), 0.0, "never NaN");
        shared.set(7.0);
        assert_eq!(shared.get(), 1.0, "clamped");
    }

    #[test]
    fn bar_heights_stay_in_range() {
        for step in 0..600 {
            let t = step as f32 / 30.0;
            for i in 0..BAR_COUNT {
                for l in [0.0, 0.1, 0.5, 1.0] {
                    let h = listening_height(i, t, l);
                    assert!((BAR_MIN..=BAR_MAX).contains(&h), "{h}");
                }
                assert!((0.3..=1.0001).contains(&dot_opacity(i % 3, t)));
            }
        }
    }

    #[test]
    fn silence_is_flat_and_loud_is_tall() {
        for i in 0..BAR_COUNT {
            assert_eq!(listening_height(i, 1.0, 0.0), BAR_MIN);
        }
        let tallest = (0..300)
            .map(|s| listening_height(4, s as f32 / 30.0, 1.0))
            .fold(0.0, f32::max);
        assert!(tallest > 19.0, "{tallest}");
    }

    #[test]
    fn smoothing_rises_faster_than_it_falls() {
        assert!(smooth(0.0, 1.0) > 1.0 - smooth(1.0, 0.0));
        let mut v = 0.0;
        for _ in 0..60 {
            let next = smooth(v, 1.0);
            assert!(next >= v && next <= 1.0);
            v = next;
        }
        assert!(v > 0.99);
    }

    #[test]
    fn loading_bump_stays_in_range_and_moves() {
        for step in 0..300 {
            let t = step as f32 / 30.0;
            for i in 0..BAR_COUNT {
                let h = loading_height(i, t);
                assert!((BAR_MIN..=BAR_MAX).contains(&h), "{h}");
            }
        }
        assert_ne!(loading_height(0, 0.2), loading_height(0, 0.5));
    }

    #[test]
    fn the_capsule_grows_for_long_text_up_to_a_limit() {
        assert_eq!(capsule_width(None), WIDTH, "no text: the bars' width");
        assert_eq!(capsule_width(Some(40.0)), WIDTH, "short text fits");
        let wide = capsule_width(Some(250.0));
        assert!(wide > WIDTH && wide < MAX_WIDTH, "{wide}");
        assert_eq!(wide, TEXT_X + 250.0 + TEXT_RIGHT);
        assert_eq!(capsule_width(Some(900.0)), MAX_WIDTH);
        assert_eq!(capsule_width(Some(f64::NAN)), WIDTH);
        assert_eq!(
            capsule_width(Some(250.3)),
            TEXT_X + 251.0 + TEXT_RIGHT,
            "whole points"
        );
    }

    #[test]
    fn the_text_never_runs_past_the_capsule() {
        for w in [0.0, 40.0, 250.0, 900.0] {
            let width = capsule_width(Some(w));
            assert!(TEXT_X + text_room(width) + TEXT_RIGHT <= width + 0.001);
        }
    }

    #[test]
    fn bar_colours_run_from_teal_to_indigo() {
        assert_eq!(bar_colour(0), TEAL);
        assert_eq!(bar_colour(BAR_COUNT - 1), INDIGO);
        let (r0, _, _) = bar_colour(0);
        let (r4, _, _) = bar_colour(4);
        assert!(r4 > r0);
    }

    #[test]
    fn the_capsule_says_how_it_will_end_before_the_key_is_let_go() {
        for phase in [Phase::Loading, Phase::Listening] {
            for (will, text) in [
                (Action::StopSend, "Return after"),
                (Action::Throw, "Throw away"),
            ] {
                let calm = Show::Message {
                    text,
                    failed: false,
                };
                assert_eq!(show(Some(phase), false, true, Some(will)), calm);
            }
        }
        let after = show(Some(Phase::Transcribing), false, false, Some(Action::Throw));
        assert_eq!(after, Show::Transcribing);
    }
}
