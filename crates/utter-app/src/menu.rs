//! What the menu shows for each state: fixed texts (never text from settings or the
//! engine; only a mic's or an app's name is filled in), the icon, and which items can be clicked.

use utter_core::config::{DictationKey, DictationLive, DictationMode, Output};
use utter_daemon::app_status::{AppStatus, DaemonPhase, DictationSettings, Fault};
use utter_daemon::dictation::DictationError;
use utter_daemon::health::ErrorReason;

pub use crate::dictation::Phase;
use crate::dictation::{Failure, MicError};
use crate::quick::{Moved, NotUndone};

/// The dictation side of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dictation {
    /// The flow's phase; `None` when it is not running (no key access).
    pub phase: Option<Phase>,
    /// A failure happened in the last few seconds (the icon shows it).
    pub recent_failure: bool,
    /// A tap started this recording, and another tap ends it.
    pub latched: bool,
    /// Text that could not be pasted is kept for "Copy last transcript".
    pub unsent: bool,
    /// Input Monitoring granted.
    pub keys: bool,
    /// Microphone not refused.
    pub microphone: bool,
    /// Pasting is allowed (macOS 27.3: in at least one app).
    pub post: bool,
    /// macOS 27.3 and later: pasting is allowed app by app, with no restart.
    pub chosen_apps: bool,
    /// The last dictation was only copied, because the user has not chosen this app.
    pub other_app: Option<String>,
    /// The name of the mic last opened, for the menu's line about a mic problem.
    pub mic: Option<String>,
}

impl Default for Dictation {
    fn default() -> Self {
        Dictation {
            phase: Some(Phase::Idle),
            latched: false,
            recent_failure: false,
            unsent: false,
            keys: true,
            microphone: true,
            post: true,
            chosen_apps: false,
            other_app: None,
            mic: None,
        }
    }
}

/// A System Settings privacy pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    /// Input Monitoring (the trigger key).
    InputMonitoring,
    /// Microphone.
    Microphone,
    /// Accessibility (pressing ⌘V).
    Accessibility,
}

impl Pane {
    /// Its System Settings address (fixed text, opened with `/usr/bin/open`).
    pub fn url(self) -> &'static str {
        match self {
            Pane::InputMonitoring => {
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_ListenEvent"
            }
            Pane::Microphone => {
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Microphone"
            }
            Pane::Accessibility => {
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility"
            }
        }
    }
}

/// The menu bar icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// Starting, loading or ready.
    Idle,
    /// Recording.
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
    /// The dictation line, which cannot be clicked.
    pub dictation: String,
    /// A clickable line that opens the Settings pane for a missing permission.
    pub fix: Option<(String, Pane)>,
    /// Whether "Copy last transcript" can be clicked.
    pub copy_enabled: bool,
    /// Whether "Quit utter" can be clicked (not while stopping: a second shutdown
    /// request would cut a running job's grace short).
    pub quit_enabled: bool,
}

/// The menu for a daemon state and the dictation flow.
pub fn view(status: &AppStatus, dictation: &Dictation) -> MenuView {
    // Without its key listener dictation never starts, so it cannot say it is switched off.
    let switched_off;
    let dictation = if dictation.phase.is_none() && !status.dictation.on {
        switched_off = Dictation {
            phase: Some(Phase::Off),
            ..dictation.clone()
        };
        &switched_off
    } else {
        dictation
    };
    let off = !status.sandbox_on;
    // Live words keep the engine busy while recording too.
    let ours = match dictation.phase {
        Some(Phase::Transcribing) => true,
        Some(Phase::Loading | Phase::Listening) => {
            crate::live::wanted(&status.dictation) != DictationLive::Off
        }
        _ => false,
    };
    let (text, icon) = match status.phase {
        DaemonPhase::Starting => ("utter: starting…", Icon::Idle),
        DaemonPhase::Loading | DaemonPhase::Ready if status.checking.is_some() => {
            ("utter: checking the model…", Icon::Idle)
        }
        DaemonPhase::Loading => ("utter: loading model…", Icon::Idle),
        DaemonPhase::Ready if off => ("utter: ready — sandbox OFF", Icon::Idle),
        DaemonPhase::Ready => ("utter: ready", Icon::Idle),
        // utter's own dictation is not "another app".
        DaemonPhase::Busy if ours && off => ("utter: ready — sandbox OFF", Icon::Transcribing),
        DaemonPhase::Busy if ours => ("utter: ready", Icon::Transcribing),
        DaemonPhase::Busy if off => (
            "utter: busy with another app — sandbox OFF",
            Icon::Transcribing,
        ),
        DaemonPhase::Busy => ("utter: busy with another app", Icon::Transcribing),
        DaemonPhase::Stopping => ("utter: stopping…", Icon::Idle),
        DaemonPhase::Error(fault) => (error_text(fault), Icon::Attention),
    };
    let (mut line, own_icon) = dictation_line(dictation, &status.dictation);
    if status.checking == Some(true) && dictation.keys && dictation.phase == Some(Phase::Idle) {
        line = "Dictation waits for that";
    }
    let stopping = status.phase == DaemonPhase::Stopping;
    MenuView {
        status: text,
        icon: own_icon.unwrap_or(icon),
        dictation: with_mic_name(line, dictation),
        fix: fix(dictation, status.dictation.output),
        copy_enabled: (status.has_last || dictation.unsent) && !stopping,
        quit_enabled: !stopping,
    }
}

