//! The floating indicator's decisions and drawing maths, without AppKit: what it shows
//! for each dictation phase, and the sizes and colours of its bars and dots.

use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Bars in the listening view.
pub const BAR_COUNT: usize = 9;
/// Shortest and tallest bar, in points.
pub const BAR_MIN: f32 = 3.0;
pub const BAR_MAX: f32 = 20.0;
/// The bars' colours, left to right.
pub const TEAL: (u8, u8, u8) = (24, 150, 160);
pub const INDIGO: (u8, u8, u8) = (150, 140, 255);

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

    fn sine(amplitude: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| amplitude * (i as f32 * 0.3).sin()).collect()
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
    fn bar_colours_run_from_teal_to_indigo() {
        assert_eq!(bar_colour(0), TEAL);
        assert_eq!(bar_colour(BAR_COUNT - 1), INDIGO);
        let (r0, _, _) = bar_colour(0);
        let (r4, _, _) = bar_colour(4);
        assert!(r4 > r0);
    }
}
