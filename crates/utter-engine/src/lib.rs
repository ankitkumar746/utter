//! The speech engine interface. The worker drives an [`Engine`]; the real one wraps
//! transcribe.cpp (M4), and a fake one lives in the daemon crate's test program.

pub use utter_core::proto::{LoadSpec, WorkerText};
pub use utter_core::types::{EngineInfo, ErrorCode, JobOptions, ModelId, Transcript};

/// Why the engine could not do what was asked. The text comes from the engine and is for
/// debugging only: `Display` and `Debug` never show it.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The model could not be loaded (missing, damaged or unsupported file).
    #[error("model failed to load")]
    Load(WorkerText),
    /// The audio cannot be transcribed.
    #[error("audio cannot be transcribed")]
    BadAudio(WorkerText),
    /// Any other engine failure.
    #[error("engine failure")]
    Internal(WorkerText),
    /// The job was stopped because nobody waits for it any more.
    #[error("stopped")]
    Stopped(WorkerText),
}

impl EngineError {
    /// The error code sent back to the daemon. A load failure is `internal`; the daemon
    /// knows it is a load failure from the frame it answers.
    pub fn code(&self) -> ErrorCode {
        match self {
            EngineError::BadAudio(_) => ErrorCode::BadAudio,
            EngineError::Load(_) | EngineError::Internal(_) => ErrorCode::Internal,
            EngineError::Stopped(_) => ErrorCode::Cancelled,
        }
    }

    /// The engine's own description.
    pub fn text(&self) -> &WorkerText {
        match self {
            EngineError::Load(t)
            | EngineError::BadAudio(t)
            | EngineError::Internal(t)
            | EngineError::Stopped(t) => t,
        }
    }
}

/// A speech engine as the worker uses it. One model at a time.
pub trait Engine: Send {
    /// Loads a model, replacing any loaded one.
    fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError>;
    /// Transcribes 16 kHz mono samples. A long job looks at `stopped` now and then, and
    /// once it says true ends soon with [`EngineError::Stopped`].
    fn transcribe_until(
        &mut self,
        samples: &[i16],
        opts: &JobOptions,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Transcript, EngineError>;
    /// Transcribes 16 kHz mono samples, to the end.
    fn transcribe(
        &mut self,
        samples: &[i16],
        opts: &JobOptions,
    ) -> Result<Transcript, EngineError> {
        self.transcribe_until(samples, opts, &|| false)
    }
    /// Runs one live (streaming) job: takes audio from `io` as it arrives and reports the
    /// text so far through `io.text`, until `io` yields `Finish` (returns the final
    /// transcript) or `Cancel` (returns [`LiveEnd::Cancelled`]).
    ///
    /// The engine's stream borrows its session and cannot be stored in a struct, so the
    /// whole job runs inside this one call and `io` is how the worker feeds it. An error
    /// from `io.next()` or from the engine ends the job with that error. Streaming drops
    /// the silence trimming and the hints: the transcript has `hints_used: false` and
    /// `speech_ms: None`.
    fn live(&mut self, opts: &JobOptions, io: &mut dyn LiveIo) -> Result<LiveEnd, EngineError>;
    /// Drops the loaded model, if any.
    fn unload(&mut self);
    /// A function that reads the graphics memory the engine holds now, in bytes, from
    /// any thread (`None` if it cannot tell). The default cannot.
    fn gpu_reader(&self) -> fn() -> Option<u64> {
        fn unknown() -> Option<u64> {
            None
        }
        unknown
    }
}

/// What a live job's input yields next. `Debug` shows only how many samples.
#[derive(Clone, PartialEq, Eq)]
pub enum LiveInput {
    /// More 16 kHz mono samples.
    Audio(Vec<i16>),
    /// The audio is complete: finish and return the transcript.
    Finish,
    /// Stop and drop everything. Also what the input yields when it ends or breaks (the
    /// worker then deals with the cause).
    Cancel,
}

impl std::fmt::Debug for LiveInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LiveInput::Audio(s) => write!(f, "Audio([{} samples])", s.len()),
            LiveInput::Finish => f.write_str("Finish"),
            LiveInput::Cancel => f.write_str("Cancel"),
        }
    }
}

/// How a live job talks to the worker: audio in, text out.
pub trait LiveIo {
    /// Waits for the next input. An error (for example audio that is not whole samples)
    /// ends the job as failed.
    fn next(&mut self) -> Result<LiveInput, EngineError>;
    /// Reports the full text so far. The engine calls it when the text changed; the
    /// worker also drops a repeat.
    fn text(&mut self, text: &str);
}

/// How a live job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEnd {
    /// The audio was finished; this is the final transcript.
    Finished(Transcript),
    /// The job was cancelled.
    Cancelled,
}

#[cfg(any(test, feature = "real-engine"))]
mod job;
pub mod prep;
#[cfg(feature = "real-engine")]
pub mod real;
#[cfg(feature = "real-engine")]
pub mod tiny_asr;
#[cfg(feature = "real-engine")]
pub mod transcribe_cpp;

/// The versions of the speech engines in this build, recorded in history.
pub const ENGINE_VERSION: &str = "transcribe-cpp 0.6.0, tinyasr 10";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_input_debug_shows_only_a_count() {
        let shown = format!("{:?}", LiveInput::Audio(vec![111, 222, 333]));
        assert_eq!(shown, "Audio([3 samples])");
        let end = LiveEnd::Finished(Transcript {
            raw: "my secret dictation".into(),
            ..Default::default()
        });
        assert!(!format!("{end:?}").contains("secret"));
    }

    #[test]
    fn error_codes_map() {
        let t = || WorkerText::new("x");
        assert_eq!(EngineError::Load(t()).code(), ErrorCode::Internal);
        assert_eq!(EngineError::BadAudio(t()).code(), ErrorCode::BadAudio);
        assert_eq!(EngineError::Internal(t()).code(), ErrorCode::Internal);
        assert_eq!(
            EngineError::BadAudio(WorkerText::new("abc"))
                .text()
                .as_str(),
            "abc"
        );
        assert!(!format!("{}", EngineError::Load(WorkerText::new("secret"))).contains("secret"));
    }
}