/// The longest mic name shown; longer ones end in "…".
const MIC_NAME: usize = 32;

/// A mic problem's line names the mic, when it is about a mic that was there.
fn with_mic_name(line: &'static str, d: &Dictation) -> String {
    match (d.phase, d.mic.as_deref()) {
        (
            Some(Phase::Failed(Failure::Mic(
                MicError::Busy
                | MicError::SlowStart
                | MicError::NoSound
                | MicError::Disconnected
                | MicError::Muted
                | MicError::Failed,
            ))),
            Some(name),
        ) if !name.trim().is_empty() => {
            // One line, and a lone & would be taken as a menu shortcut marker.
            let name: String = name
                .trim()
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let short: String = if name.chars().count() > MIC_NAME {
                name.chars().take(MIC_NAME - 1).chain(['…']).collect()
            } else {
                name
            };
            format!("{line} ({})", short.replace('&', "&&"))
        }
        _ => line.to_owned(),
    }
}

/// The dictation line, and the icon it calls for (else the daemon's).
fn dictation_line(d: &Dictation, s: &DictationSettings) -> (&'static str, Option<Icon>) {
    match d.phase {
        Some(Phase::Off) => ("Dictation: off", None),
        // Without the permission macOS still accepts the key listener, and sends it nothing.
        Some(_) if !d.keys => ("Dictation: needs Input Monitoring", Some(Icon::Attention)),
        None => ("Dictation: needs Input Monitoring", Some(Icon::Attention)),
        Some(Phase::Idle) => (how_to(s.key, s.mode), None),
        Some(Phase::Loading) => ("Loading the model…", Some(Icon::Listening)),
        Some(Phase::Listening) if d.latched => (
            "Listening… tap the key again to stop",
            Some(Icon::Listening),
        ),
        Some(Phase::Listening) => ("Listening…", Some(Icon::Listening)),
        Some(Phase::Transcribing) => ("Transcribing…", Some(Icon::Transcribing)),
        // As the user wanted: nothing to look at.
        Some(Phase::Failed(f @ (Failure::Thrown | Failure::Undone))) => (failure_text(f), None),
        Some(Phase::Failed(f)) => (failure_text(f), d.recent_failure.then_some(Icon::Attention)),
    }
}

fn how_to(key: DictationKey, mode: DictationMode) -> &'static str {
    use DictationKey::{Fn, LeftOption, RightCommand, RightOption};
    match (mode, key) {
        (DictationMode::Hold, RightOption) => "Hold right ⌥ to dictate",
        (DictationMode::Hold, RightCommand) => "Hold right ⌘ to dictate",
        (DictationMode::Hold, Fn) => "Hold fn to dictate",
        (DictationMode::Hold, LeftOption) => "Hold left ⌥ to dictate",
        (DictationMode::Tap, RightOption) => "Tap right ⌥ to dictate",
        (DictationMode::Tap, RightCommand) => "Tap right ⌘ to dictate",
        (DictationMode::Tap, Fn) => "Tap fn to dictate",
        (DictationMode::Tap, LeftOption) => "Tap left ⌥ to dictate",
    }
}

pub(crate) fn failure_text(f: Failure) -> &'static str {
    match f {
        Failure::Mic(MicError::Denied) => "Mic access is off",
        Failure::Mic(MicError::NoDevice) => "No mic found",
        Failure::Mic(MicError::Busy) => "Another app is using the mic",
        Failure::Mic(MicError::SlowStart) => "The mic took too long to start",
        Failure::Mic(MicError::NoSound) => "No sound came from the mic",
        Failure::Mic(MicError::Disconnected) => "The mic was disconnected",
        Failure::Mic(MicError::Changed) => "The mic changed while recording",
        Failure::Mic(MicError::Muted) => "The mic is silent: muted?",
        Failure::Mic(MicError::Failed) => "The mic stopped working",
        Failure::SecureInput => "Not dictating into a password field",
        Failure::Checking => "Still checking the model: try again soon",
        Failure::Daemon(DictationError::Empty) => "Heard but no speech detected",
        Failure::Daemon(DictationError::Busy) => "Dictation failed: utter was busy",
        Failure::Daemon(DictationError::TooLong) => "Dictation failed: over 5 minutes",
        Failure::Daemon(DictationError::NoModel) => "Dictation failed: no model chosen",
        Failure::Daemon(DictationError::Timeout) => "Dictation failed: it took too long",
        Failure::Daemon(DictationError::ShuttingDown) => "Dictation dropped: utter is stopping",
        Failure::Daemon(
            DictationError::BadAudio
            | DictationError::NotReady
            | DictationError::Error(_)
            | DictationError::Failed(_),
        ) => "Dictation failed: see utter status",
        Failure::NotDelivered(_) => "Not pasted: use Copy last transcript",
        Failure::Copied => "Copied: press ⌘V to paste",
        Failure::Interrupted => "Dictation discarded (screen locked)",
        Failure::ClipboardNotRestored => "Typed; your clipboard was too large to put back",
        Failure::Thrown => "Thrown away",
        Failure::Undone => "Undone",
        Failure::NotUndone(NotUndone::Nothing) => "Nothing to undo",
        Failure::NotUndone(NotUndone::NotHere) => "Undo does not work in this app",
        Failure::NotUndone(NotUndone::TooLate) => "Not undone: over a minute ago",
        Failure::NotUndone(NotUndone::Moved(Moved::Typed)) => {
            "Not undone: you typed or clicked since"
        }
        Failure::NotUndone(NotUndone::Moved(Moved::App)) => "Not undone: you changed apps",
        Failure::NotUndone(NotUndone::NotPressed) => "utter could not press ⌘Z here",
    }
}

