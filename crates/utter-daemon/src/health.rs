//! The supervisor's state as health reports it (spec section 8).
//!
//! A [`HealthSnapshot`] is replaced as a whole whenever something changes and read
//! without waiting, so `/v1/health` answers fast in every state.

use std::time::Instant;

use utter_core::types::{EngineInfo, ModelId};

/// Why utter cannot transcribe. Each has a fixed text for health's `detail` and for
/// notifications; no text from the worker is ever shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorReason {
    /// No model has been chosen.
    NoModel,
    /// The model file is missing, damaged or not supported by this engine.
    ModelLoadFailed,
    /// The worker crashed repeatedly; utter tries again by itself shortly.
    CrashLoop,
    /// The worker crashed repeatedly again; it stays stopped until `utter restart`.
    CrashLoopStuck,
    /// The worker is from a different build of utter.
    Updated,
    /// The worker went over the hard memory limit.
    MemoryLimit,
    /// The model gave wrong or empty text for utter's built-in clips.
    SelfTestFailed,
    /// The worker could not start inside its sandbox (`worker_sandbox`).
    Sandbox,
    /// Inside its sandbox the model would run on the CPU, not the GPU.
    SandboxCpu,
}

impl ErrorReason {
    /// The fixed text shown to a person.
    pub fn detail(self) -> &'static str {
        match self {
            ErrorReason::NoModel => {
                "no model chosen; see `utter models list`, then `utter models download <model>` and `utter models use <model>`"
            }
            ErrorReason::ModelLoadFailed => {
                "the model file could not be loaded; run `utter doctor`"
            }
            ErrorReason::CrashLoop => {
                "the speech worker keeps crashing; utter will try again in a minute"
            }
            ErrorReason::CrashLoopStuck => {
                "the speech worker keeps crashing; run `utter doctor`, then `utter restart`"
            }
            ErrorReason::Updated => "utter was updated; run `utter restart`",
            ErrorReason::MemoryLimit => {
                "the speech worker went over its memory limit; utter will try again in a minute"
            }
            ErrorReason::SelfTestFailed => "the model failed its self-test; run `utter doctor`",
            ErrorReason::Sandbox => {
                "the speech worker could not start in its sandbox; run `utter doctor`"
            }
            ErrorReason::SandboxCpu => {
                "inside its sandbox the model would run on the CPU, not the GPU; run `utter doctor`"
            }
        }
    }
}

/// The health state, within the contract's values (`starting` belongs to the daemon).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Loading the model ahead of any request (unload off, or the self-test).
    Loading,
    /// Ready to transcribe; the model may or may not be in memory.
    Ready,
    /// Cannot transcribe, for the given reason.
    Error(ErrorReason),
}

/// Everything health reports about transcription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthSnapshot {
    /// The state.
    pub state: State,
    /// Whether a model is in memory.
    pub loaded: bool,
    /// Whether a job (or a load for one) is running.
    pub busy: bool,
    /// The active model.
    pub model: Option<ModelId>,
    /// The worker's process ID, while one runs.
    pub worker_pid: Option<u32>,
    /// When the running job is expected to finish, if known.
    pub busy_until: Option<Instant>,
    /// What the active model can do, known once it has loaded (kept while it is
    /// unloaded; cleared when the model changes).
    pub info: Option<EngineInfo>,
    /// When the idle model will be unloaded, if a timer is running.
    pub unload_at: Option<Instant>,
    /// The model is being loaded ahead of requests (`POST /v1/warm` or a re-warm). The
    /// state stays `ready`; a job that arrives waits for it.
    pub warming: bool,
    /// Whether the worker runs in its sandbox (the setting, when a sandbox exists).
    pub sandbox_on: bool,
    /// The sandbox self-check's result, while the sandbox is on.
    pub sandbox_check: SandboxCheck,
}

/// The worker sandbox's self-check, run before the first sandboxed worker starts and
/// again each time the sandbox is turned back on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxCheck {
    /// Not run yet.
    NotRun,
    /// Every try was refused.
    Passed,
    /// The worker reached something it must not; no worker starts.
    Leaked,
}

impl SandboxCheck {
    /// The name in `/v1/status`.
    pub fn as_str(self) -> &'static str {
        match self {
            SandboxCheck::NotRun => "not_run",
            SandboxCheck::Passed => "passed",
            SandboxCheck::Leaked => "leaked",
        }
    }
}
