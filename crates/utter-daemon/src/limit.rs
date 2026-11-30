//! How long a job may run, and how long one is expected to take. M4 replaces the fixed
//! speed with one learned from this machine.

use std::time::Duration;

/// Seconds of compute per second of audio at the slow end measured in M0.
pub const DEFAULT_SPEED: f64 = 0.1;
/// The contract's floor for the job limit.
pub const JOB_FLOOR: Duration = Duration::from_secs(30);
/// Assumed load time before one has been measured.
pub const DEFAULT_LOAD_ESTIMATE: Duration = Duration::from_secs(10);

/// The time a transcription may run: twice the expected time plus 10 s, never under
/// `floor`. It never includes a load, which the supervisor limits by itself.
pub fn job_limit(audio_ms: u64, speed: f64, floor: Duration) -> Duration {
    (expected(audio_ms, speed) * 2 + Duration::from_secs(10)).max(floor)
}

/// The expected time of a job, for `Retry-After`: speed times length, plus `load` when
/// the model is not in memory.
pub fn estimate(audio_ms: u64, speed: f64, load: Option<Duration>) -> Duration {
    expected(audio_ms, speed) + load.unwrap_or_default()
}

/// Speed times length. A speed that is not a sensible number counts as the default.
fn expected(audio_ms: u64, speed: f64) -> Duration {
    let speed = if speed.is_finite() && speed > 0.0 && speed < 100.0 {
        speed
    } else {
        DEFAULT_SPEED
    };
    Duration::from_secs_f64(audio_ms as f64 / 1000.0 * speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_floor() {
        assert_eq!(job_limit(1_000, DEFAULT_SPEED, JOB_FLOOR), JOB_FLOOR);
        assert_eq!(
            job_limit(0, DEFAULT_SPEED, Duration::from_secs(1)),
            Duration::from_secs(10)
        );
    }

    #[test]
    fn limit_for_5_min_clip_is_70s() {
        assert_eq!(
            job_limit(300_000, DEFAULT_SPEED, JOB_FLOOR),
            Duration::from_secs(70)
        );
    }

    #[test]
    fn limit_never_adds_load() {
        assert_eq!(
            job_limit(300_000, DEFAULT_SPEED, JOB_FLOOR),
            Duration::from_secs(70)
        );
        assert_eq!(job_limit(150_000, 0.2, JOB_FLOOR), Duration::from_secs(70));
    }

    #[test]
    fn estimate_adds_load_when_unloaded() {
        assert_eq!(
            estimate(100_000, DEFAULT_SPEED, None),
            Duration::from_secs(10)
        );
        assert_eq!(
            estimate(100_000, DEFAULT_SPEED, Some(DEFAULT_LOAD_ESTIMATE)),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn odd_speeds_do_not_panic() {
        for speed in [f64::NAN, -1.0, f64::INFINITY, 1e300] {
            let _ = job_limit(300_000, speed, JOB_FLOOR);
            let _ = estimate(300_000, speed, None);
        }
    }
}