/// The missing permission that matters most, while dictation is meant to work; then the
/// app the last dictation could not be pasted in.
fn fix(d: &Dictation, output: Output) -> Option<(String, Pane)> {
    if d.phase == Some(Phase::Off) {
        return None;
    }
    if !d.keys {
        // macOS hands these two to a running app only after it restarts.
        Some((
            "Allow Input Monitoring, then restart utter…".to_owned(),
            Pane::InputMonitoring,
        ))
    } else if !d.microphone {
        Some(("Allow the microphone…".to_owned(), Pane::Microphone))
    } else if !d.post && output != Output::Clipboard {
        let text = if d.chosen_apps {
            "Let utter paste for you…"
        } else {
            "Let utter paste for you, then restart utter…"
        };
        Some((text.to_owned(), Pane::Accessibility))
    } else if let Some(app) = d
        .other_app
        .as_deref()
        .filter(|_| output != Output::Clipboard)
    {
        // A lone & would be taken as a menu shortcut marker.
        let app = app.replace('&', "&&");
        Some((format!("Let utter paste in {app}…"), Pane::Accessibility))
    } else {
        None
    }
}

/// One row of the menu, or a group of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// What utter is doing.
    Status,
    /// What dictation is doing.
    Dictation,
    /// A line between two parts.
    Line,
    /// "Copy last transcript".
    Copy,
    /// The settings submenus ([`setting_menus`]), then the [`hide_line`].
    Settings,
    /// "Open utter…": utter's window.
    Open,
    /// "About utter": the window's About page.
    About,
    /// "Quit utter".
    Quit,
}

/// The menu from top to bottom (user, 2026-12-22: Copy is a part of its own; 2026-12-25:
/// "Open utter…" just above Quit; 2026-12-26: "About utter" after it).
pub const ROWS: [Row; 11] = [
    Row::Status,
    Row::Dictation,
    Row::Line,
    Row::Copy,
    Row::Line,
    Row::Settings,
    Row::Line,
    Row::Open,
    Row::About,
    Row::Line,
    Row::Quit,
];

/// The permission line's place, while one is missing: after the status and dictation
/// lines.
pub const FIX_POSITION: usize = 2;

/// The place of "Undo last dictation", while it can work: after "Copy last transcript".
/// `fix`: the permission line is there.
pub fn undo_position(fix: bool) -> usize {
    let copy = ROWS.iter().position(|r| *r == Row::Copy);
    copy.map_or(0, |i| i + 1) + usize::from(fix)
}

/// One choice in a settings submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What it says.
    pub label: String,
    /// The value it sets, as TOML text.
    pub value: String,
    /// It is the one in use.
    pub checked: bool,
    /// It can be clicked (a value set by command that is no choice cannot).
    pub enabled: bool,
}

/// A submenu that sets one setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingMenu {
    /// The submenu's title.
    pub title: &'static str,
    /// The setting it writes.
    pub key: &'static str,
    /// Its choices.
    pub choices: Vec<Choice>,
}

/// The live words setting.
const LIVE_KEY: &str = "dictation_live";

/// Whether choosing `value` for `key` first needs the window about its accuracy: pasting
/// live words, when that is not already on.
pub fn needs_paste_window(key: &str, value: &str, now: DictationLive) -> bool {
    key == LIVE_KEY
        && now != DictationLive::Paste
        && value == format!("\"{}\"", DictationLive::Paste.as_str())
}

/// "Hide capsule in screen sharing", a line with a tick (user, 2026-12-24).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HideLine {
    /// What it says.
    pub label: &'static str,
    /// Ticked: the capsule is hidden.
    pub checked: bool,
}

impl HideLine {
    /// The setting it writes.
    pub const KEY: &str = "indicator_in_screen_capture";

