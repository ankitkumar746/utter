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

/// One change to make to the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// New status line.
    Status(&'static str),
    /// New icon.
    Icon(Icon),
    /// Copy clickable or not.
    Copy(bool),
    /// Quit clickable or not.
    Quit(bool),
}

/// What differs between the menu shown and the one wanted. The menu is touched only
/// where something changed (rewriting an unchanged status item can make the icon
/// vanish; Handy issue 1948).
pub fn changes(shown: &MenuView, wanted: &MenuView) -> Vec<Change> {
    let mut out = Vec::new();
    if shown.status != wanted.status {
        out.push(Change::Status(wanted.status));
    }
    if shown.icon != wanted.icon {
        out.push(Change::Icon(wanted.icon));
    }
    if shown.copy_enabled != wanted.copy_enabled {
        out.push(Change::Copy(wanted.copy_enabled));
    }
    if shown.quit_enabled != wanted.quit_enabled {
        out.push(Change::Quit(wanted.quit_enabled));
    }
    out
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
        Fault::Engine(ErrorReason::Sandbox) => "utter: error — the speech worker's sandbox failed",
        Fault::Engine(ErrorReason::SandboxCpu) => {
            "utter: error — the sandbox kept the model off the GPU"
        }
        Fault::Settings => "utter: error — the settings file has a problem",
        Fault::UnsafeHome => "utter: error — utter's folder is not private",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(phase: DaemonPhase, has_last: bool) -> MenuView {
        view(&AppStatus {
            phase,
            has_last,
            loaded: false,
            warming: false,
            sandbox_on: true,
            dictation: Default::default(),
        })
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
            (
                Fault::Engine(ErrorReason::Sandbox),
                "the speech worker's sandbox failed",
            ),
            (
                Fault::Engine(ErrorReason::SandboxCpu),
                "the sandbox kept the model off the GPU",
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
    fn only_what_changed_is_touched() {
        let ready = at(DaemonPhase::Ready, false);
        assert_eq!(changes(&ready, &ready), vec![]);
        assert_eq!(
            changes(&ready, &at(DaemonPhase::Busy, true)),
            vec![
                Change::Status("utter: busy with another app"),
                Change::Icon(Icon::Transcribing),
                Change::Copy(true),
            ]
        );
        assert_eq!(
            changes(&ready, &at(DaemonPhase::Stopping, false)),
            vec![Change::Status("utter: stopping…"), Change::Quit(false)]
        );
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
