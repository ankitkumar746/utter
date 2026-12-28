//! The settings file, `config.toml`. Unknown settings and bad values are reported with
//! their line, so a typo is never silently ignored.

use std::fmt;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use std::collections::BTreeMap;
use std::time::Duration;

use crate::clients::ClientName;
use crate::types::ModelId;

/// The largest settings file utter reads.
pub const MAX_SETTINGS_BYTES: u64 = 65_536;

/// All settings. A missing setting takes its default.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Active model ID; none until one is chosen.
    pub model: Option<ModelId>,
    /// Minutes of idleness before the model is unloaded; 0 = never.
    pub idle_unload_minutes: u32,
    /// While the person is at the Mac, the model stays loaded this much longer, as a
    /// percent of `idle_unload_minutes` (150 = 1.5 times); 100 = no extra time.
    pub idle_unload_active_percent: u32,
    /// How many recent recordings to keep, 0 to 10.
    pub keep_recordings: u8,
    /// Whether silence is trimmed before transcribing.
    pub trim_silence: bool,
    /// Whether vocabulary hints from apps are passed to the model (off until measured).
    pub use_hints: bool,
    /// Lowest level written to the log.
    pub log_level: LogLevel,
    /// Rotated log files kept.
    pub log_max_files: u32,
    /// Size of each log file, in MB.
    pub log_max_size_mb: u32,
    /// Show a macOS notification when utter enters the `error` state.
    pub notifications: bool,
    /// The speech worker's normal memory ceiling, in MB on top of the model's size
    /// (its own memory plus its graphics memory); above it, one log line.
    pub memory_target_mb: u32,
    /// The speech worker's runaway limit, in MB on top of the model's size; the worker
    /// is ended above it.
    pub memory_limit_mb: u32,
    /// Connections that may wait to send their request at once (2 to 64).
    pub max_connections: u32,
    /// Run the speech worker inside its sandbox (no network, no files but the model).
    /// Off only to get going again when a macOS update breaks the sandbox.
    pub worker_sandbox: bool,
    /// Dictation with the trigger key (needs the menu bar app).
    pub dictation: bool,
    /// The key that starts a dictation.
    pub dictation_key: DictationKey,
    /// Hold the key while speaking, or tap it to start and stop.
    pub dictation_mode: DictationMode,
    /// Whether words show while the user speaks.
    pub dictation_live: DictationLive,
    /// Shift when a dictation ends: press Return after the words.
    pub dictation_shift_sends: bool,
    /// Control when a dictation ends: throw it away; with a short tap: take back the last.
    pub dictation_control_undoes: bool,
    /// Start, stop and failure sounds for dictation.
    pub sounds: bool,
    /// Where a dictation goes: typed into the focused app, or only the clipboard.
    pub dictation_output: Output,
    /// The floating capsule that shows dictation's state.
    pub dictation_indicator: bool,
    /// Screenshots, recordings and screen sharing may show the capsule.
    pub indicator_in_screen_capture: bool,
    /// How long the capsule shows a problem, in seconds (1 to 30).
    pub indicator_message_seconds: u32,
    /// App requests that may wait for their turn at once (1 to 10).
    pub max_queued: u32,
    /// What happens with a recording's text when it is done (the window's Recordings page).
    pub recordings_save: RecordingsSave,
    /// The folder those texts are saved in: a full path, or one that starts with `~/`.
    pub recordings_folder: String,
    /// Per-app settings, by app name (`clients.NAME.wait_seconds = N`).
    pub clients: BTreeMap<String, ClientSettings>,
}

/// One app's settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientSettings {
    /// The longest an app's request waits for its turn, in seconds (0 to 120).
    pub wait_seconds: u32,
}

/// How long an app's request waits for its turn unless the user sets otherwise.
pub const DEFAULT_WAIT_SECONDS: u32 = 10;
/// The longest wait the user may set for an app.
pub const MAX_WAIT_SECONDS: u32 = 120;

impl Default for ClientSettings {
    fn default() -> Self {
        ClientSettings {
            wait_seconds: DEFAULT_WAIT_SECONDS,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            model: None,
            idle_unload_minutes: 5,
            idle_unload_active_percent: 150,
            keep_recordings: 3,
            trim_silence: true,
            use_hints: false,
            log_level: LogLevel::Info,
            log_max_files: 5,
            log_max_size_mb: 5,
            notifications: true,
            memory_target_mb: 600,
            memory_limit_mb: 1300,
            max_connections: 3,
            worker_sandbox: true,
            dictation: true,
            dictation_key: DictationKey::RightOption,
            dictation_mode: DictationMode::Hold,
            dictation_live: DictationLive::Off,
            dictation_shift_sends: false,
            dictation_control_undoes: false,
            sounds: true,
            dictation_output: Output::Type,
            dictation_indicator: true,
            indicator_in_screen_capture: false,
            indicator_message_seconds: 2,
            max_queued: 10,
            recordings_save: RecordingsSave::File,
            recordings_folder: "~/Documents/utter".to_owned(),
            clients: BTreeMap::new(),
        }
    }
}

/// Log levels, lowest volume first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Failures only.
    Error,
    /// Failures and warnings.
    Warn,
    /// Normal operation.
    Info,
    /// Everything.
    Debug,
}

impl LogLevel {
    /// The level's name as written in settings and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
        }
    }
}

/// The key that starts a dictation. Only these (user, 2026-12-19): the other modifiers are
/// used too much in shortcuts and typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationKey {
    /// Right Option (the default).
    RightOption,
    /// Right Command.
    RightCommand,
    /// Fn (the Globe key).
    Fn,
    /// Left Option.
    LeftOption,
}

impl DictationKey {
    /// Every key, in the order menus show them.
    pub const ALL: [DictationKey; 4] = [
        DictationKey::RightOption,
        DictationKey::RightCommand,
        DictationKey::Fn,
        DictationKey::LeftOption,
    ];

    /// The value as written in settings.
    pub fn as_str(self) -> &'static str {
        match self {
            DictationKey::RightOption => "right_option",
            DictationKey::RightCommand => "right_command",
            DictationKey::Fn => "fn",
            DictationKey::LeftOption => "left_option",
        }
    }

    /// The key's name for people.
    pub fn name(self) -> &'static str {
        match self {
            DictationKey::RightOption => "Right Option",
            DictationKey::RightCommand => "Right Command",
            DictationKey::Fn => "Fn",
            DictationKey::LeftOption => "Left Option",
        }
    }
}

/// How the trigger key works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationMode {
    /// Hold while speaking (the default).
    Hold,
    /// Tap to start, tap again to stop.
    Tap,
}

impl DictationMode {
    /// The value as written in settings.
    pub fn as_str(self) -> &'static str {
        match self {
            DictationMode::Hold => "hold",
            DictationMode::Tap => "tap",
        }
    }
}

/// Whether words show while the user speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationLive {
    /// No live words (the default).
    Off,
    /// Live words in the capsule; the text typed comes from a full pass at the end.
    Preview,
    /// Live words in the capsule, and they are what is typed (less accurate).
    Paste,
}

impl DictationLive {
    /// What to know before turning on `Paste` (measured on 1148 words of public
    /// recordings, 2026-12-19: 21 wrong live, 13 with the full pass).
    pub const PASTE_WARNING: &'static str = "Text appears almost at once, but with more \
        mistakes. In utter's own test, 1.8% of words came out wrong, against 1.1% normally: \
        about 60% more mistakes. Your own speech may do better or worse.";

