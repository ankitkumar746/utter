//! The settings file, `config.toml`. Unknown settings and bad values are reported with
//! their line, so a typo is never silently ignored.

use std::fmt;
use std::io;
use std::path::Path;

use serde::Deserialize;

use crate::types::ModelId;

/// All settings. A missing setting takes its default.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Active model ID; none until one is chosen.
    pub model: Option<ModelId>,
    /// Minutes of idleness before the model is unloaded; 0 = never.
    pub idle_unload_minutes: u32,
    /// How many recent recordings to keep, 0 to 10.
    pub keep_recordings: u8,
    /// Whether silence is trimmed before transcribing.
    pub trim_silence: bool,
    /// Lowest level written to the log.
    pub log_level: LogLevel,
    /// Rotated log files kept.
    pub log_max_files: u32,
    /// Size of each log file, in MB.
    pub log_max_size_mb: u32,
    /// Show a macOS notification when utter enters the `error` state.
    pub notifications: bool,
    /// The worker's normal memory ceiling ("request"), in MB.
    pub memory_target_mb: u32,
    /// The worker's runaway limit, in MB; the worker is ended above it.
    pub memory_limit_mb: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            model: None,
            idle_unload_minutes: 5,
            keep_recordings: 3,
            trim_silence: true,
            log_level: LogLevel::Info,
            log_max_files: 5,
            log_max_size_mb: 5,
            notifications: true,
            memory_target_mb: 450,
            memory_limit_mb: 1536,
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

/// A problem in the settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// The line it is on, counting from 1, when known.
    pub line: Option<usize>,
    /// The setting it concerns, when known.
    pub key: Option<String>,
    /// What is wrong.
    pub message: String,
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
        }),
    }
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
        };
    }
    let key = line.and_then(|l| key_on_line(text, l));
    let first = raw.lines().next().unwrap_or("invalid settings");
    let message = match &key {
        Some(k) => format!("'{k}': {first}"),
        None => first.to_owned(),
    };
    ConfigError { line, key, message }
}

fn validate(text: &str, c: &Config) -> Result<(), ConfigError> {
    let err = |key: &str, message: String| ConfigError {
        line: line_of_key(text, key),
        key: Some(key.to_owned()),
        message: format!("'{key}' {message}"),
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
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        let c = parse_config("").expect("parse");
        assert_eq!(c, Config::default());
        assert_eq!(c.model, None);
        assert_eq!(c.idle_unload_minutes, 5);
        assert_eq!(c.keep_recordings, 3);
        assert!(c.trim_silence);
        assert_eq!(c.log_level, LogLevel::Info);
        assert_eq!(c.log_max_files, 5);
        assert_eq!(c.log_max_size_mb, 5);
        assert!(c.notifications);
        assert_eq!(c.memory_target_mb, 450);
        assert_eq!(c.memory_limit_mb, 1536);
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
    fn bad_model_names_rejected_with_line() {
        for bad in ["\"\"", "\"../../x\"", "\"a/b\""] {
            let e = parse_config(&format!("trim_silence = true\nmodel = {bad}\n")).expect_err(bad);
            assert_eq!(e.line, Some(2), "{bad}");
            assert_eq!(e.key.as_deref(), Some("model"), "{bad}");
        }
    }
}
