//! Data types shared by the daemon, the worker and the engine.
//!
//! They live here, not in the engine crate, because the daemon-worker pipe carries them
//! and this crate must not depend on the engine. Types that hold transcript text or
//! vocabulary hints print a redacted `Debug`, so a stray `{:?}` cannot leak them.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The `options` part of a transcription request, as the contract defines it. Every
/// field is optional; unknown fields are ignored, so clients can use options that a
/// later utter adds (the contract's compatibility rule).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestOptions {
    /// Requested language (ISO code), or `None` to let the model decide.
    pub lang: Option<String>,
    /// Vocabulary hints. Checked with [`crate::limits::check_hints`].
    pub hints: Vec<String>,
    /// Whether `text` is changed by the user's word list (`raw` never is).
    pub correct: bool,
    /// Whether this recording may be kept under the "keep the last N" setting.
    pub keep: bool,
    /// Trim silence for this request; `None` follows the user's setting.
    pub trim_silence: Option<bool>,
    /// The longest this request waits for its turn, in ms; never longer than the app's
    /// limit. `None`: the app's limit.
    pub wait_ms: Option<u64>,
}

impl Default for RequestOptions {
    fn default() -> Self {
        RequestOptions {
            lang: None,
            hints: Vec::new(),
            correct: false,
            keep: true,
            trim_silence: None,
            wait_ms: None,
        }
    }
}

impl fmt::Debug for RequestOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestOptions")
            .field(
                "lang",
                &self
                    .lang
                    .as_ref()
                    .map(|l| format!("[{} chars]", l.chars().count())),
            )
            .field("hints", &format_args!("[{} hints]", self.hints.len()))
            .field("correct", &self.correct)
            .field("keep", &self.keep)
            .field("trim_silence", &self.trim_silence)
            .field("wait_ms", &self.wait_ms)
            .finish()
    }
}

/// What the worker needs to run one job: the client's language and hints plus utter's
/// own settings.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOptions {
    /// Requested language (ISO code), or `None` to let the model decide.
    pub lang: Option<String>,
    /// Vocabulary hints.
    pub hints: Vec<String>,
    /// Whether silence is trimmed before transcribing.
    pub trim_silence: bool,
}

impl fmt::Debug for JobOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobOptions")
            .field(
                "lang",
                &self
                    .lang
                    .as_ref()
                    .map(|l| format!("[{} chars]", l.chars().count())),
            )
            .field("hints", &format_args!("[{} hints]", self.hints.len()))
            .field("trim_silence", &self.trim_silence)
            .finish()
    }
}

/// A stretch of a recording where text may be missing, in ms from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    /// Where it starts.
    pub start_ms: u64,
    /// Where it ends.
    pub end_ms: u64,
}

/// The engine's output for one recording.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// The text as the model produced it.
    pub raw: String,
    /// The language actually used.
    pub lang: String,
    /// Whether the vocabulary hints were applied.
    pub hints_used: bool,
    /// How much speech the silence detector kept, in ms; `None` when silence was not
    /// trimmed (switched off, or the detector is missing or failed).
    #[serde(default)]
    pub speech_ms: Option<u64>,
    /// The engine stopped early and `raw` is only the part it got.
    #[serde(default)]
    pub incomplete: bool,
    /// Where text may be missing: speech without a word, or the engine stopped early.
    #[serde(default)]
    pub gaps: Vec<Gap>,
}

impl fmt::Debug for Transcript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transcript")
            .field("raw", &format_args!("[{} chars]", self.raw.chars().count()))
            .field(
                "lang",
                &format_args!("[{} chars]", self.lang.chars().count()),
            )
            .field("hints_used", &self.hints_used)
            .field("speech_ms", &self.speech_ms)
            .field("incomplete", &self.incomplete)
            .field("gaps", &self.gaps.len())
            .finish()
    }
}

/// What a loaded model can do. Its strings come from the worker, so `Debug` shows
/// only how many languages there are.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineInfo {
    /// The model's ID in utter's model list.
    pub model_id: ModelId,
    /// Languages the model supports (ISO codes).
    pub languages: Vec<String>,
    /// Whether the model accepts vocabulary hints.
    pub supports_hints: bool,
    /// Whether the model can stream (live text, later).
    pub supports_streaming: bool,
    /// Where the model runs. Missing from workers older than Stage B M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<Backend>,
}

