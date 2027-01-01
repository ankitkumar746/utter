//! The learned speed: seconds of compute per second of speech on this Mac, for the job
//! limit and `Retry-After`.
//!
//! One small file per model in `state/` (`speed-<model>.json`): the last 50 per-job
//! samples and the self-test's result. Rules (M4 call 5):
//! - a job gives a sample only when at least 3 s of speech was kept after trimming;
//!   its time excludes any load;
//! - with 5 samples or more, the speed is their 90th percentile; before that the
//!   self-test stands in;
//! - never below the self-test's long-run rate times [`SPREAD`], and always within
//!   [`MIN_SPEED`] to [`MAX_SPEED`].

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use utter_core::paths::UtterHome;
use utter_core::types::ModelId;

use crate::limit::DEFAULT_SPEED;

/// The fastest speed believed (5 min of audio in 1.5 s).
pub const MIN_SPEED: f64 = 0.005;
/// The slowest speed used: a 5-minute clip's limit is then 160 s.
pub const MAX_SPEED: f64 = 0.25;
/// Samples kept.
pub const KEEP: usize = 50;
/// Samples needed before they replace the self-test.
pub const ENOUGH: usize = 5;
/// Speech a job needs before it gives a sample.
pub const MIN_SPEECH_MS: u64 = 3_000;
/// How much slower than the self-test a normal run may be: M0 measured the same 300 s
/// clip at 17.9 to 28.2 s (28.2 / 17.9 = 1.58).
pub const SPREAD: f64 = 1.6;
/// A speed file is tiny; anything bigger is not one.
const MAX_FILE_BYTES: u64 = 16 * 1024;

/// What the self-test measured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfTestRecord {
    /// The utter build that ran it.
    pub build: String,
    /// The model file it ran on (size and change time), so a replaced file is tested again.
    pub model_file: String,
    /// Seconds of compute per second of audio on the long run. `None`: the words were
    /// right, but the Mac was too busy to measure.
    #[serde(default)]
    pub long_rate: Option<f64>,
}

/// One model's speed file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeedRecord {
    /// Recent per-job speeds, oldest first.
    #[serde(default)]
    pub samples: Vec<f64>,
    /// The last passed self-test.
    #[serde(default)]
    pub self_test: Option<SelfTestRecord>,
}

impl SpeedRecord {
    /// Adds a job's sample if it qualifies; `true` if it was added.
    pub fn add_sample(&mut self, compute_ms: u64, speech_ms: Option<u64>) -> bool {
        let Some(speech_ms) = speech_ms.filter(|&s| s >= MIN_SPEECH_MS) else {
            return false;
        };
        let speed = compute_ms as f64 / speech_ms as f64;
        if !speed.is_finite() {
            return false;
        }
        self.samples.push(speed);
        if self.samples.len() > KEEP {
            let extra = self.samples.len() - KEEP;
            self.samples.drain(..extra);
        }
        true
    }

    /// The speed to plan with.
    pub fn speed(&self) -> f64 {
        let floor = self
            .self_test
            .as_ref()
            .and_then(|t| t.long_rate)
            .map(|rate| rate * SPREAD)
            .filter(|f| f.is_finite() && *f > 0.0);
        let base = if self.samples.len() >= ENOUGH {
            p90(&self.samples)
        } else {
            floor.unwrap_or(DEFAULT_SPEED)
        };
        base.max(floor.unwrap_or(0.0)).clamp(MIN_SPEED, MAX_SPEED)
    }

    /// Whether the self-test must run for this build and model file.
    pub fn needs_self_test(&self, build: &str, model_file: &str) -> bool {
        self.self_test
            .as_ref()
            .is_none_or(|t| t.build != build || t.model_file != model_file)
    }

    /// Whether some build of utter has passed the self-test on this model file here.
    pub fn has_passed(&self, model_file: &str) -> bool {
        self.self_test
            .as_ref()
            .is_some_and(|t| t.model_file == model_file)
    }
}

