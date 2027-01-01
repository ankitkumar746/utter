//! The self-test: two built-in clips transcribed when a model is first used, on a new
//! utter build, or when the model file changes.
//!
//! It proves the model gives the right words on this Mac (wrong or empty text is
//! `error`, M4-b) and measures the long-run speed: the long clip is repeated
//! [`LONG_REPEAT`] times in memory, so the run is as long as the longest allowed upload.
//! Being slow is only logged; jobs then get longer limits.

use std::sync::Arc;

use utter_core::ids::new_id;
use utter_core::types::JobOptions;
use utter_core::wav::parse_wav_range;

use crate::limit::job_limit;
use crate::speed::MAX_SPEED;
use crate::supervisor::{Job, JobResult};

/// How many times the long clip is repeated.
pub const LONG_REPEAT: usize = 5;
/// The most word errors a clip may have and pass. Short of a broken model, the default
/// model makes about 2 to 3 in 100 on this kind of speech.
pub const MAX_WER: f64 = 0.25;

/// One built-in clip: a WAV file (16 kHz mono 16-bit) and what it says.
#[derive(Debug, Clone)]
pub struct Clip {
    /// The WAV file's bytes.
    pub wav: Arc<[u8]>,
    /// The words spoken.
    pub text: String,
}

/// The self-test's two clips.
#[derive(Debug, Clone)]
pub struct Clips {
    /// About 10 s: the quick correctness check.
    pub short: Clip,
    /// About 60 s, run [`LONG_REPEAT`] times over.
    pub long: Clip,
}

/// What the self-test found.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Right words. `long_rate` is seconds of compute per second of audio on the long
    /// run; `slow` means it was slower than the slowest speed utter plans with.
    Passed {
        /// Seconds of compute per second of audio.
        long_rate: f64,
        /// Slower than [`MAX_SPEED`].
        slow: bool,
    },
    /// Wrong or empty text.
    WrongText {
        /// Which clip: "short" or "long".
        clip: &'static str,
        /// Its word error rate.
        wer: f64,
    },
}

/// A clip whose WAV could not be read: a build mistake, never user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a built-in self-test clip is not a usable WAV file")]
pub struct BadClip;

/// The self-test's jobs: the short clip, then the long clip repeated. Trimming is off,
/// so the speed measured is the engine's own on the full audio.
pub fn jobs(clips: &Clips) -> Result<Vec<Job>, BadClip> {
    let short = pcm(&clips.short.wav)?;
    let long = pcm(&clips.long.wav)?.repeat(LONG_REPEAT);
    Ok(vec![job(short), job(long)])
}

fn pcm(wav: &[u8]) -> Result<Vec<u8>, BadClip> {
    let info = parse_wav_range(wav).map_err(|_| BadClip)?;
    let bytes = wav.get(info.pcm).ok_or(BadClip)?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) {
        return Err(BadClip);
    }
    Ok(bytes.to_vec())
}

fn job(pcm: Vec<u8>) -> Job {
    let len = pcm.len();
    let audio_ms = len as u64 / 32;
    Job {
        id: new_id(),
        audio: Arc::from(pcm),
        pcm: 0..len,
        opts: JobOptions {
            trim_silence: false,
            ..JobOptions::default()
        },
        limit: job_limit(audio_ms, MAX_SPEED, crate::limit::JOB_FLOOR),
        estimate: None,
    }
}

/// Judges the results of [`jobs`].
pub fn judge(clips: &Clips, results: &[JobResult]) -> Verdict {
    let [short, long] = results else {
        return Verdict::WrongText {
            clip: "short",
            wer: 1.0,
        };
    };
    let short_wer = wer(&clips.short.text, &short.transcript.raw);
    if short_wer > MAX_WER {
        return Verdict::WrongText {
            clip: "short",
            wer: short_wer,
        };
    }
    let long_text = [clips.long.text.as_str(); LONG_REPEAT].join(" ");
    let long_wer = wer(&long_text, &long.transcript.raw);
    if long_wer > MAX_WER {
        return Verdict::WrongText {
            clip: "long",
            wer: long_wer,
        };
    }
    let long_audio_ms =
        pcm(&clips.long.wav).map_or(0, |p| p.len() as u64 / 32) * LONG_REPEAT as u64;
    let long_rate = long.compute_ms as f64 / long_audio_ms.max(1) as f64;
    Verdict::Passed {
        long_rate,
        slow: long_rate > MAX_SPEED,
    }
}

/// Word error rate of `hyp` against `reference` (shared with the golden set).
pub use utter_core::wer::wer;