    /// The value as written in settings.
    pub fn as_str(self) -> &'static str {
        match self {
            DictationLive::Off => "off",
            DictationLive::Preview => "preview",
            DictationLive::Paste => "paste",
        }
    }
}

/// Where a dictation's text goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Output {
    /// Typed into the focused app (clipboard + ⌘V, the clipboard restored).
    Type,
    /// Only put on the clipboard.
    Clipboard,
    /// Typed, then left on the clipboard (the old clipboard is replaced).
    TypeAndCopy,
}

impl Output {
    /// The value as written in settings.
    pub fn as_str(self) -> &'static str {
        match self {
            Output::Type => "type",
            Output::Clipboard => "clipboard",
            Output::TypeAndCopy => "type_and_copy",
        }
    }
}

/// What happens with a recording's text when it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingsSave {
    /// Saved as a file (the default).
    File,
    /// Only copied.
    Clipboard,
    /// Saved as a file, and copied.
    Both,
}

impl RecordingsSave {
    /// The value as written in settings.
    pub fn as_str(self) -> &'static str {
        match self {
            RecordingsSave::File => "file",
            RecordingsSave::Clipboard => "clipboard",
            RecordingsSave::Both => "both",
        }
    }

    /// Whether it makes a file.
    pub fn saves(self) -> bool {
        self != RecordingsSave::Clipboard
    }

    /// Whether it copies the text.
    pub fn copies(self) -> bool {
        self != RecordingsSave::File
    }
}

/// Whether a setting may name this folder: a full path, or one in the user's own folder,
/// without line breaks or the like.
fn is_folder(path: &str) -> bool {
    (path.starts_with('/') || path.starts_with("~/")) && !path.chars().any(char::is_control)
}

/// A problem in the settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// The line it is on, counting from 1, when known.
    pub line: Option<usize>,
    /// The setting it concerns, when known.
    pub key: Option<String>,
    /// What is wrong.
    pub message: String,
    /// The kind of problem, for the fixed text shown in health.
    pub kind: ConfigProblem,
}

/// The kinds of settings problem. Health shows a fixed text for each, never the file's
/// content or the parser's own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigProblem {
    /// Not valid TOML.
    Syntax,
    /// A setting utter does not know.
    UnknownSetting,
    /// A known setting with a value of the wrong type.
    WrongType,
    /// A known setting with a value outside what it allows.
    BadValue,
    /// The file exists but cannot be read.
    Unreadable,
    /// The file was emptied or removed while utter was running.
    Emptied,
}

impl ConfigError {
    /// The fixed text for health's `detail`.
    pub fn detail(&self) -> String {
        let place = match self.line {
            Some(line) => format!("config.toml line {line}: "),
            None => "config.toml: ".to_owned(),
        };
        let known = self.key.as_deref().and_then(rule_of);
        let what = match (self.kind, known) {
            (ConfigProblem::Unreadable, _) => return "config.toml cannot be read".to_owned(),
            (ConfigProblem::Emptied, _) => {
                return "config.toml was emptied or removed; restore it, or restart utter to use the defaults"
                    .to_owned();
            }
            (ConfigProblem::Syntax, _) => "not valid TOML".to_owned(),
            (ConfigProblem::UnknownSetting, _) => "unknown setting".to_owned(),
            (ConfigProblem::WrongType, Some((key, _))) => format!("{key} has the wrong type"),
            (ConfigProblem::WrongType, None) => "a setting has the wrong type".to_owned(),
            (ConfigProblem::BadValue, Some((key, rule))) => format!("{key} {rule}"),
            (ConfigProblem::BadValue, None) => {
                "a setting has a value that is not allowed".to_owned()
            }
        };
        format!("{place}{what}")
    }
}

/// Every known setting with the fixed text of what it allows.
const RULES: &[(&str, &str)] = &[
    (
        "model",
        "must be a model ID (letters, digits, '.', '_', '-')",
    ),
    ("idle_unload_minutes", "must be 0 to 1440"),
    ("idle_unload_active_percent", "must be 100 to 400"),
    ("keep_recordings", "must be 0 to 10"),
    ("trim_silence", "must be true or false"),
    ("use_hints", "must be true or false"),
    ("log_level", "must be error, warn, info or debug"),
    ("log_max_files", "must be 1 to 50"),
    ("log_max_size_mb", "must be 1 to 100"),
    ("notifications", "must be true or false"),
    ("memory_target_mb", "must be a whole number of MB"),
    ("memory_limit_mb", "must be greater than memory_target_mb"),
    ("max_connections", "must be 2 to 64"),
    ("worker_sandbox", "must be true or false"),
    ("dictation", "must be true or false"),
    (
        "dictation_key",
        "must be right_option, right_command, fn or left_option",
    ),
    ("dictation_mode", "must be hold or tap"),
    ("dictation_live", "must be off, preview or paste"),
    ("dictation_shift_sends", "must be true or false"),
    ("dictation_control_undoes", "must be true or false"),
    ("sounds", "must be true or false"),
    (
        "dictation_output",
        "must be type, clipboard or type_and_copy",
    ),
    ("dictation_indicator", "must be true or false"),
    ("indicator_in_screen_capture", "must be true or false"),
    ("indicator_message_seconds", "must be 1 to 30"),
    ("max_queued", "must be 1 to 10"),
    ("recordings_save", "must be file, clipboard or both"),
    ("recordings_folder", FOLDER_RULE),
];

/// What `recordings_folder` allows.
const FOLDER_RULE: &str = "must be a folder's full path, or start with ~/";

fn rule_of(key: &str) -> Option<(&'static str, &'static str)> {
    RULES.iter().copied().find(|(k, _)| *k == key)
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "config.toml line {line}: {}", self.message),
            None => write!(f, "config.toml: {}", self.message),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Reads and checks the settings file. A missing file means all defaults.
pub fn load_config(path: &Path) -> Result<Config, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_config(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(ConfigError {
            line: None,
            key: None,
            message: format!("cannot read the file: {e}"),
            kind: ConfigProblem::Unreadable,
        }),
    }
}

/// What kind of value a setting takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `true` or `false`.
    Bool,
    /// A whole number (its range is checked with the rest of the file).
    Number,
    /// `error`, `warn`, `info` or `debug`.
    Level,
    /// A model ID (set with `utter models use`).
    Model,
    /// `type` or `clipboard`.
    Output,
    /// A folder's path.
    Folder,
    /// One of these words.
    Choice(&'static [&'static str]),
}

/// One setting: its key, kind and a line for people.
#[derive(Debug)]
pub struct Setting {
    /// The key in `config.toml`.
    pub key: &'static str,
    /// What it takes.
    pub kind: Kind,
    /// What it does.
    pub about: &'static str,
}