/// Where a loaded model runs. A closed set, so the worker's own text is never shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// The GPU (Metal).
    Gpu,
    /// The CPU: the GPU was not used.
    Cpu,
    /// Anything else the engine reports.
    #[serde(other)]
    Other,
}

impl Backend {
    /// From the engine's backend name (`MTL0`, `Metal`, `CPU`, ...).
    pub fn from_engine(name: &str) -> Backend {
        let name = name.to_ascii_lowercase();
        if name.starts_with("mtl") || name == "metal" {
            Backend::Gpu
        } else if name == "cpu" {
            Backend::Cpu
        } else {
            Backend::Other
        }
    }
}

impl fmt::Debug for EngineInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineInfo")
            .field("model_id", &self.model_id)
            .field(
                "languages",
                &format_args!("[{} languages]", self.languages.len()),
            )
            .field("supports_hints", &self.supports_hints)
            .field("supports_streaming", &self.supports_streaming)
            .finish()
    }
}

/// A model's ID: 1 to 64 characters of letters, digits, `.`, `_` and `-`, starting with
/// a letter or digit. It can never contain a path separator or a sentence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelId(String);

/// Why a string is not a valid model ID.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "model IDs are 1 to 64 characters of letters, digits, '.', '_' and '-', starting with a letter or digit"
)]
pub struct BadModelId;

impl FromStr for ModelId {
    type Err = BadModelId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let ok_char = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
        let valid = (1..=64).contains(&s.len())
            && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes().all(ok_char);
        if valid {
            Ok(ModelId(s.to_owned()))
        } else {
            Err(BadModelId)
        }
    }
}

impl ModelId {
    /// The ID as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ModelId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ModelId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Error codes, as in the contract's error responses, the worker's failures and the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// 400 `bad_audio`.
    BadAudio,
    /// 400 `bad_options`.
    BadOptions,
    /// 413 `too_large`.
    TooLarge,
    /// 415 `bad_format`.
    BadFormat,
    /// 429 `busy`.
    Busy,
    /// 503 `not_ready`.
    NotReady,
    /// 504 `timeout`.
    Timeout,
    /// The client hung up.
    Cancelled,
    /// 401, wrong or missing token.
    Unauthorized,
    /// An unexpected failure.
    Internal,
    /// No such path (HTTP 404).
    NotFound,
    /// A known path with the wrong method (HTTP 405).
    MethodNotAllowed,
}

impl ErrorCode {
    /// Every code. Adding a variant without listing it here fails to compile (below).
    pub const ALL: [ErrorCode; 12] = [
        ErrorCode::BadAudio,
        ErrorCode::BadOptions,
        ErrorCode::TooLarge,
        ErrorCode::BadFormat,
        ErrorCode::Busy,
        ErrorCode::NotReady,
        ErrorCode::Timeout,
        ErrorCode::Cancelled,
        ErrorCode::Unauthorized,
        ErrorCode::Internal,
        ErrorCode::NotFound,
        ErrorCode::MethodNotAllowed,
    ];

    /// Whether a client can receive this code (`cancelled` is only logged: the client
    /// is gone).
    pub fn sent_to_clients(self) -> bool {
        match self {
            ErrorCode::Cancelled => false,
            ErrorCode::BadAudio
            | ErrorCode::BadOptions
            | ErrorCode::TooLarge
            | ErrorCode::BadFormat
            | ErrorCode::Busy
            | ErrorCode::NotReady
            | ErrorCode::Timeout
            | ErrorCode::Unauthorized
            | ErrorCode::Internal
            | ErrorCode::NotFound
            | ErrorCode::MethodNotAllowed => true,
        }
    }

