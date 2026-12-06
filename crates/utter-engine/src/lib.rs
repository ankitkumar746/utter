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
}

impl EngineError {
    /// The error code sent back to the daemon. A load failure is `internal`; the daemon
    /// knows it is a load failure from the frame it answers.
    pub fn code(&self) -> ErrorCode {
        match self {
            EngineError::BadAudio(_) => ErrorCode::BadAudio,
            EngineError::Load(_) | EngineError::Internal(_) => ErrorCode::Internal,
        }
    }

    /// The engine's own description.
    pub fn text(&self) -> &WorkerText {
        match self {
            EngineError::Load(t) | EngineError::BadAudio(t) | EngineError::Internal(t) => t,
        }
    }
}

/// A speech engine as the worker uses it. One model at a time.
pub trait Engine: Send {
    /// Loads a model, replacing any loaded one.
    fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError>;
    /// Transcribes 16 kHz mono samples.
    fn transcribe(&mut self, samples: &[i16], opts: &JobOptions)
    -> Result<Transcript, EngineError>;
    /// Drops the loaded model, if any.
    fn unload(&mut self);
}

pub mod prep;
#[cfg(feature = "real-engine")]
pub mod transcribe_cpp;

/// The speech engine's version, recorded in history.
pub const ENGINE_VERSION: &str = "transcribe-cpp 0.5.1";

#[cfg(test)]
mod tests {
    use super::*;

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