    /// The setting's value, as TOML text, when the line is `ticked`.
    pub fn value(ticked: bool) -> &'static str {
        // The setting says "may be captured", the line says "hide".
        if ticked { "false" } else { "true" }
    }
}

/// The line for `status`.
pub fn hide_line(status: &AppStatus) -> HideLine {
    HideLine {
        label: "Hide capsule in screen sharing",
        checked: !status.dictation.capturable,
    }
}

/// The settings submenus for `status`, in the menu's order.
pub fn setting_menus(status: &AppStatus) -> [SettingMenu; 4] {
    choices(&status.dictation, status.idle_unload_minutes)
}

/// The choices for these settings: the menu's submenus, and utter's window uses the same.
pub fn choices(dictation: &DictationSettings, idle_unload_minutes: u32) -> [SettingMenu; 4] {
    let word = |label: &str, value: &str, checked| Choice {
        label: label.to_owned(),
        value: format!("\"{value}\""),
        checked,
        enabled: true,
    };
    let key = |label, key: DictationKey| word(label, key.as_str(), dictation.key == key);
    let mode = |label, m: DictationMode| word(label, m.as_str(), dictation.mode == m);
    let live = |label, l: DictationLive| word(label, l.as_str(), dictation.live == l);
    let fixed = unload_choices(0).len();
    // A tap on fn also opens the emoji picker (or whatever macOS's Globe key setting
    // says). Both together can still be set by command.
    let tap = dictation.mode == DictationMode::Tap;
    let fn_key = dictation.key == DictationKey::Fn;
    let not_with = |clash: bool, why: &str, c: Choice| {
        if clash {
            Choice {
                label: format!("{}: {why}", c.label),
                enabled: false,
                ..c
            }
        } else {
            c
        }
    };
    [
        SettingMenu {
            title: "Trigger key",
            key: "dictation_key",
            choices: vec![
                key("Right ⌥ Option", DictationKey::RightOption),
                key("Right ⌘ Command", DictationKey::RightCommand),
                not_with(tap, "hold only", key("fn (Globe)", DictationKey::Fn)),
                key("Left ⌥ Option", DictationKey::LeftOption),
            ],
        },
        SettingMenu {
            title: "Hold or tap",
            key: "dictation_mode",
            choices: vec![
                mode("Hold while speaking", DictationMode::Hold),
                not_with(
                    fn_key,
                    "not with fn",
                    mode("Tap to start, tap to stop", DictationMode::Tap),
                ),
            ],
        },
        SettingMenu {
            title: "Live words",
            key: LIVE_KEY,
            choices: vec![
                live("Off", DictationLive::Off),
                live("Preview: see words as you speak", DictationLive::Preview),
                live("Paste live: faster, more mistakes", DictationLive::Paste),
            ],
        },
        SettingMenu {
            title: "Unload after",
            key: "idle_unload_minutes",
            choices: unload_choices(idle_unload_minutes)
                .into_iter()
                .enumerate()
                .map(|(i, (label, minutes, checked))| Choice {
                    label,
                    value: minutes.to_string(),
                    checked,
                    enabled: i < fixed,
                })
                .collect(),
        },
    ]
}

/// The "Unload after" choices: (label, minutes, checked) for each choice; 0 is never.
/// A value set by command that is not a choice is added, checked, at the end.
fn unload_choices(current: u32) -> Vec<(String, u32, bool)> {
    const FIXED: [(&str, u32); 6] = [
        ("5 minutes", 5),
        ("10 minutes", 10),
        ("15 minutes", 15),
        ("30 minutes", 30),
        ("1 hour", 60),
        ("Never", 0),
    ];
    let mut out: Vec<_> = FIXED
        .iter()
        .map(|&(label, minutes)| (label.to_owned(), minutes, minutes == current))
        .collect();
    if !FIXED.iter().any(|&(_, minutes)| minutes == current) {
        let unit = if current == 1 { "minute" } else { "minutes" };
        out.push((format!("{current} {unit} (set by command)"), current, true));
    }
    out
}