    /// The code as written in responses and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::BadAudio => "bad_audio",
            ErrorCode::BadOptions => "bad_options",
            ErrorCode::TooLarge => "too_large",
            ErrorCode::BadFormat => "bad_format",
            ErrorCode::Busy => "busy",
            ErrorCode::NotReady => "not_ready",
            ErrorCode::Timeout => "timeout",
            ErrorCode::Cancelled => "cancelled",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::Internal => "internal",
            ErrorCode::NotFound => "not_found",
            ErrorCode::MethodNotAllowed => "method_not_allowed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_options_example_parses() {
        let o: RequestOptions = serde_json::from_str(
            r#"{"lang": "en", "hints": ["switchboard", "htmx"], "correct": false, "keep": true}"#,
        )
        .expect("contract example");
        assert_eq!(o.lang.as_deref(), Some("en"));
        assert_eq!(o.hints, vec!["switchboard".to_owned(), "htmx".to_owned()]);
        assert!(!o.correct);
        assert!(o.keep);
    }

    #[test]
    fn options_default_keep_true_and_ignore_unknown() {
        let o: RequestOptions = serde_json::from_str(r#"{"future_option": 1}"#).expect("parses");
        assert!(o.keep);
        assert!(o.hints.is_empty());
        assert_eq!(o.lang, None);
    }

    #[test]
    fn debug_never_shows_text_or_hints() {
        let t = Transcript {
            raw: "my secret dictation".into(),
            lang: "en".into(),
            hints_used: true,
            ..Default::default()
        };
        let j = JobOptions {
            lang: None,
            hints: vec!["privateword".into()],
            trim_silence: true,
        };
        let r = RequestOptions {
            hints: vec!["privateword".into()],
            ..RequestOptions::default()
        };
        for shown in [format!("{t:?}"), format!("{j:?}"), format!("{r:?}")] {
            assert!(
                !shown.contains("secret") && !shown.contains("privateword"),
                "{shown}"
            );
        }
        assert!(format!("{t:?}").contains("19 chars"));
    }

    #[test]
    fn transcript_lang_and_languages_redacted() {
        let t = Transcript {
            raw: String::new(),
            lang: "secretlang".into(),
            hints_used: false,
            ..Default::default()
        };
        let e = EngineInfo {
            model_id: "m".parse().expect("m"),
            languages: vec!["secretlang".into()],
            supports_hints: false,
            supports_streaming: false,
            backend: None,
        };
        for shown in [format!("{t:?}"), format!("{e:?}")] {
            assert!(!shown.contains("secretlang"), "{shown}");
        }
    }

    #[test]
    fn engine_info_backend_is_optional_and_closed() {
        let old =
            r#"{"model_id":"m","languages":[],"supports_hints":false,"supports_streaming":false}"#;
        let e: EngineInfo = serde_json::from_str(old).expect("a frame without backend");
        assert_eq!(e.backend, None);
        for (text, want) in [
            ("gpu", Backend::Gpu),
            ("cpu", Backend::Cpu),
            ("npu", Backend::Other),
        ] {
            let json = old.replace('}', &format!(r#","backend":"{text}"}}"#));
            let e: EngineInfo = serde_json::from_str(&json).expect("with backend");
            assert_eq!(e.backend, Some(want), "{text}");
        }
    }

    #[test]
    fn backend_names_from_the_engine() {
        assert_eq!(Backend::from_engine("MTL0"), Backend::Gpu);
        assert_eq!(Backend::from_engine("Metal"), Backend::Gpu);
        assert_eq!(Backend::from_engine("CPU"), Backend::Cpu);
        assert_eq!(Backend::from_engine("BLAS"), Backend::Other);
    }

    #[test]
    fn option_lang_redacted_in_debug() {
        let j = JobOptions {
            lang: Some("secretlang".into()),
            hints: vec![],
            trim_silence: true,
        };
        let r = RequestOptions {
            lang: Some("secretlang".into()),
            ..RequestOptions::default()
        };
        for shown in [format!("{j:?}"), format!("{r:?}")] {
            assert!(!shown.contains("secretlang"), "{shown}");
        }
    }

    #[test]
    fn model_id_rules() {
        for ok in [
            "parakeet-unified-en-0.6b",
            "parakeet-unified-en-0.6b-Q8_0",
            "a",
            "whisper.base",
        ] {
            assert!(ok.parse::<ModelId>().is_ok(), "{ok}");
        }
        for bad in [
            "",
            "../x",
            "a/b",
            ".hidden",
            "-x",
            "my secret dictation",
            "a\nb",
            &"a".repeat(65),
        ] {
            assert!(bad.parse::<ModelId>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn model_id_deserialize_validates() {
        assert!(serde_json::from_str::<ModelId>("\"../x\"").is_err());
        assert_eq!(
            serde_json::from_str::<ModelId>("\"m-1\"")
                .expect("ok")
                .as_str(),
            "m-1"
        );
    }

    #[test]
    fn error_codes_serialize_snake_case() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::BadAudio).expect("json"),
            "\"bad_audio\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::NotReady).expect("json"),
            "\"not_ready\""
        );
        assert_eq!(ErrorCode::TooLarge.as_str(), "too_large");
    }
}
