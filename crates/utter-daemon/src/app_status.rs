//! What the menu bar app shows about the daemon. Built from the same parts as
//! `/v1/health`, in the same order of precedence, so the menu never says "ready" while
//! the API refuses requests. It carries no text: the menu has its own fixed text for
//! each value (texts from settings or the engine are never shown).

use crate::api::{DaemonState, Phase};
use crate::health::{ErrorReason, HealthSnapshot, State};

/// Why utter cannot transcribe, as the menu tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// utter's folder has unsafe permissions.
    UnsafeHome,
    /// The settings file has a problem.
    Settings,
    /// The chosen model cannot be used (not listed, missing, not verified).
    Model,
    /// The speech worker's own reason.
    Engine(ErrorReason),
}

/// The daemon's state for the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonPhase {
    /// Reading settings and clients.
    Starting,
    /// Loading the model ahead of requests.
    Loading,
    /// Ready (the model may be unloaded until the next request).
    Ready,
    /// Transcribing a request.
    Busy,
    /// Cannot transcribe.
    Error(Fault),
    /// Shutting down.
    Stopping,
}

/// Everything the menu shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStatus {
    /// The daemon's state.
    pub phase: DaemonPhase,
    /// Whether a dictation is kept that "Copy last transcript" can copy.
    pub has_last: bool,
    /// Whether the model is in memory (the start sound waits for it).
    pub loaded: bool,
    /// The model is being loaded ahead of a dictation.
    pub warming: bool,
    /// The self-test is going on. `Some(true)`: this model was never tested here, and
    /// dictation waits for the result; otherwise the test gives way to a dictation.
    pub checking: Option<bool>,
    /// The worker runs in its sandbox (the menu warns when it does not).
    pub sandbox_on: bool,
    /// The dictation settings, as applied.
    pub dictation: DictationSettings,
    /// `idle_unload_minutes`, as applied (the "Unload after" submenu).
    pub idle_unload_minutes: u32,
}

/// The settings the menu bar app's dictation follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DictationSettings {
    /// Dictation on.
    pub on: bool,
    /// The trigger key.
    pub key: utter_core::config::DictationKey,
    /// Hold or tap.
    pub mode: utter_core::config::DictationMode,
    /// Words while the user speaks.
    pub live: utter_core::config::DictationLive,
    /// Control at the end: thrown away; with a short tap: the last one is taken back.
    pub control_undoes: bool,
    /// Sounds on.
    pub sounds: bool,
    /// Typed or clipboard.
    pub output: utter_core::config::Output,
    /// The floating capsule on.
    pub indicator: bool,
    /// Captures (recordings, sharing) may show the capsule.
    pub capturable: bool,
    /// How long the capsule shows a problem.
    pub message_for: std::time::Duration,
}

impl Default for DictationSettings {
    fn default() -> Self {
        DictationSettings {
            on: true,
            key: utter_core::config::DictationKey::RightOption,
            mode: utter_core::config::DictationMode::Hold,
            live: utter_core::config::DictationLive::Off,
            control_undoes: false,
            sounds: true,
            output: utter_core::config::Output::Type,
            indicator: true,
            capturable: false,
            message_for: std::time::Duration::from_secs(2),
        }
    }
}

/// The menu's phase from the daemon's state and the supervisor's snapshot.
pub fn phase_of(daemon: &DaemonState, snap: &HealthSnapshot) -> DaemonPhase {
    match daemon.phase {
        Phase::Starting => return DaemonPhase::Starting,
        Phase::Stopping => return DaemonPhase::Stopping,
        Phase::Running => {}
    }
    if daemon.home_unsafe {
        return DaemonPhase::Error(Fault::UnsafeHome);
    }
    if daemon.settings_problem.is_some() {
        return DaemonPhase::Error(Fault::Settings);
    }
    if daemon.model_problem.is_some() {
        return DaemonPhase::Error(Fault::Model);
    }
    match snap.state {
        State::Error(reason) => DaemonPhase::Error(Fault::Engine(reason)),
        State::Loading => DaemonPhase::Loading,
        State::Ready if snap.busy => DaemonPhase::Busy,
        State::Ready => DaemonPhase::Ready,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon(phase: Phase) -> DaemonState {
        DaemonState {
            phase,
            settings_problem: None,
            model_problem: None,
            home_unsafe: false,
        }
    }

    fn snap(state: State, busy: bool) -> HealthSnapshot {
        HealthSnapshot {
            state,
            loaded: false,
            busy,
            model: None,
            worker_pid: None,
            busy_until: None,
            info: None,
            unload_at: None,
            warming: false,
            sandbox_on: false,
            sandbox_check: crate::health::SandboxCheck::NotRun,
        }
    }

    #[test]
    fn the_phase_follows_health_precedence() {
        let ready = snap(State::Ready, false);
        let broken = snap(State::Error(ErrorReason::CrashLoop), false);
        assert_eq!(
            phase_of(&daemon(Phase::Starting), &broken),
            DaemonPhase::Starting
        );
        assert_eq!(
            phase_of(&daemon(Phase::Stopping), &ready),
            DaemonPhase::Stopping
        );
        let mut d = daemon(Phase::Running);
        d.model_problem = Some("missing".into());
        assert_eq!(phase_of(&d, &broken), DaemonPhase::Error(Fault::Model));
        d.settings_problem = Some("bad".into());
        assert_eq!(phase_of(&d, &ready), DaemonPhase::Error(Fault::Settings));
        d.home_unsafe = true;
        assert_eq!(phase_of(&d, &ready), DaemonPhase::Error(Fault::UnsafeHome));
        let d = daemon(Phase::Running);
        assert_eq!(
            phase_of(&d, &broken),
            DaemonPhase::Error(Fault::Engine(ErrorReason::CrashLoop))
        );
        assert_eq!(
            phase_of(&d, &snap(State::Loading, true)),
            DaemonPhase::Loading
        );
        assert_eq!(phase_of(&d, &snap(State::Ready, true)), DaemonPhase::Busy);
        assert_eq!(phase_of(&d, &ready), DaemonPhase::Ready);
    }
}
