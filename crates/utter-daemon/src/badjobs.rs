//! Recordings that keep failing (M4-c): after 2 crashes, time-outs or memory-limit
//! kills of the same audio (by SHA-256 of its samples), the recording is refused at once
//! with the error it got before. Kept in memory for the last [`KEEP`] recordings and
//! forgotten on restart. Cancels, shutdowns, load failures and memory pressure never
//! count.

use std::collections::VecDeque;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

use crate::supervisor::{FailCause, JobError};

/// Recordings remembered.
pub const KEEP: usize = 16;
/// Failures before a recording is refused.
pub const STRIKES: u8 = 2;

/// A recording's fingerprint.
pub type Fingerprint = [u8; 32];

/// The SHA-256 of a recording's samples.
pub fn fingerprint(pcm: &[u8]) -> Fingerprint {
    Sha256::digest(pcm).into()
}

/// Whether a failure is the recording's fault (as far as utter can tell).
pub fn counts(e: &JobError) -> bool {
    matches!(
        e,
        JobError::Timeout | JobError::Failed(FailCause::Crashed | FailCause::MemoryLimit)
    )
}

/// The remembered failures.
#[derive(Debug, Default)]
pub struct BadJobs {
    entries: Mutex<VecDeque<(Fingerprint, u8, JobError)>>,
}

impl BadJobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(Fingerprint, u8, JobError)>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The error to answer with at once, if this recording has failed enough.
    pub fn refuse(&self, fp: &Fingerprint) -> Option<JobError> {
        self.lock()
            .iter()
            .find(|(f, strikes, _)| f == fp && *strikes >= STRIKES)
            .map(|(_, _, e)| *e)
    }

    /// Records a failure, if it counts.
    pub fn failed(&self, fp: Fingerprint, e: &JobError) {
        if !counts(e) {
            return;
        }
        let mut entries = self.lock();
        if let Some(i) = entries.iter().position(|(f, _, _)| *f == fp) {
            let (f, strikes, _) = entries.remove(i).unwrap_or((fp, 0, *e));
            entries.push_back((f, strikes.saturating_add(1), *e));
        } else {
            entries.push_back((fp, 1, *e));
        }
        while entries.len() > KEEP {
            entries.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::ErrorReason;
    use crate::supervisor::NotReadyWhy;

    #[test]
    fn only_the_recordings_fault_counts() {
        let yes = [
            JobError::Timeout,
            JobError::Failed(FailCause::Crashed),
            JobError::Failed(FailCause::MemoryLimit),
        ];
        let no = [
            JobError::Failed(FailCause::LoadCrashed),
            JobError::Failed(FailCause::Killed),
            JobError::Failed(FailCause::Aborted),
            JobError::Failed(FailCause::LoadTimeout),
            JobError::Failed(FailCause::Protocol),
            JobError::Failed(FailCause::Engine),
            JobError::Failed(FailCause::Stopped),
            JobError::BadAudio,
            JobError::BadOptions,
            JobError::Busy { retry_after_s: 1 },
            JobError::NotReady(NotReadyWhy::Loading),
            JobError::NotReady(NotReadyWhy::Error(ErrorReason::MemoryLimit)),
        ];
        assert!(yes.iter().all(counts));
        assert!(!no.iter().any(counts));
    }

    #[test]
    fn refused_after_two_strikes_with_the_last_error() {
        let b = BadJobs::default();
        let fp = fingerprint(b"audio");
        b.failed(fp, &JobError::Failed(FailCause::Crashed));
        assert_eq!(b.refuse(&fp), None);
        b.failed(fp, &JobError::Failed(FailCause::Aborted));
        assert_eq!(b.refuse(&fp), None, "a shutdown does not count");
        b.failed(fp, &JobError::Timeout);
        assert_eq!(b.refuse(&fp), Some(JobError::Timeout));
        assert_eq!(b.refuse(&fingerprint(b"other")), None);
    }

    #[test]
    fn only_the_last_few_are_remembered() {
        let b = BadJobs::default();
        let first = fingerprint(b"0");
        b.failed(first, &JobError::Timeout);
        b.failed(first, &JobError::Timeout);
        for i in 1..=KEEP {
            b.failed(fingerprint(i.to_string().as_bytes()), &JobError::Timeout);
        }
        assert_eq!(b.refuse(&first), None, "forgotten");
    }
}