/// Every setting, in the order `utter config list` shows them.
pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "model",
        kind: Kind::Model,
        about: "the active model (set with `utter models use`)",
    },
    Setting {
        key: "idle_unload_minutes",
        kind: Kind::Number,
        about: "minutes idle before the model is unloaded, 0 to 1440; 0 = never",
    },
    Setting {
        key: "idle_unload_active_percent",
        kind: Kind::Number,
        about: "how much longer the model stays loaded while you are at the Mac, as a percent of idle_unload_minutes, 100 to 400; 100 = no extra time",
    },
    Setting {
        key: "keep_recordings",
        kind: Kind::Number,
        about: "recent recordings kept, 0 to 10",
    },
    Setting {
        key: "trim_silence",
        kind: Kind::Bool,
        about: "trim silence before transcribing",
    },
    Setting {
        key: "use_hints",
        kind: Kind::Bool,
        about: "pass apps' vocabulary hints to the model",
    },
    Setting {
        key: "notifications",
        kind: Kind::Bool,
        about: "show a notification when utter has a problem",
    },
    Setting {
        key: "dictation",
        kind: Kind::Bool,
        about: "dictate with the trigger key (with the menu bar icon)",
    },
    Setting {
        key: "dictation_key",
        kind: Kind::Choice(&["right_option", "right_command", "fn", "left_option"]),
        about: "the trigger key: right_option, right_command, fn or left_option",
    },
    Setting {
        key: "dictation_mode",
        kind: Kind::Choice(&["hold", "tap"]),
        about: "hold: hold the key while speaking; tap: tap to start, tap again to stop",
    },
    Setting {
        key: "dictation_live",
        kind: Kind::Choice(&["off", "preview", "paste"]),
        about: "words while you speak: off, preview (shown only), paste (typed, less accurate)",
    },
    Setting {
        key: "dictation_shift_sends",
        kind: Kind::Bool,
        about: "Shift when you let go: press Return after the words",
    },
    Setting {
        key: "dictation_control_undoes",
        kind: Kind::Bool,
        about: "Control when you let go: throw it away; Control + a short tap: undo the last",
    },
    Setting {
        key: "dictation_output",
        kind: Kind::Output,
        about: "type: typed where you are; clipboard: only copied",
    },
    Setting {
        key: "dictation_indicator",
        kind: Kind::Bool,
        about: "a small capsule shows when utter listens and transcribes",
    },
    Setting {
        key: "indicator_in_screen_capture",
        kind: Kind::Bool,
        about: "let recordings and screen sharing show the capsule",
    },
    Setting {
        key: "indicator_message_seconds",
        kind: Kind::Number,
        about: "seconds the capsule shows a problem, 1 to 30",
    },
    Setting {
        key: "sounds",
        kind: Kind::Bool,
        about: "sounds when dictation starts, stops or fails",
    },
    Setting {
        key: "worker_sandbox",
        kind: Kind::Bool,
        about: "run the speech worker in its sandbox; keep this on",
    },
    Setting {
        key: "log_level",
        kind: Kind::Level,
        about: "error, warn, info or debug",
    },
    Setting {
        key: "log_max_files",
        kind: Kind::Number,
        about: "rotated log files kept, 1 to 50",
    },
    Setting {
        key: "log_max_size_mb",
        kind: Kind::Number,
        about: "size of each log file in MB, 1 to 100",
    },
    Setting {
        key: "memory_target_mb",
        kind: Kind::Number,
        about: "the speech worker's normal memory ceiling, in MB on top of the model",
    },
    Setting {
        key: "memory_limit_mb",
        kind: Kind::Number,
        about: "the speech worker is ended above this, in MB on top of the model; above memory_target_mb",
    },
    Setting {
        key: "max_connections",
        kind: Kind::Number,
        about: "connections that may wait at once, 2 to 64",
    },
    Setting {
        key: "max_queued",
        kind: Kind::Number,
        about: "app requests that may wait for their turn at once, 1 to 10",
    },
    Setting {
        key: "recordings_save",
        kind: Kind::Choice(&["file", "clipboard", "both"]),
        about: "a recording's text, when the window's Recordings page is done: file, clipboard or both",
    },
    Setting {
        key: "recordings_folder",
        kind: Kind::Folder,
        about: "the folder the Recordings page saves texts in",
    },
];

/// The setting called `key`.
pub fn setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// A value typed by a person, as TOML value text for `setting`; or what is wrong.
pub fn value_text(setting: &Setting, input: &str) -> Result<String, String> {
    let input = input.trim();
    match setting.kind {
        Kind::Bool => match input {
            "true" | "false" => Ok(input.to_owned()),
            _ => Err(format!(
                "'{}' takes true or false, not '{input}'",
                setting.key
            )),
        },
        Kind::Number => input
            .parse::<u32>()
            .map(|n| n.to_string())
            .map_err(|_| format!("'{}' takes a whole number, not '{input}'", setting.key)),
        Kind::Level => match input {
            "error" | "warn" | "info" | "debug" => Ok(format!("\"{input}\"")),
            _ => Err(format!(
                "'{}' takes error, warn, info or debug, not '{input}'",
                setting.key
            )),
        },
        Kind::Output => match input {
            "type" | "clipboard" | "type_and_copy" => Ok(format!("\"{input}\"")),
            _ => Err(format!(
                "'{}' takes type, clipboard or type_and_copy, not '{input}'",
                setting.key
            )),
        },
        // Quoted by the TOML library: a path may have quotes in it.
        Kind::Folder if is_folder(input) => Ok(toml::Value::String(input.to_owned()).to_string()),
        Kind::Folder => Err(format!("'{}' {FOLDER_RULE}", setting.key)),
        Kind::Choice(words) if words.contains(&input) => Ok(format!("\"{input}\"")),
        Kind::Choice(words) => Err(format!(
            "'{}' takes {}, not '{input}'",
            setting.key,
            either(words)
        )),
        Kind::Model => input
            .parse::<ModelId>()
            .map(|id| format!("\"{id}\""))
            .map_err(|_| format!("'{input}' is not a model ID")),
    }
}

/// "a, b or c".
fn either(words: &[&str]) -> String {
    match words {
        [rest @ .., last] if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => words.concat(),
    }
}

impl Config {
    /// A setting's value as people write it; `None` for an unknown key or no model.
    pub fn value_of(&self, key: &str) -> Option<String> {
        Some(match key {
            "model" => return self.model.as_ref().map(ToString::to_string),
            "idle_unload_minutes" => self.idle_unload_minutes.to_string(),
            "idle_unload_active_percent" => self.idle_unload_active_percent.to_string(),
            "keep_recordings" => self.keep_recordings.to_string(),
            "trim_silence" => self.trim_silence.to_string(),
            "use_hints" => self.use_hints.to_string(),
            "notifications" => self.notifications.to_string(),
            "log_level" => self.log_level.as_str().to_owned(),
            "log_max_files" => self.log_max_files.to_string(),
            "log_max_size_mb" => self.log_max_size_mb.to_string(),
            "memory_target_mb" => self.memory_target_mb.to_string(),
            "memory_limit_mb" => self.memory_limit_mb.to_string(),
            "max_connections" => self.max_connections.to_string(),
            "worker_sandbox" => self.worker_sandbox.to_string(),
            "dictation" => self.dictation.to_string(),
            "dictation_key" => self.dictation_key.as_str().to_owned(),
            "dictation_mode" => self.dictation_mode.as_str().to_owned(),
            "dictation_live" => self.dictation_live.as_str().to_owned(),
            "dictation_shift_sends" => self.dictation_shift_sends.to_string(),
            "dictation_control_undoes" => self.dictation_control_undoes.to_string(),
            "sounds" => self.sounds.to_string(),
            "dictation_output" => self.dictation_output.as_str().to_owned(),
            "dictation_indicator" => self.dictation_indicator.to_string(),
            "indicator_in_screen_capture" => self.indicator_in_screen_capture.to_string(),
            "indicator_message_seconds" => self.indicator_message_seconds.to_string(),
            "max_queued" => self.max_queued.to_string(),
            "recordings_save" => self.recordings_save.as_str().to_owned(),
            "recordings_folder" => self.recordings_folder.clone(),
            _ => return None,
        })
    }