/// The active model's speed file, shared by the daemon and the API.
#[derive(Debug, Default)]
pub struct Active {
    state: Mutex<(Option<PathBuf>, SpeedRecord)>,
    /// Held while writing, so writes never interleave.
    writing: Mutex<()>,
}

impl Active {
    fn lock(&self) -> std::sync::MutexGuard<'_, (Option<PathBuf>, SpeedRecord)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The speed to plan with.
    pub fn speed(&self) -> f64 {
        self.lock().1.speed()
    }

    /// Switches to another model's file and record (`None`: no model).
    pub fn set(&self, file: Option<PathBuf>, record: SpeedRecord) {
        *self.lock() = (file, record);
    }

    /// The current file and a copy of its record.
    pub fn current(&self) -> (Option<PathBuf>, SpeedRecord) {
        self.lock().clone()
    }

    /// Adds a job's sample; `true` if it qualified (then the file should be saved).
    pub fn add_sample(&self, compute_ms: u64, speech_ms: Option<u64>) -> bool {
        self.lock().1.add_sample(compute_ms, speech_ms)
    }

    /// Records a passed self-test, if `file` is still the active model's.
    pub fn set_self_test(&self, file: &Path, result: SelfTestRecord) -> bool {
        let mut state = self.lock();
        if state.0.as_deref() != Some(file) {
            return false;
        }
        state.1.self_test = Some(result);
        true
    }

    /// Writes the current record to its file (blocking; the latest state always wins).
    pub fn save(&self) -> io::Result<()> {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.current() {
            (Some(path), record) => save(&path, &record),
            (None, _) => Ok(()),
        }
    }
}

/// The 90th percentile (nearest rank); 0 for an empty list.
pub fn p90(values: &[f64]) -> f64 {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    let rank = (v.len() * 9).div_ceil(10).max(1);
    v[rank - 1]
}

/// The speed file of `model`.
pub fn path(home: &UtterHome, model: &ModelId) -> PathBuf {
    home.state_dir().join(format!("speed-{model}.json"))
}

/// Reads a speed file; a missing, unreadable or damaged one reads as empty.
pub fn load(path: &Path) -> SpeedRecord {
    let mut record: SpeedRecord = utter_core::statefile::read_capped(path, MAX_FILE_BYTES)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    record.samples.retain(|s| s.is_finite() && *s >= 0.0);
    if record.samples.len() > KEEP {
        let extra = record.samples.len() - KEEP;
        record.samples.drain(..extra);
    }
    record
}