/// One change to make to the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// New status line.
    Status(&'static str),
    /// New icon.
    Icon(Icon),
    /// New dictation line.
    Dictation(String),
    /// The permission line shown, changed or removed.
    Fix(Option<(String, Pane)>),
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
    if shown.dictation != wanted.dictation {
        out.push(Change::Dictation(wanted.dictation.clone()));
    }
    if shown.fix != wanted.fix {
        out.push(Change::Fix(wanted.fix.clone()));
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

    #[test]
    fn menu_checks_the_current_choice() {
        let c = unload_choices(15);
        assert_eq!(c.len(), 6);
        let checked: Vec<_> = c.iter().filter(|x| x.2).map(|x| x.1).collect();
        assert_eq!(checked, vec![15]);
        assert_eq!(c[2], ("15 minutes".to_owned(), 15, true));
    }

    #[test]
    fn menu_custom_one_minute_is_singular() {
        assert_eq!(
            unload_choices(1)[6].0,
            "1 minute (set by command)".to_owned()
        );
    }

    #[test]
    fn menu_never_is_zero() {
        let c = unload_choices(0);
        assert_eq!(c[5], ("Never".to_owned(), 0, true));
        assert_eq!(c.iter().filter(|x| x.2).count(), 1);
    }

    #[test]
    fn menu_shows_custom_value() {
        let c = unload_choices(7);
        assert_eq!(c.len(), 7);
        assert_eq!(c[6], ("7 minutes (set by command)".to_owned(), 7, true));
        assert_eq!(c.iter().filter(|x| x.2).count(), 1);
    }
    use crate::dictation::{Failure, MicError};
    use crate::output::Reason;
    use utter_daemon::dictation::DictationError;

    fn ready() -> AppStatus {
        AppStatus {
            phase: DaemonPhase::Ready,
            has_last: false,
            loaded: true,
            warming: false,
            checking: None,
            sandbox_on: true,
            dictation: Default::default(),
            idle_unload_minutes: 5,
        }
    }

    fn at(phase: DaemonPhase, has_last: bool) -> MenuView {
        view(
            &AppStatus {
                phase,
                has_last,
                ..ready()
            },
            &Dictation::default(),
        )
    }

    #[test]
    fn the_model_check_is_named_and_whether_dictation_waits() {
        let d = Dictation {
            phase: Some(Phase::Idle),
            keys: true,
            ..Dictation::default()
        };
        let at = |checking| {
            let status = AppStatus {
                phase: DaemonPhase::Loading,
                checking,
                ..ready()
            };
            view(&status, &d)
        };
        let v = at(Some(true));
        assert_eq!(v.status, "utter: checking the model…");
        assert_eq!(v.dictation, "Dictation waits for that");
        let v = at(Some(false));
        assert_eq!(v.status, "utter: checking the model…");
        assert_eq!(v.dictation, "Hold right ⌥ to dictate");
        assert_eq!(at(None).status, "utter: loading model…");
    }

    fn dictating(phase: Phase) -> MenuView {
        view(
            &ready(),
            &Dictation {
                phase: Some(phase),
                ..Dictation::default()
            },
        )
    }

    #[test]
    fn the_dictation_line_names_the_key_and_the_mode() {
        let line = |key, mode, phase| {
            let mut s = ready();
            s.dictation.key = key;
            s.dictation.mode = mode;
            let d = Dictation {
                phase: Some(phase),
                latched: true,
                ..Dictation::default()
            };
            view(&s, &d).dictation
        };
        use DictationMode::{Hold, Tap};
        let idle = Phase::Idle;
        assert_eq!(line(DictationKey::Fn, Hold, idle), "Hold fn to dictate");
        assert_eq!(
            line(DictationKey::LeftOption, Tap, idle),
            "Tap left ⌥ to dictate"
        );
        assert_eq!(
            line(DictationKey::RightCommand, Hold, Phase::Listening),
            "Listening… tap the key again to stop",
            "what ends this recording, not the setting changed meanwhile"
        );
    }

    #[test]
    fn each_settings_submenu_ticks_the_value_in_use_and_writes_valid_settings() {
        let mut s = ready();
        s.dictation.key = DictationKey::LeftOption;
        s.dictation.mode = DictationMode::Tap;
        s.dictation.live = DictationLive::Preview;
        s.idle_unload_minutes = 7;
        let menus = setting_menus(&s);
        let ticked: Vec<_> = menus
            .iter()
            .map(|m| {
                let on: Vec<_> = m.choices.iter().filter(|c| c.checked).collect();
                assert_eq!(on.len(), 1, "{}", m.title);
                (m.key, on[0].value.as_str(), on[0].enabled)
            })
            .collect();
        assert_eq!(
            ticked,
            [
                ("dictation_key", "\"left_option\"", true),
                ("dictation_mode", "\"tap\"", true),
                ("dictation_live", "\"preview\"", true),
                ("idle_unload_minutes", "7", false),
            ]
        );
        for m in &menus {
            for c in &m.choices {
                let text = format!("{} = {}\n", m.key, c.value);
                assert!(utter_core::config::parse_config(&text).is_ok(), "{text}");
            }
        }
        assert_eq!(menus[0].choices.len(), DictationKey::ALL.len());
    }

    #[test]
    fn one_ticked_line_hides_the_capsule_in_screen_sharing() {
        let line = |capturable| {
            let mut s = ready();
            s.dictation.capturable = capturable;
            hide_line(&s)
        };
        assert_eq!(line(false).label, "Hide capsule in screen sharing");
        assert!(line(false).checked, "hidden is the default");
        assert!(!line(true).checked);
        assert_eq!(HideLine::value(true), "false", "ticked: not captured");
        assert_eq!(HideLine::value(false), "true");
        for on in [true, false] {
            let text = format!("{} = {}\n", HideLine::KEY, HideLine::value(on));
            assert!(utter_core::config::parse_config(&text).is_ok(), "{text}");
        }
    }

    #[test]
    fn an_app_that_is_not_chosen_yet_gets_a_line_with_its_name() {
        let other = |name: &str| Dictation {
            chosen_apps: true,
            other_app: Some(name.to_owned()),
            ..Dictation::default()
        };
        let line = |d: &Dictation| view(&ready(), d).fix;
        assert_eq!(
            line(&other("Notes")),
            Some(("Let utter paste in Notes…".to_owned(), Pane::Accessibility))
        );
        assert_eq!(
            line(&other("R&D")).map(|f| f.0).as_deref(),
            Some("Let utter paste in R&&D…"),
            "the menu would drop a lone &"
        );
        let mut d = other("Notes");
        d.post = false;
        assert_eq!(
            line(&d).map(|f| f.0).as_deref(),
            Some("Let utter paste for you…"),
            "no app is chosen yet"
        );
        let mut copies = ready();
        copies.dictation.output = Output::Clipboard;
        assert_eq!(view(&copies, &other("Notes")).fix, None);
    }

    #[test]
    fn the_menu_has_five_parts_and_open_and_about_are_just_above_quit() {
        let parts: Vec<&[Row]> = ROWS.split(|r| *r == Row::Line).collect();
        assert_eq!(
            parts,
            [
                &[Row::Status, Row::Dictation][..],
                &[Row::Copy],
                &[Row::Settings],
                &[Row::Open, Row::About],
                &[Row::Quit],
            ]
        );
        // The permission line goes right after these two.
        assert_eq!(ROWS[..FIX_POSITION], [Row::Status, Row::Dictation]);
        assert_eq!(ROWS[undo_position(false) - 1], Row::Copy);
        assert_eq!(undo_position(true), undo_position(false) + 1);
    }

    #[test]
    fn the_dictation_line_follows_the_hold() {
        let rows = [
            (Phase::Idle, "Hold right ⌥ to dictate", Icon::Idle),
            (Phase::Off, "Dictation: off", Icon::Idle),
            (Phase::Loading, "Loading the model…", Icon::Listening),
            (Phase::Listening, "Listening…", Icon::Listening),
            (Phase::Transcribing, "Transcribing…", Icon::Transcribing),
        ];
        for (phase, text, icon) in rows {
            let v = dictating(phase);
            assert_eq!((v.dictation.as_str(), v.icon), (text, icon), "{phase:?}");
            assert_eq!(v.status, "utter: ready");
        }
    }

    #[test]
    fn a_mic_problem_names_the_mic_in_the_menu() {
        let line = |e, mic: Option<&str>| {
            view(
                &ready(),
                &Dictation {
                    phase: Some(Phase::Failed(Failure::Mic(e))),
                    mic: mic.map(str::to_owned),
                    ..Dictation::default()
                },
            )
            .dictation
        };
        assert_eq!(
            line(MicError::NoSound, Some("AirPods Pro")),
            "No sound came from the mic (AirPods Pro)"
        );
        assert_eq!(
            line(MicError::Muted, Some("USB Mic")),
            "The mic is silent: muted? (USB Mic)"
        );
        assert_eq!(line(MicError::NoSound, None), "No sound came from the mic");
        assert_eq!(line(MicError::Denied, Some("USB Mic")), "Mic access is off");
        assert_eq!(line(MicError::NoDevice, Some("USB Mic")), "No mic found");
        assert_eq!(
            line(MicError::NoSound, Some("AT&T\nMic")),
            "No sound came from the mic (AT&&T Mic)",
            "the menu would drop a lone & and break the line"
        );
        let long = "x".repeat(80);
        assert!(
            line(MicError::Busy, Some(&long)).chars().count() <= 70,
            "a long name is shortened"
        );
    }

    #[test]
    fn a_failed_dictation_says_why_with_a_short_attention_icon() {
        let rows = [
            (Failure::Mic(MicError::Denied), "Mic access is off"),
            (Failure::Mic(MicError::NoDevice), "No mic found"),
            (Failure::Mic(MicError::Busy), "Another app is using the mic"),
            (
                Failure::Mic(MicError::SlowStart),
                "The mic took too long to start",
            ),
            (
                Failure::Mic(MicError::NoSound),
                "No sound came from the mic",
            ),
            (
                Failure::Mic(MicError::Disconnected),
                "The mic was disconnected",
            ),
            (
                Failure::Mic(MicError::Changed),
                "The mic changed while recording",
            ),
            (Failure::Mic(MicError::Muted), "The mic is silent: muted?"),
            (Failure::Mic(MicError::Failed), "The mic stopped working"),
            (Failure::SecureInput, "Not dictating into a password field"),
            (
                Failure::Checking,
                "Still checking the model: try again soon",
            ),
            (
                Failure::Daemon(DictationError::Empty),
                "Heard but no speech detected",
            ),
            (
                Failure::Daemon(DictationError::Busy),
                "Dictation failed: utter was busy",
            ),
            (
                Failure::Daemon(DictationError::TooLong),
                "Dictation failed: over 5 minutes",
            ),
            (
                Failure::Daemon(DictationError::NoModel),
                "Dictation failed: no model chosen",
            ),
            (
                Failure::Daemon(DictationError::Timeout),
                "Dictation failed: it took too long",
            ),
            (
                Failure::Daemon(DictationError::ShuttingDown),
                "Dictation dropped: utter is stopping",
            ),
            (
                Failure::Daemon(DictationError::BadAudio),
                "Dictation failed: see utter status",
            ),
            (
                Failure::NotDelivered(Reason::ClipboardChanged),
                "Not pasted: use Copy last transcript",
            ),
            (Failure::Interrupted, "Dictation discarded (screen locked)"),
            (Failure::Copied, "Copied: press ⌘V to paste"),
            (
                Failure::ClipboardNotRestored,
                "Typed; your clipboard was too large to put back",
            ),
            (
                Failure::NotUndone(NotUndone::Moved(Moved::App)),
                "Not undone: you changed apps",
            ),
            (
                Failure::NotUndone(NotUndone::NotHere),
                "Undo does not work in this app",
            ),
        ];
        for (failure, text) in rows {
            let fresh = view(
                &ready(),
                &Dictation {
                    phase: Some(Phase::Failed(failure)),
                    recent_failure: true,
                    ..Dictation::default()
                },
            );
            assert_eq!(fresh.dictation, text, "{failure:?}");
            assert_eq!(fresh.icon, Icon::Attention, "seen with sounds off");
            let old = view(
                &ready(),
                &Dictation {
                    phase: Some(Phase::Failed(failure)),
                    recent_failure: false,
                    ..Dictation::default()
                },
            );
            assert_eq!(old.dictation, text, "the reason stays until the next hold");
            assert_eq!(old.icon, Icon::Idle, "the icon calms down");
        }
    }

    #[test]
    fn what_the_user_threw_away_needs_no_attention() {
        for (failure, text) in [
            (Failure::Thrown, "Thrown away"),
            (Failure::Undone, "Undone"),
        ] {
            let shown = view(
                &ready(),
                &Dictation {
                    phase: Some(Phase::Failed(failure)),
                    recent_failure: true,
                    ..Dictation::default()
                },
            );
            assert_eq!((shown.dictation.as_str(), shown.icon), (text, Icon::Idle));
        }
    }

    #[test]
    fn someone_who_only_wants_copies_is_not_asked_to_allow_pasting() {
        let mut status = ready();
        let no_paste = Dictation {
            post: false,
            ..Dictation::default()
        };
        assert!(view(&status, &no_paste).fix.is_some());
        status.dictation.output = Output::Clipboard;
        assert_eq!(view(&status, &no_paste).fix, None);
        let no_mic = Dictation {
            microphone: false,
            ..no_paste
        };
        assert!(view(&status, &no_mic).fix.is_some(), "still needed");
    }

    #[test]
    fn a_missing_permission_offers_its_settings_pane() {
        let with = |d: Dictation| {
            view(&ready(), &d)
                .fix
                .map(|(text, pane)| (&*text.leak(), pane))
        };
        assert_eq!(with(Dictation::default()), None);
        assert_eq!(
            with(Dictation {
                phase: None,
                keys: false,
                ..Dictation::default()
            }),
            Some((
                "Allow Input Monitoring, then restart utter…",
                Pane::InputMonitoring
            ))
        );
        assert_eq!(
            with(Dictation {
                microphone: false,
                ..Dictation::default()
            }),
            Some(("Allow the microphone…", Pane::Microphone))
        );
        assert_eq!(
            with(Dictation {
                post: false,
                ..Dictation::default()
            }),
            Some((
                "Let utter paste for you, then restart utter…",
                Pane::Accessibility
            ))
        );
        assert_eq!(
            with(Dictation {
                post: false,
                chosen_apps: true,
                ..Dictation::default()
            }),
            Some(("Let utter paste for you…", Pane::Accessibility)),
            "macOS 27.3: a running utter sees it"
        );
        assert_eq!(
            with(Dictation {
                phase: None,
                keys: false,
                microphone: false,
                post: false,
                ..Dictation::default()
            }),
            Some((
                "Allow Input Monitoring, then restart utter…",
                Pane::InputMonitoring
            )),
            "the one that stops everything first"
        );
        assert_eq!(
            with(Dictation {
                phase: Some(Phase::Off),
                microphone: false,
                ..Dictation::default()
            }),
            None,
            "no nagging while dictation is off"
        );
    }

    #[test]
    fn dictation_without_its_key_listener_says_so() {
        let v = view(
            &ready(),
            &Dictation {
                phase: None,
                keys: false,
                ..Dictation::default()
            },
        );
        assert_eq!(v.dictation, "Dictation: needs Input Monitoring");
        assert_eq!(v.icon, Icon::Attention, "seen without opening the menu");
        let mut off = ready();
        off.dictation.on = false;
        let v = view(
            &off,
            &Dictation {
                phase: None,
                keys: false,
                ..Dictation::default()
            },
        );
        assert_eq!(v.dictation, "Dictation: off");
        assert_eq!((v.icon, v.fix), (Icon::Idle, None), "no nagging");
    }

    #[test]
    fn a_key_listener_that_hears_nothing_is_not_called_working() {
        // macOS accepts the listener without Input Monitoring and then sends it nothing.
        for phase in [Phase::Idle, Phase::Failed(Failure::SecureInput)] {
            let v = view(
                &ready(),
                &Dictation {
                    phase: Some(phase),
                    keys: false,
                    ..Dictation::default()
                },
            );
            assert_eq!(v.dictation, "Dictation: needs Input Monitoring");
            assert_eq!(v.icon, Icon::Attention);
            assert_eq!(v.fix.map(|f| f.1), Some(Pane::InputMonitoring));
        }
        let v = view(
            &ready(),
            &Dictation {
                phase: Some(Phase::Off),
                keys: false,
                ..Dictation::default()
            },
        );
        assert_eq!((v.icon, v.fix), (Icon::Idle, None));
    }

    #[test]
    fn fn_and_tap_mode_are_not_offered_together() {
        let labels = |key, mode| {
            let mut s = ready();
            s.dictation.key = key;
            s.dictation.mode = mode;
            let [keys, modes, ..] = setting_menus(&s);
            let (f, t) = (keys.choices[2].clone(), modes.choices[1].clone());
            ((f.label, f.enabled), (t.label, t.enabled))
        };
        let tap = "Tap to start, tap to stop";
        assert_eq!(
            labels(DictationKey::RightOption, DictationMode::Hold),
            (("fn (Globe)".into(), true), (tap.into(), true))
        );
        assert_eq!(
            labels(DictationKey::RightOption, DictationMode::Tap),
            (("fn (Globe): hold only".into(), false), (tap.into(), true))
        );
        assert_eq!(
            labels(DictationKey::Fn, DictationMode::Hold),
            (
                ("fn (Globe)".into(), true),
                ("Tap to start, tap to stop: not with fn".into(), false)
            )
        );
    }

    #[test]
    fn the_sandbox_being_off_shows_on_the_status_line() {
        let off = AppStatus {
            sandbox_on: false,
            ..ready()
        };
        assert_eq!(
            view(&off, &Dictation::default()).status,
            "utter: ready — sandbox OFF"
        );
        let busy = AppStatus {
            phase: DaemonPhase::Busy,
            sandbox_on: false,
            ..ready()
        };
        assert_eq!(
            view(&busy, &Dictation::default()).status,
            "utter: busy with another app — sandbox OFF"
        );
    }

    #[test]
    fn text_that_could_not_be_pasted_can_be_copied() {
        let v = view(
            &ready(),
            &Dictation {
                unsent: true,
                ..Dictation::default()
            },
        );
        assert!(v.copy_enabled);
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

    #[test]
    fn live_words_are_not_another_apps_job() {
        for (live, status) in [
            (DictationLive::Off, "utter: busy with another app"),
            (DictationLive::Preview, "utter: ready"),
            (DictationLive::Paste, "utter: ready"),
        ] {
            let mut busy = AppStatus {
                phase: DaemonPhase::Busy,
                ..ready()
            };
            busy.dictation.live = live;
            let listening = Dictation {
                phase: Some(Phase::Listening),
                ..Dictation::default()
            };
            assert_eq!(view(&busy, &listening).status, status, "{live:?}");
            if live == DictationLive::Preview {
                // No capsule, so no preview is made: the job is another app's.
                busy.dictation.indicator = false;
                let status = view(&busy, &listening).status;
                assert_eq!(status, "utter: busy with another app");
            }
            let idle = view(&busy, &Dictation::default());
            assert_eq!(idle.status, "utter: busy with another app");
        }
    }

    #[test]
    fn only_turning_on_paste_live_needs_the_window() {
        use DictationLive::{Off, Paste, Preview};
        for now in [Off, Preview, Paste] {
            let mut s = ready();
            s.dictation.live = now;
            let menus = setting_menus(&s);
            let live = menus
                .iter()
                .find(|m| m.title == "Live words")
                .expect("menu");
            let asks: Vec<_> = live
                .choices
                .iter()
                .map(|c| needs_paste_window(live.key, &c.value, now))
                .collect();
            assert_eq!(asks, [false, false, now != Paste], "{now:?}");
            let on: Vec<_> = live.choices.iter().map(|c| c.checked).collect();
            assert_eq!(on, [now == Off, now == Preview, now == Paste]);
            assert!(utter_core::config::setting(live.key).is_some());
        }
    }

    #[test]
    fn utters_own_dictation_is_not_another_apps_job() {
        let busy = AppStatus {
            phase: DaemonPhase::Busy,
            ..ready()
        };
        let v = view(
            &busy,
            &Dictation {
                phase: Some(Phase::Transcribing),
                ..Dictation::default()
            },
        );
        assert_eq!(v.status, "utter: ready");
        assert_eq!(v.icon, Icon::Transcribing);
    }
}
