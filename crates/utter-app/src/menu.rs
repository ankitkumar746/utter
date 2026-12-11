//! What the menu shows for each state: fixed texts only (never text from settings or
//! the engine), the icon, and which items can be clicked.

use utter_daemon::app_status::{AppStatus, DaemonPhase, Fault};
use utter_daemon::health::ErrorReason;

/// The menu bar icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// Starting, loading or ready.
    Idle,
    /// Recording while Right Option is held (M4).
    Listening,
    /// Turning speech into text, or another app's request.
    Transcribing,
    /// An error.
    Attention,
}

/// Everything the menu shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuView {
    /// The first line, which cannot be clicked.
    pub status: &'static str,
    /// The icon.
    pub icon: Icon,
    /// Whether "Copy last transcript" can be clicked.
    pub copy_enabled: bool,
    /// Whether "Quit utter" can be clicked (not while stopping: a second shutdown
    /// request would cut a running job's grace short).
    pub quit_enabled: bool,
}

/// The menu for a daemon state.
pub fn view(status: &AppStatus) -> MenuView {
    let (text, icon) = match status.phase {
        DaemonPhase::Starting => ("utter: starting…", Icon::Idle),
        DaemonPhase::Loading => ("utter: loading model…", Icon::Idle),
        DaemonPhase::Ready => ("utter: ready", Icon::Idle),
        DaemonPhase::Busy => ("utter: busy with another app", Icon::Transcribing),
        DaemonPhase::Stopping => ("utter: stopping…", Icon::Idle),
        DaemonPhase::Error(fault) => (error_text(fault), Icon::Attention),
    };
    let stopping = status.phase == DaemonPhase::Stopping;
    MenuView {
        status: text,
        icon,
        copy_enabled: status.has_last && !stopping,
        quit_enabled: !stopping,
    }
}

/// Short, fixed error texts; `utter status` and `utter doctor` give the details.
fn error_text(fault: Fault) -> &'static str {
    match fault {
        Fault::Engine(ErrorReason::NoModel) => "utter: error — no model chosen",
        Fault::Engine(ErrorReason::ModelLoadFailed) | Fault::Model => {
            "utter: error — the model could not be loaded"
        }
        Fault::Engine(ErrorReason::CrashLoop | ErrorReason::CrashLoopStuck) => {
            "utter: error — the speech worker keeps crashing"
        }
        Fault::Engine(ErrorReason::Updated) => {
            "utter: error — utter was updated; run utter restart"
        }
        Fault::Engine(ErrorReason::MemoryLimit) => {
            "utter: error — the speech worker used too much memory"
        }
        Fault::Engine(ErrorReason::SelfTestFailed) => {
            "utter: error — the model failed its self-test"
        }
        Fault::Settings => "utter: error — the settings file has a problem",
        Fault::UnsafeHome => "utter: error — utter's folder is not private",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(phase: DaemonPhase, has_last: bool) -> MenuView {
        view(&AppStatus { phase, has_last })
    }

    #[test]
    fn each_state_has_its_text_and_icon() {
        let rows = [
            (DaemonPhase::Starting, "utter: starting…", Icon::Idle),
            (DaemonPhase::Loading, "utter: loading model…", Icon::Idle),
            (DaemonPhase::Ready, "utter: ready", Icon::Idle),
            (
                DaemonPhase::Busy,
                "utter: busy with another app",
                Icon::Transcribing,
            ),
            (DaemonPhase::Stopping, "utter: stopping…", Icon::Idle),
        ];
        for (phase, text, icon) in rows {
            let v = at(phase.clone(), false);
            assert_eq!((v.status, v.icon), (text, icon), "{phase:?}");
        }
    }

    #[test]
    fn errors_have_short_fixed_texts_and_the_attention_icon() {
        let rows = [
            (Fault::Engine(ErrorReason::NoModel), "no model chosen"),
            (
                Fault::Engine(ErrorReason::ModelLoadFailed),
                "the model could not be loaded",
            ),
            (Fault::Model, "the model could not be loaded"),
            (
                Fault::Engine(ErrorReason::CrashLoop),
                "the speech worker keeps crashing",
            ),
            (
                Fault::Engine(ErrorReason::CrashLoopStuck),
                "the speech worker keeps crashing",
            ),
            (
                Fault::Engine(ErrorReason::Updated),
                "utter was updated; run utter restart",
            ),
            (
                Fault::Engine(ErrorReason::MemoryLimit),
                "the speech worker used too much memory",
            ),
            (
                Fault::Engine(ErrorReason::SelfTestFailed),
                "the model failed its self-test",
            ),
            (Fault::Settings, "the settings file has a problem"),
            (Fault::UnsafeHome, "utter's folder is not private"),
        ];
        for (fault, detail) in rows {
            let v = at(DaemonPhase::Error(fault), false);
            assert_eq!(v.status, format!("utter: error — {detail}"), "{fault:?}");
            assert_eq!(v.icon, Icon::Attention);
            assert!(v.quit_enabled);
        }
    }

    #[test]
    fn copy_needs_a_dictation_and_quit_is_off_while_stopping() {
        assert!(!at(DaemonPhase::Ready, false).copy_enabled);
        assert!(at(DaemonPhase::Ready, true).copy_enabled);
        assert!(at(DaemonPhase::Busy, true).copy_enabled);
        let stopping = at(DaemonPhase::Stopping, true);
        assert!(!stopping.copy_enabled && !stopping.quit_enabled);
        assert!(at(DaemonPhase::Starting, false).quit_enabled);
    }
}