/// Writes a speed file through a temporary file and a rename, mode 0600.
pub fn save(path: &Path, record: &SpeedRecord) -> io::Result<()> {
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    utter_core::statefile::write_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limit::{JOB_FLOOR, job_limit};

    fn tested(long_rate: f64) -> SpeedRecord {
        SpeedRecord {
            samples: vec![],
            self_test: Some(SelfTestRecord {
                build: "b".into(),
                model_file: "m".into(),
                long_rate: Some(long_rate),
            }),
        }
    }

    #[test]
    fn p90_of_a_known_list() {
        let v: Vec<f64> = (1..=10).map(f64::from).collect();
        assert!((p90(&v) - 9.0).abs() < 1e-9);
        assert!((p90(&[0.3]) - 0.3).abs() < 1e-9);
        assert!((p90(&[0.5, 0.1, 0.2]) - 0.5).abs() < 1e-9);
        assert!(p90(&[]).abs() < 1e-9);
    }

    #[test]
    fn no_data_means_the_default() {
        assert!((SpeedRecord::default().speed() - DEFAULT_SPEED).abs() < 1e-9);
    }

    #[test]
    fn speed_is_clamped() {
        assert!((tested(0.0001).speed() - MIN_SPEED).abs() < 1e-9);
        assert!((tested(5.0).speed() - MAX_SPEED).abs() < 1e-9);
        let mut r = SpeedRecord {
            samples: vec![9.0; 10],
            ..SpeedRecord::default()
        };
        assert!((r.speed() - MAX_SPEED).abs() < 1e-9);
        r.samples = vec![0.0; 10];
        assert!((r.speed() - MIN_SPEED).abs() < 1e-9);
    }

    #[test]
    fn short_speech_gives_no_sample() {
        let mut r = SpeedRecord::default();
        assert!(!r.add_sample(100, Some(2_999)));
        assert!(!r.add_sample(100, None), "untrimmed: speech unknown");
        assert!(r.add_sample(300, Some(3_000)));
        assert_eq!(r.samples, vec![0.1]);
    }

    #[test]
    fn fewer_than_five_samples_use_the_self_test() {
        let mut r = tested(0.05);
        for _ in 0..4 {
            r.add_sample(1_000, Some(10_000));
        }
        assert!((r.speed() - 0.05 * SPREAD).abs() < 1e-9);
        r.add_sample(1_000, Some(10_000));
        r.samples = vec![0.2; 5];
        assert!((r.speed() - 0.2).abs() < 1e-9, "p90 of 5 samples");
    }

    #[test]
    fn samples_never_go_below_the_self_test_floor() {
        let mut r = tested(0.06);
        r.samples = vec![0.02; 10];
        assert!((r.speed() - 0.06 * SPREAD).abs() < 1e-9);
    }

    #[test]
    fn only_the_last_50_samples_are_kept() {
        let mut r = SpeedRecord::default();
        for i in 0..60u64 {
            r.add_sample(i * 100, Some(10_000));
        }
        assert_eq!(r.samples.len(), KEEP);
        assert!((r.samples[0] - 0.1).abs() < 1e-9, "oldest dropped first");
    }

    #[test]
    fn five_minute_limit_covers_twice_m0s_worst_run() {
        // M0: the 300 s clip took 17.9 to 28.2 s. Even if the self-test caught the
        // fastest run, the limit must be at least twice the slowest.
        let fastest = tested(17.9 / 300.0);
        let limit = job_limit(300_000, fastest.speed(), JOB_FLOOR);
        assert!(limit.as_secs_f64() >= 28.2 * 2.0, "{limit:?}");
        assert!(limit.as_secs() <= 160, "{limit:?}");
    }

    #[test]
    fn self_test_runs_for_a_new_build_or_model_file_only() {
        let r = tested(0.05);
        assert!(!r.needs_self_test("b", "m"));
        assert!(r.needs_self_test("b2", "m"));
        assert!(r.needs_self_test("b", "m2"));
        assert!(SpeedRecord::default().needs_self_test("b", "m"));
        assert!(r.has_passed("m") && !r.has_passed("m2"));
        assert!(!SpeedRecord::default().has_passed("m"));
    }

    #[test]
    fn a_pass_without_a_measure_counts_but_plans_nothing() {
        let mut r = tested(0.05);
        r.self_test.as_mut().expect("test").long_rate = None;
        assert!(!r.needs_self_test("b", "m"));
        assert_eq!(r.speed(), SpeedRecord::default().speed());
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("speed-x.json");
        save(&p, &r).expect("save");
        assert_eq!(load(&p), r);
        // A file from before, where it was always a number.
        let old = br#"{"samples":[],"self_test":{"build":"b","model_file":"m","long_rate":0.05}}"#;
        std::fs::write(&p, old).expect("old");
        assert_eq!(load(&p), tested(0.05));
    }

    #[test]
    fn file_round_trip_and_damage() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path().join("speed-x.json");
        assert_eq!(load(&p), SpeedRecord::default(), "missing reads as empty");
        let mut r = tested(0.05);
        r.samples = vec![0.1, 0.2];
        save(&p, &r).expect("save");
        assert_eq!(load(&p), r);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&p).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::write(&p, b"{not json").expect("damage");
        assert_eq!(load(&p), SpeedRecord::default(), "damaged reads as empty");
        std::fs::write(&p, br#"{"samples":[0.1,-1]}"#).expect("odd");
        assert_eq!(load(&p).samples, vec![0.1]);
        std::fs::remove_file(&p).expect("rm");
        std::os::unix::fs::symlink("/etc/hosts", &p).expect("link");
        assert_eq!(load(&p), SpeedRecord::default(), "links are not followed");
    }
}