    /// The folder recordings' texts are saved in; `user_home` stands for `~`.
    pub fn recordings_folder_in(&self, user_home: &Path) -> PathBuf {
        match self.recordings_folder.strip_prefix("~/") {
            Some(rest) => user_home.join(rest),
            None => PathBuf::from(&self.recordings_folder),
        }
    }

    /// The longest `client`'s requests wait for their turn.
    pub fn wait_of(&self, client: &ClientName) -> Duration {
        let secs = self
            .clients
            .get(client.as_str())
            .map_or(DEFAULT_WAIT_SECONDS, |c| c.wait_seconds);
        Duration::from_secs(u64::from(secs))
    }
}

/// The settings key for `client`'s wait.
pub fn wait_key(client: &ClientName) -> String {
    format!("clients.{client}.wait_seconds")
}

/// `text` with `key` set to `value` (TOML value text, from [`value_text`]): an existing
/// `key = ...` line is replaced (a comment after it kept), otherwise the setting is
/// added at the top. Comments, line endings and every other line are kept. Refused when
/// the file is not valid settings now, when the result would not be, or when anything
/// but `key` would change.
pub fn with_setting(text: &str, key: &str, value: &str) -> Result<String, SetError> {
    parse_config(text)?;
    // A byte order mark stays in front; the lines are edited without it.
    let (bom, text) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let setting = format!("{key} = {value}");
    let quoted = [key.to_owned(), format!("\"{key}\""), format!("'{key}'")];
    let is_key = |line: &str| {
        let line = line.trim_start();
        quoted.iter().any(|k| {
            line.strip_prefix(k.as_str())
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        })
    };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    match lines.iter().position(|l| is_key(l)) {
        Some(at) => {
            // The check below catches what this gets wrong.
            let old = &lines[at];
            let comment = old
                .find('=')
                .and_then(|eq| comment_start(&old[eq..]).map(|h| old[eq + h..].to_owned()));
            lines[at] = match comment {
                Some(c) => format!("{setting} {c}"),
                None => setting.clone(),
            };
        }
        None => lines.insert(0, setting.clone()),
    }
    // Keep the file's line endings (`str::lines` drops a `\r` before each `\n`).
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = bom.to_owned();
    out.push_str(&lines.join(eol));
    out.push_str(eol);
    parse_config(&out).map_err(SetError::WouldBreak)?;
    let not_only = || SetError::NotOnlyThis(key.to_owned());
    let table = |t: &str| t.parse::<toml::Table>().map_err(|_| not_only());
    // The expected result: the old file with only `key` (possibly dotted) set.
    let mut expected = table(text)?;
    let mut new = table(&setting)?;
    let parts: Vec<&str> = key.split('.').collect();
    let (last, path) = parts.split_last().ok_or_else(not_only)?;
    let mut from = &mut new;
    let mut into = &mut expected;
    for part in path {
        from = from
            .get_mut(*part)
            .and_then(toml::Value::as_table_mut)
            .ok_or_else(not_only)?;
        into = into
            .entry((*part).to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(not_only)?;
    }
    into.insert((*last).to_owned(), from.remove(*last).ok_or_else(not_only)?);
    if table(out.trim_start_matches('\u{feff}'))? != expected {
        return Err(not_only());
    }
    Ok(out)
}

/// Where the comment after a value starts: at the first `#` that is not in quotes.
fn comment_start(value: &str) -> Option<usize> {
    let (mut quote, mut escaped) = (None, false);
    for (at, c) in value.char_indices() {
        match (quote, c) {
            (None, '#') => return Some(at),
            (None, '"' | '\'') => quote = Some(c),
            (Some('"'), '\\') if !escaped => {
                escaped = true;
                continue;
            }
            (Some(q), _) if q == c && !escaped => quote = None,
            _ => {}
        }
        escaped = false;
    }
    None
}

/// `text` with `client`'s wait set to `seconds` (see [`with_setting`]).
pub fn with_client_wait(text: &str, client: &ClientName, seconds: u32) -> Result<String, SetError> {
    with_setting(text, &wait_key(client), &seconds.to_string())
}

/// `text` with the `model` setting set to `id` (see [`with_setting`]).
pub fn with_model(text: &str, id: &ModelId) -> Result<String, SetError> {
    with_setting(text, "model", &format!("\"{id}\""))
}

/// Sets `key` to `value` in the settings file at `path` (created if missing), one
/// writer at a time (a lock file beside it), through a temporary file and a rename (mode
/// 0600). The daemon picks the change up by itself.
pub fn set_setting(path: &Path, key: &str, value: &str) -> Result<(), SetError> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(SetError::Io(io::ErrorKind::InvalidInput.into()))?;
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path.with_file_name(format!(".{name}.lock")))?;
    lock.lock()?;
    let text = read_settings_text(path)?;
    let out = with_setting(&text, key, value)?;
    crate::statefile::write_atomic(path, out.as_bytes())?;
    Ok(())
}

/// Sets `model` (see [`set_setting`]).
pub fn set_model(path: &Path, id: &ModelId) -> Result<(), SetError> {
    set_setting(path, "model", &format!("\"{id}\""))
}

