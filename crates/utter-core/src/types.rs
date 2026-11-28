//! Data types shared by the daemon, the worker and the engine.
//!
//! They live here, not in the engine crate, because the daemon-worker pipe carries them
//! and this crate must not depend on the engine.

use serde::{Deserialize, Serialize};

/// Options a client may send with a transcription request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscribeOptions {
    /// Requested language (ISO code), or `None` to let the model decide.
    pub lang: Option<String>,
    /// Vocabulary hints. Checked with [`crate::limits::check_hints`].
    pub hints: Vec<String>,
    /// Whether silence is trimmed before transcribing.
    pub trim_silence: bool,
}

/// The engine's output for one recording.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// The text as the model produced it.
    pub raw: String,
    /// The language actually used.
    pub lang: String,
    /// Whether the vocabulary hints were applied.
    pub hints_used: bool,
}

/// What a loaded model can do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineInfo {
    /// The model's ID in utter's model list.
    pub model_id: String,
    /// Languages the model supports (ISO codes).
    pub languages: Vec<String>,
    /// Whether the model accepts vocabulary hints.
    pub supports_hints: bool,
    /// Whether the model can stream (live text, later).
    pub supports_streaming: bool,
}