/// The self-test that is going on, for everyone who shows it.
#[derive(Debug, Default)]
pub struct Checking {
    now: std::sync::Mutex<Option<Check>>,
}

/// What [`Checking`] tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Check {
    /// When it began.
    pub since: std::time::Instant,
    /// This model file never passed here: dictation waits for the result. Otherwise the
    /// test gives way to a dictation.
    pub first: bool,
}

impl Checking {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Check>> {
        self.now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The self-test going on now.
    pub fn now(&self) -> Option<Check> {
        *self.lock()
    }

    /// One begins.
    pub fn begin(&self, first: bool) -> Check {
        let since = std::time::Instant::now();
        *self.lock().insert(Check { since, first })
    }

    /// `check` is over, however it ended. The next one may have begun already.
    pub fn end(&self, check: Check) {
        let mut now = self.lock();
        if *now == Some(check) {
            *now = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_one_test_does_not_hide_the_next() {
        let checking = Checking::default();
        let old = checking.begin(true);
        let new = checking.begin(true);
        checking.end(old);
        assert_eq!(checking.now(), Some(new));
        checking.end(new);
        assert_eq!(checking.now(), None);
    }
    use utter_core::types::Transcript;

    fn wav(seconds: usize) -> Arc<[u8]> {
        let data = vec![0u8; seconds * 32_000];
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&16_000u32.to_le_bytes());
        out.extend_from_slice(&32_000u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        Arc::from(out)
    }

    fn clips() -> Clips {
        Clips {
            short: Clip {
                wav: wav(2),
                text: "Mister Quilter is the apostle".into(),
            },
            long: Clip {
                wav: wav(6),
                text: "of the middle classes".into(),
            },
        }
    }

    fn result(text: &str, compute_ms: u64) -> JobResult {
        JobResult {
            transcript: Transcript {
                raw: text.into(),
                lang: "en".into(),
                hints_used: false,
                speech_ms: None,
                incomplete: false,
                gaps: Vec::new(),
            },
            model: "m".parse().expect("id"),
            compute_ms,
            load_ms: None,
        }
    }

    const LONG5: &str = "of the middle classes of the middle classes of the middle classes \
                         of the middle classes of the middle classes";

    #[test]
    fn jobs_are_the_short_clip_then_the_long_one_repeated() {
        let j = jobs(&clips()).expect("jobs");
        assert_eq!(j.len(), 2);
        assert_eq!(j[0].pcm.len(), 2 * 32_000);
        assert_eq!(j[1].pcm.len(), 6 * 32_000 * LONG_REPEAT);
        assert!(!j[1].opts.trim_silence);
        assert!(j[1].limit.as_secs() >= 30);
    }

    #[test]
    fn a_broken_clip_is_an_error() {
        let mut c = clips();
        c.long.wav = Arc::from(&b"not a wav"[..]);
        assert_eq!(jobs(&c).err(), Some(BadClip));
    }

    #[test]
    fn right_words_pass_with_the_long_rate() {
        let v = judge(
            &clips(),
            &[
                result("Mister Quilter is the apostle.", 100),
                result(LONG5, 3_000),
            ],
        );
        assert_eq!(
            v,
            Verdict::Passed {
                long_rate: 0.1,
                slow: false
            }
        );
    }

    #[test]
    fn small_slips_still_pass_but_wrong_or_empty_text_fails() {
        let v = judge(
            &clips(),
            &[
                result("Mr Quilter is the apostle", 100),
                result(LONG5, 3_000),
            ],
        );
        assert!(matches!(v, Verdict::Passed { .. }), "{v:?}");
        let v = judge(&clips(), &[result("", 100), result(LONG5, 3_000)]);
        assert!(
            matches!(v, Verdict::WrongText { clip: "short", .. }),
            "{v:?}"
        );
        let v = judge(
            &clips(),
            &[
                result("Mister Quilter is the apostle", 100),
                result("of the", 3_000),
            ],
        );
        assert!(
            matches!(v, Verdict::WrongText { clip: "long", .. }),
            "{v:?}"
        );
        let v = judge(&clips(), &[]);
        assert!(matches!(v, Verdict::WrongText { .. }));
    }

    #[test]
    fn slow_is_flagged_not_failed() {
        let v = judge(
            &clips(),
            &[
                result("Mister Quilter is the apostle", 100),
                result(LONG5, 15_000),
            ],
        );
        assert_eq!(
            v,
            Verdict::Passed {
                long_rate: 0.5,
                slow: true
            }
        );
    }
}