/// The settings file's text as the daemon reads it: not following a link, not waiting
/// on a FIFO, size-capped. Missing = empty.
pub fn read_settings_text(path: &Path) -> io::Result<String> {
    match crate::statefile::read_capped(path, MAX_SETTINGS_BYTES) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Why the settings file could not be changed.
#[derive(Debug, thiserror::Error)]
pub enum SetError {
    /// The file as it is now is not valid settings.
    #[error("{}", .0.detail())]
    Invalid(#[from] ConfigError),
    /// The file is fine, but the new value would break a rule (the problem names it).
    #[error("{}", .0.detail())]
    WouldBreak(ConfigError),
    /// Reading or writing failed.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The edit would have changed more than this setting; the file is left alone.
    #[error("config.toml is laid out in a way utter cannot edit safely; set `{0}` by hand")]
    NotOnlyThis(String),
}

/// Parses and checks settings text.
pub fn parse_config(text: &str) -> Result<Config, ConfigError> {
    let config: Config = toml::from_str(text).map_err(|e| from_toml_error(text, &e))?;
    validate(text, &config)?;
    Ok(config)
}

fn from_toml_error(text: &str, e: &toml::de::Error) -> ConfigError {
    let raw = e.message().trim();
    let line = e.span().map(|span| line_of_offset(text, span.start));
    if let Some(key) = raw
        .strip_prefix("unknown field `")
        .and_then(|rest| rest.split('`').next())
    {
        return ConfigError {
            line: line_of_key(text, key).or(line),
            key: Some(key.to_owned()),
            message: format!("unknown setting '{key}'"),
            kind: ConfigProblem::UnknownSetting,
        };
    }
    let key = line.and_then(|l| key_on_line(text, l));
    let kind = if text.parse::<toml::Table>().is_err() {
        ConfigProblem::Syntax
    } else if raw.starts_with("invalid type") {
        ConfigProblem::WrongType
    } else {
        ConfigProblem::BadValue
    };
    let first = raw.lines().next().unwrap_or("invalid settings");
    let message = match &key {
        Some(k) => format!("'{k}': {first}"),
        None => first.to_owned(),
    };
    ConfigError {
        line,
        key,
        message,
        kind,
    }
}

fn validate(text: &str, c: &Config) -> Result<(), ConfigError> {
    let err = |key: &str, message: String| ConfigError {
        line: line_of_key(text, key),
        key: Some(key.to_owned()),
        message: format!("'{key}' {message}"),
        kind: ConfigProblem::BadValue,
    };
    if c.keep_recordings > 10 {
        return Err(err(
            "keep_recordings",
            format!("must be 0 to 10, got {}", c.keep_recordings),
        ));
    }
    if c.idle_unload_minutes > 1440 {
        return Err(err(
            "idle_unload_minutes",
            format!("must be 0 to 1440, got {}", c.idle_unload_minutes),
        ));
    }
    if !(100..=400).contains(&c.idle_unload_active_percent) {
        return Err(err(
            "idle_unload_active_percent",
            format!("must be 100 to 400, got {}", c.idle_unload_active_percent),
        ));
    }
    if !(1..=30).contains(&c.indicator_message_seconds) {
        return Err(err(
            "indicator_message_seconds",
            format!("must be 1 to 30, got {}", c.indicator_message_seconds),
        ));
    }
    if !(1..=50).contains(&c.log_max_files) {
        return Err(err(
            "log_max_files",
            format!("must be 1 to 50, got {}", c.log_max_files),
        ));
    }
    if !(1..=100).contains(&c.log_max_size_mb) {
        return Err(err(
            "log_max_size_mb",
            format!("must be 1 to 100, got {}", c.log_max_size_mb),
        ));
    }
    if !(2..=64).contains(&c.max_connections) {
        return Err(err(
            "max_connections",
            format!("must be 2 to 64, got {}", c.max_connections),
        ));
    }
    if !(1..=10).contains(&c.max_queued) {
        return Err(err(
            "max_queued",
            format!("must be 1 to 10, got {}", c.max_queued),
        ));
    }
    if !is_folder(&c.recordings_folder) {
        return Err(err("recordings_folder", FOLDER_RULE.to_owned()));
    }
    for (name, client) in &c.clients {
        let key = format!("clients.{name}.wait_seconds");
        if name.parse::<ClientName>().is_err() {
            return Err(ConfigError {
                line: text
                    .lines()
                    .position(|l| {
                        key_of(l).is_some_and(|k| k.starts_with(&format!("clients.{name}.")))
                    })
                    .map(|i| i + 1),
                key: Some(key),
                message: format!("'{name}' is not an app name (1 to 32 of a-z, 0-9 and '-')"),
                kind: ConfigProblem::BadValue,
            });
        }
        if client.wait_seconds > MAX_WAIT_SECONDS {
            return Err(err(
                &key,
                format!(
                    "must be 0 to {MAX_WAIT_SECONDS}, got {}",
                    client.wait_seconds
                ),
            ));
        }
    }
    if c.memory_limit_mb <= c.memory_target_mb {
        return Err(err(
            "memory_limit_mb",
            format!(
                "({}) must be greater than memory_target_mb ({})",
                c.memory_limit_mb, c.memory_target_mb
            ),
        ));
    }
    Ok(())
}

fn line_of_offset(text: &str, offset: usize) -> usize {
    text.as_bytes()
        .iter()
        .take(offset)
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

/// The line on which `key` is assigned, for a flat settings file.
fn line_of_key(text: &str, key: &str) -> Option<usize> {
    text.lines()
        .position(|l| key_of(l) == Some(key))
        .map(|i| i + 1)
}

fn key_on_line(text: &str, line: usize) -> Option<String> {
    text.lines()
        .nth(line.checked_sub(1)?)
        .and_then(key_of)
        .map(str::to_owned)
}

fn key_of(line: &str) -> Option<&str> {
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    (!key.is_empty() && !key.starts_with('#')).then_some(key)
}

#[cfg(test)]
mod tests {

    fn id(s: &str) -> ModelId {
        s.parse().expect("id")
    }

    #[test]
    fn with_model_replaces_the_setting_and_keeps_the_rest() {
        let text = "# my settings\nkeep_recordings = 5\nmodel = \"old\" # was\n# model = \"x\"\nlog_level = \"debug\"\n";
        let out = with_model(text, &id("new-1")).expect("edit");
        assert_eq!(
            out,
            "# my settings\nkeep_recordings = 5\nmodel = \"new-1\" # was\n# model = \"x\"\nlog_level = \"debug\"\n"
        );
        assert_eq!(
            with_model(
                "# a\r\nmodel = \"old\"\r\nkeep_recordings = 2\r\n",
                &id("m")
            )
            .expect("crlf"),
            "# a\r\nmodel = \"m\"\r\nkeep_recordings = 2\r\n",
            "Windows line endings are kept"
        );
        for quoted in [
            "\"model\" = \"old\"\n",
            "'model'=\"old\"\n",
            "  model=\"old\"\n",
        ] {
            assert_eq!(
                with_model(quoted, &id("m")).expect(quoted),
                "model = \"m\"\n",
                "{quoted}"
            );
        }
        assert_eq!(parse_config(&out).expect("valid").keep_recordings, 5);
    }

    #[test]
    fn with_setting_changes_one_setting_and_checks_it() {
        let text = "# mine\nkeep_recordings = 5 # five\n";
        assert_eq!(
            with_setting(text, "keep_recordings", "2").expect("edit"),
            "# mine\nkeep_recordings = 2 # five\n"
        );
        assert_eq!(
            with_setting(text, "trim_silence", "false").expect("add"),
            "trim_silence = false\n# mine\nkeep_recordings = 5 # five\n"
        );
        let e = with_setting(text, "keep_recordings", "11").expect_err("bounds");
        assert!(
            e.to_string().contains("keep_recordings must be 0 to 10"),
            "{e}"
        );
        let e = with_setting("", "memory_target_mb", "2000").expect_err("pair");
        assert!(
            matches!(&e, SetError::WouldBreak(p) if p.key.as_deref() == Some("memory_limit_mb")),
            "the new value breaks a rule, the file was fine: {e:?}"
        );
        assert!(matches!(
            with_setting("[t]\nx = 1\n", "trim_silence", "false"),
            Err(SetError::Invalid(_))
        ));
        assert!(matches!(
            with_setting(text, "keep_recordings", "11"),
            Err(SetError::WouldBreak(_))
        ));
    }

    /// A `#` in a folder's name is no comment, and a quote in it does not end it.
    #[test]
    fn a_folder_with_any_name_can_be_set_and_changed() {
        let folder = setting("recordings_folder").expect("setting");
        let mut text = "recordings_folder = '~/a' # mine\n".to_owned();
        for path in ["~/C# \"notes\"", "/Volumes/It's/#1", "~/a\\", "~/plain"] {
            let value = value_text(folder, path).expect(path);
            text = with_setting(&text, "recordings_folder", &value).expect(path);
            let config = parse_config(&text).expect(path);
            assert_eq!(config.recordings_folder, path);
            assert!(text.ends_with(" # mine\n"), "{text}");
            assert_eq!(text.matches("mine").count(), 1, "{text}");
        }
        for bad in ["notes", "", "~", "~other/x", "/a\nb"] {
            assert!(value_text(folder, bad).is_err(), "{bad:?}");
            let text = format!("recordings_folder = {}\n", toml::Value::from(bad));
            let e = parse_config(&text).expect_err(bad);
            assert!(e.detail().ends_with(FOLDER_RULE), "{}", e.detail());
        }
    }

    #[test]
    fn recordings_go_to_a_file_in_documents_unless_set() {
        let c = Config::default();
        assert!(c.recordings_save.saves() && !c.recordings_save.copies());
        assert_eq!(
            c.recordings_folder_in(Path::new("/Users/me")),
            Path::new("/Users/me/Documents/utter")
        );
        let c =
            parse_config("recordings_save = \"both\"\nrecordings_folder = \"/x\"\n").expect("ok");
        assert!(c.recordings_save.saves() && c.recordings_save.copies());
        assert_eq!(
            c.recordings_folder_in(Path::new("/Users/me")),
            Path::new("/x")
        );
        let c = parse_config("recordings_save = \"clipboard\"\n").expect("ok");
        assert!(!c.recordings_save.saves() && c.recordings_save.copies());
        assert!(parse_config("recordings_save = \"no\"\n").is_err());
    }

    #[test]
    fn a_byte_order_mark_is_kept_in_front() {
        let text = "\u{feff}keep_recordings = 5\n";
        assert_eq!(parse_config(text).expect("valid").keep_recordings, 5);
        assert_eq!(
            with_setting(text, "keep_recordings", "2").expect("edit"),
            "\u{feff}keep_recordings = 2\n"
        );
        assert_eq!(
            with_setting(text, "trim_silence", "false").expect("add"),
            "\u{feff}trim_silence = false\nkeep_recordings = 5\n"
        );
    }

    #[test]
    fn values_are_checked_against_the_setting_kind() {
        let v = |k: &str, input: &str| value_text(setting(k).expect(k), input);
        assert_eq!(v("trim_silence", "false").expect("bool"), "false");
        assert_eq!(v("keep_recordings", "4").expect("num"), "4");
        assert_eq!(v("log_level", "debug").expect("level"), "\"debug\"");
        assert!(v("trim_silence", "no").is_err_and(|e| e.contains("true or false")));
        assert!(v("keep_recordings", "-1").is_err_and(|e| e.contains("whole number")));
        assert!(v("log_level", "loud").is_err_and(|e| e.contains("error, warn, info or debug")));
        assert!(setting("nope").is_none());
        let shown = Config::default();
        assert_eq!(shown.value_of("idle_unload_minutes").as_deref(), Some("5"));
        assert_eq!(shown.value_of("model"), None);
        assert_eq!(shown.value_of("log_level").as_deref(), Some("info"));
        for s in SETTINGS {
            assert!(
                s.key == "model" || shown.value_of(s.key).is_some(),
                "{} has a value",
                s.key
            );
        }
    }

    #[test]
    fn with_model_adds_the_setting_when_missing() {
        assert_eq!(with_model("", &id("m")).expect("empty"), "model = \"m\"\n");
        assert_eq!(
            with_model("trim_silence = false", &id("m")).expect("no newline"),
            "model = \"m\"\ntrim_silence = false\n"
        );
        assert!(
            matches!(
                with_model("models_x_is_not_it = 1\n", &id("m")),
                Err(SetError::Invalid(ConfigError {
                    kind: ConfigProblem::UnknownSetting,
                    ..
                }))
            ),
            "an invalid file is refused, not rewritten"
        );
    }

    #[test]
    fn set_model_writes_the_file_privately() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "keep_recordings = 2\n").expect("write");
        set_model(&file, &id("abc")).expect("set");
        let c = load_config(&file).expect("load");
        assert_eq!(c.model, Some(id("abc")));
        assert_eq!(c.keep_recordings, 2);
        let mode = std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        set_model(&dir.path().join("new.toml"), &id("x")).expect("missing file");
    }
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        let c = parse_config("").expect("parse");
        assert_eq!(c, Config::default());
        assert_eq!(c.model, None);
        assert_eq!(c.idle_unload_minutes, 5);
        assert_eq!(c.keep_recordings, 3);
        assert!(c.trim_silence);
        assert!(!c.use_hints);
        assert!(parse_config("use_hints = true\n").expect("parse").use_hints);
        assert_eq!(c.log_level, LogLevel::Info);
        assert_eq!(c.log_max_files, 5);
        assert_eq!(c.log_max_size_mb, 5);
        assert!(c.notifications);
        assert_eq!(c.memory_target_mb, 600, "on top of the model");
        assert_eq!(c.memory_limit_mb, 1300, "on top of the model");
        assert!(
            c.worker_sandbox,
            "the worker sandbox is on unless turned off"
        );
        let off = parse_config("worker_sandbox = false\n").expect("parse");
        assert!(!off.worker_sandbox);
        assert_eq!(off.value_of("worker_sandbox").as_deref(), Some("false"));
        assert!(parse_config("worker_sandbox = 1\n").is_err());
    }

    #[test]
    fn dictation_settings_default_on_and_typed() {
        let c = Config::default();
        assert!(c.dictation && c.sounds);
        assert_eq!(c.dictation_output, Output::Type);
        let set =
            parse_config("dictation = false\nsounds = false\ndictation_output = \"clipboard\"\n")
                .expect("parse");
        assert!(!set.dictation && !set.sounds);
        assert_eq!(set.dictation_output, Output::Clipboard);
        assert_eq!(
            set.value_of("dictation_output").as_deref(),
            Some("clipboard")
        );
        assert_eq!(set.value_of("dictation").as_deref(), Some("false"));
        assert!(parse_config("dictation_output = \"paste\"\n").is_err());
        let v = |k: &str, input: &str| value_text(setting(k).expect(k), input);
        assert_eq!(v("dictation_output", "type").expect("type"), "\"type\"");
        assert!(
            v("dictation_output", "paste")
                .is_err_and(|e| e.contains("type, clipboard or type_and_copy"))
        );
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            load_config(&dir.path().join("config.toml")).expect("load"),
            Config::default()
        );
    }

    #[test]
    fn values_are_read() {
        let c = parse_config("model = \"parakeet\"\nkeep_recordings = 0\nlog_level = \"debug\"\n")
            .expect("parse");
        assert_eq!(c.model.as_ref().map(ModelId::as_str), Some("parakeet"));
        assert_eq!(c.keep_recordings, 0);
        assert_eq!(c.log_level, LogLevel::Debug);
    }

    #[test]
    fn unknown_key_reports_line() {
        let e =
            parse_config("trim_silence = true\nidle_unload_minuts = 0\n").expect_err("must fail");
        assert_eq!(e.line, Some(2));
        assert_eq!(e.key.as_deref(), Some("idle_unload_minuts"));
        assert_eq!(
            e.to_string(),
            "config.toml line 2: unknown setting 'idle_unload_minuts'"
        );
    }

    #[test]
    fn keep_recordings_11_rejected_with_line() {
        let e = parse_config("# comment\nkeep_recordings = 11\n").expect_err("must fail");
        assert_eq!(e.line, Some(2));
        assert_eq!(e.key.as_deref(), Some("keep_recordings"));
        assert!(e.message.contains("0 to 10"), "{}", e.message);
    }

    #[test]
    fn keep_recordings_0_and_10_accepted() {
        assert_eq!(
            parse_config("keep_recordings = 0")
                .expect("0")
                .keep_recordings,
            0
        );
        assert_eq!(
            parse_config("keep_recordings = 10")
                .expect("10")
                .keep_recordings,
            10
        );
    }

    #[test]
    fn wrong_type_reported() {
        let e = parse_config("keep_recordings = \"three\"\n").expect_err("must fail");
        assert_eq!(e.line, Some(1));
        assert_eq!(e.key.as_deref(), Some("keep_recordings"));
    }

    #[test]
    fn negative_number_reported() {
        let e = parse_config("idle_unload_minutes = -1\n").expect_err("must fail");
        assert_eq!(e.line, Some(1));
    }

    #[test]
    fn other_ranges_checked() {
        for bad in [
            "log_max_files = 0",
            "log_max_files = 51",
            "log_max_size_mb = 0",
            "log_max_size_mb = 101",
            "idle_unload_minutes = 1441",
        ] {
            assert!(parse_config(bad).is_err(), "{bad} should be rejected");
        }
        for good in [
            "log_max_files = 1",
            "log_max_files = 50",
            "log_max_size_mb = 100",
            "idle_unload_minutes = 0",
            "idle_unload_minutes = 1440",
        ] {
            assert!(parse_config(good).is_ok(), "{good} should be accepted");
        }
    }

    #[test]
    fn active_percent_defaults_to_150() {
        assert_eq!(Config::default().idle_unload_active_percent, 150);
    }

    #[test]
    fn active_percent_range_is_checked() {
        for bad in [
            "idle_unload_active_percent = 99",
            "idle_unload_active_percent = 401",
        ] {
            let e = parse_config(bad).expect_err(bad);
            assert!(e.to_string().contains("must be 100 to 400"), "{bad}: {e}");
        }
        for good in [
            "idle_unload_active_percent = 100",
            "idle_unload_active_percent = 400",
        ] {
            assert!(parse_config(good).is_ok(), "{good} should be accepted");
        }
    }

    #[test]
    fn active_percent_can_be_set_and_shown() {
        let text = with_setting("", "idle_unload_active_percent", "200").expect("set");
        let c = parse_config(&text).expect("parse");
        assert_eq!(
            c.value_of("idle_unload_active_percent").as_deref(),
            Some("200")
        );
        assert!(setting("idle_unload_active_percent").is_some());
    }

    #[test]
    fn limit_must_exceed_target() {
        let e =
            parse_config("memory_target_mb = 500\nmemory_limit_mb = 400\n").expect_err("must fail");
        assert_eq!(e.key.as_deref(), Some("memory_limit_mb"));
        assert_eq!(e.line, Some(2));
    }

    #[test]
    fn log_level_accepts_lowercase_names_only() {
        for ok in ["error", "warn", "info", "debug"] {
            assert!(
                parse_config(&format!("log_level = \"{ok}\"")).is_ok(),
                "{ok}"
            );
        }
        assert!(parse_config("log_level = \"Info\"").is_err());
        assert!(parse_config("log_level = \"verbose\"").is_err());
    }

    #[test]
    fn broken_toml_reports_line() {
        let e = parse_config("keep_recordings = 3\nthis is not toml\n").expect_err("must fail");
        assert_eq!(e.line, Some(2));
    }

    #[test]
    fn max_connections_range() {
        assert_eq!(parse_config("").expect("default").max_connections, 3);
        for good in [2, 3, 64] {
            assert!(
                parse_config(&format!("max_connections = {good}")).is_ok(),
                "{good}"
            );
        }
        for bad in [0, 1, 65] {
            let e = parse_config(&format!("max_connections = {bad}")).expect_err("bad");
            assert_eq!(e.key.as_deref(), Some("max_connections"));
            assert_eq!(
                e.detail(),
                "config.toml line 1: max_connections must be 2 to 64"
            );
        }
    }

    #[test]
    fn config_detail_is_fixed_text() {
        let cases = [
            (
                "keep_recordings = 11\n",
                "config.toml line 1: keep_recordings must be 0 to 10",
            ),
            (
                "# c\nkeep_recordings = \"zzsecret\"\n",
                "config.toml line 2: keep_recordings has the wrong type",
            ),
            ("zzsecret = 1\n", "config.toml line 1: unknown setting"),
            (
                "trim_silence = true\nzzsecret here\n",
                "config.toml line 2: not valid TOML",
            ),
            (
                "model = \"zzsecret/../x\"\n",
                "config.toml line 1: model must be a model ID (letters, digits, '.', '_', '-')",
            ),
            (
                "idle_unload_minutes = -1\n",
                "config.toml line 1: idle_unload_minutes must be 0 to 1440",
            ),
            (
                "log_level = \"zzsecret\"\n",
                "config.toml line 1: log_level must be error, warn, info or debug",
            ),
            (
                "memory_target_mb = 500\nmemory_limit_mb = 400\n",
                "config.toml line 2: memory_limit_mb must be greater than memory_target_mb",
            ),
        ];
        for (text, want) in cases {
            let e = parse_config(text).expect_err(text);
            assert_eq!(e.detail(), want, "{text:?}");
            assert!(!e.detail().contains("zzsecret"));
        }
    }

    #[test]
    fn unreadable_file_has_fixed_detail() {
        let dir = tempfile::tempdir().expect("tempdir");
        let e = load_config(dir.path()).expect_err("a directory cannot be read as a file");
        assert_eq!(e.kind, ConfigProblem::Unreadable);
        assert_eq!(e.detail(), "config.toml cannot be read");
    }

    #[test]
    fn bad_model_names_rejected_with_line() {
        for bad in ["\"\"", "\"../../x\"", "\"a/b\""] {
            let e = parse_config(&format!("trim_silence = true\nmodel = {bad}\n")).expect_err(bad);
            assert_eq!(e.line, Some(2), "{bad}");
            assert_eq!(e.key.as_deref(), Some("model"), "{bad}");
        }
    }

    #[test]
    fn the_indicator_is_on_and_hidden_from_screen_capture_by_default() {
        let c = Config::default();
        assert!(c.dictation_indicator);
        assert!(!c.indicator_in_screen_capture);
        let set = parse_config("dictation_indicator = false\nindicator_in_screen_capture = true\n")
            .expect("parse");
        assert!(!set.dictation_indicator);
        assert!(set.indicator_in_screen_capture);
        assert_eq!(
            set.value_of("dictation_indicator").as_deref(),
            Some("false")
        );
        assert_eq!(
            set.value_of("indicator_in_screen_capture").as_deref(),
            Some("true")
        );
        assert!(setting("dictation_indicator").is_some());
        assert!(setting("indicator_in_screen_capture").is_some());
        assert!(parse_config("dictation_indicator = \"no\"\n").is_err());
    }

    #[test]
    fn utter_presses_return_or_undo_only_once_switched_on() {
        let c = Config::default();
        assert!(!c.dictation_shift_sends && !c.dictation_control_undoes);
        let shift = parse_config(
            "dictation_shift_sends = true
",
        )
        .expect("parse");
        assert!(shift.dictation_shift_sends && !shift.dictation_control_undoes);
        let control = parse_config(
            "dictation_control_undoes = true
",
        )
        .expect("parse");
        assert!(!control.dictation_shift_sends && control.dictation_control_undoes);
        for (config, key) in [
            (shift, "dictation_shift_sends"),
            (control, "dictation_control_undoes"),
        ] {
            assert_eq!(config.value_of(key).as_deref(), Some("true"));
            assert!(setting(key).is_some());
            assert!(parse_config(&format!("{key} = 1\n")).is_err());
        }
    }

    #[test]
    fn indicator_messages_last_two_seconds_unless_set() {
        assert_eq!(Config::default().indicator_message_seconds, 2);
        let set = parse_config("indicator_message_seconds = 7\n").expect("parse");
        assert_eq!(set.indicator_message_seconds, 7);
        assert_eq!(
            set.value_of("indicator_message_seconds").as_deref(),
            Some("7")
        );
        assert!(setting("indicator_message_seconds").is_some());
        for bad in ["0", "31", "-1", "\"two\""] {
            let text = format!("indicator_message_seconds = {bad}\n");
            assert!(parse_config(&text).is_err(), "{bad}");
        }
        assert!(parse_config("indicator_message_seconds = 30\n").is_ok());
        assert!(parse_config("indicator_message_seconds = 1\n").is_ok());
    }

    #[test]
    fn the_trigger_key_and_mode_default_to_holding_right_option() {
        let c = Config::default();
        assert_eq!(c.dictation_key, DictationKey::RightOption);
        assert_eq!(c.dictation_mode, DictationMode::Hold);
        assert_eq!(c.dictation_live, DictationLive::Off);
        let live = parse_config("dictation_live = \"paste\"\n").expect("ok");
        assert_eq!(live.dictation_live, DictationLive::Paste);
        assert_eq!(live.value_of("dictation_live").as_deref(), Some("paste"));
        assert!(parse_config("dictation_live = \"on\"\n").is_err());
        for key in DictationKey::ALL {
            let set = parse_config(&format!("dictation_key = \"{}\"\n", key.as_str()));
            assert_eq!(set.expect("parse").dictation_key, key);
        }
        let set = parse_config("dictation_key = \"fn\"\ndictation_mode = \"tap\"\n").expect("ok");
        assert_eq!(set.value_of("dictation_key").as_deref(), Some("fn"));
        assert_eq!(set.value_of("dictation_mode").as_deref(), Some("tap"));
    }

    #[test]
    fn a_trigger_key_that_is_not_offered_is_refused_with_the_choices() {
        assert!(parse_config("dictation_key = \"left_command\"\n").is_err());
        assert!(parse_config("dictation_mode = \"toggle\"\n").is_err());
        let v = |k: &str, input: &str| value_text(setting(k).expect(k), input);
        assert_eq!(
            v("dictation_key", "left_option").as_deref(),
            Ok("\"left_option\"")
        );
        assert!(
            v("dictation_key", "shift")
                .is_err_and(|e| e.contains("right_option, right_command, fn or left_option"))
        );
        assert!(v("dictation_mode", "x").is_err_and(|e| e.contains("hold or tap")));
    }

    #[test]
    fn dictation_output_can_type_and_keep_a_copy() {
        let set = parse_config("dictation_output = \"type_and_copy\"\n").expect("parse");
        assert_eq!(set.dictation_output, Output::TypeAndCopy);
        assert_eq!(
            set.value_of("dictation_output").as_deref(),
            Some("type_and_copy")
        );
        let s = setting("dictation_output").expect("known");
        assert_eq!(
            value_text(s, "type_and_copy").as_deref(),
            Ok("\"type_and_copy\"")
        );
        assert!(value_text(s, "paste").is_err_and(|e| e.contains("type_and_copy")));
    }

    #[test]
    fn up_to_ten_requests_wait_by_default() {
        assert_eq!(parse_config("").expect("default").max_queued, 10);
        for good in [1, 5, 10] {
            let c = parse_config(&format!("max_queued = {good}\n")).expect("good");
            assert_eq!(c.max_queued, good);
            assert_eq!(c.value_of("max_queued"), Some(good.to_string()));
        }
        for bad in [0, 11] {
            let e = parse_config(&format!("max_queued = {bad}\n")).expect_err("bad");
            assert_eq!(e.key.as_deref(), Some("max_queued"));
            assert_eq!(e.line, Some(1));
        }
        assert!(setting("max_queued").is_some());
    }

    #[test]
    fn apps_wait_ten_seconds_unless_set() {
        let switchboard: ClientName = "switchboard".parse().expect("name");
        let other: ClientName = "other".parse().expect("name");
        let c = parse_config("").expect("default");
        assert_eq!(c.wait_of(&switchboard), std::time::Duration::from_secs(10));
        let c = parse_config("clients.switchboard.wait_seconds = 30\n").expect("dotted");
        assert_eq!(c.wait_of(&switchboard), std::time::Duration::from_secs(30));
        assert_eq!(c.wait_of(&other), std::time::Duration::from_secs(10));
        let c = parse_config("[clients.switchboard]\nwait_seconds = 0\n").expect("table");
        assert_eq!(c.wait_of(&switchboard), std::time::Duration::ZERO);
        assert!(parse_config("clients.switchboard.wait_seconds = 120\n").is_ok());
    }

    #[test]
    fn a_bad_app_wait_is_reported_with_its_line() {
        let e = parse_config("keep_recordings = 1\nclients.switchboard.wait_seconds = 121\n")
            .expect_err("too long");
        assert_eq!(e.key.as_deref(), Some("clients.switchboard.wait_seconds"));
        assert_eq!(e.line, Some(2));
        assert!(e.message.contains("0 to 120"), "{}", e.message);
        let e = parse_config("clients.Switch_Board.wait_seconds = 5\n").expect_err("name");
        assert_eq!(e.kind, ConfigProblem::BadValue);
        assert!(e.message.contains("Switch_Board"), "{}", e.message);
        assert!(
            parse_config("clients.switchboard.wait = 5\n").is_err(),
            "unknown key"
        );
    }

    #[test]
    fn an_app_wait_is_set_on_one_line_and_keeps_the_rest() {
        let name: ClientName = "switchboard".parse().expect("name");
        let text = "# mine\nkeep_recordings = 5\n";
        let out = with_client_wait(text, &name, 30).expect("add");
        assert_eq!(
            out,
            "clients.switchboard.wait_seconds = 30\n# mine\nkeep_recordings = 5\n"
        );
        let out = with_client_wait(&out, &name, 45).expect("replace");
        assert_eq!(
            out,
            "clients.switchboard.wait_seconds = 45\n# mine\nkeep_recordings = 5\n"
        );
        assert!(matches!(
            with_client_wait(text, &name, 121),
            Err(SetError::WouldBreak(_))
        ));
        let table = "[clients.switchboard]\nwait_seconds = 5\n";
        assert!(
            with_client_wait(table, &name, 30).is_err(),
            "a hand-made table is left alone"
        );
    }
}
