//! utter's log: one JSON object per line, metadata only, rotated by size.
//!
//! Rule for every event added later: each field is a number, an enum, an ID or a
//! validated name. No field may carry free text, so audio, transcript text, hints and
//! tokens can never reach the log by accident. String values are also passed through a
//! character filter when written, as a second line of defence.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use crate::clients::ClientName;
pub use crate::config::LogLevel;
use crate::ids::TranscriptionId;
pub use crate::types::ErrorCode;
use crate::types::ModelId;

const FILE_NAME: &str = "utter.log";

/// Everything utter can write to its log. See the module rule before adding a variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEvent {
    /// The daemon started.
    DaemonStarted {
        /// utter's version.
        version: &'static str,
    },
    /// The daemon is shutting down.
    DaemonStopping,
    /// A request was refused before a job started.
    RequestRejected {
        /// HTTP status.
        status: u16,
        /// Error code.
        code: ErrorCode,
    },
    /// A transcription finished.
    TranscribeDone {
        /// Which client asked.
        client: ClientName,
        /// The transcription's ID.
        id: TranscriptionId,
        /// Length of the audio.
        audio_ms: u64,
        /// Time taken.
        ms: u64,
        /// Model ID.
        model: ModelId,
    },
    /// A transcription failed.
    TranscribeFailed {
        /// Which client asked.
        client: ClientName,
        /// The transcription's ID.
        id: TranscriptionId,
        /// Error code.
        code: ErrorCode,
    },
    /// The settings file has a problem.
    ConfigInvalid {
        /// The line, when known.
        line: Option<usize>,
    },
}

enum Value<'a> {
    Str(&'a str),
    Num(u64),
    Null,
}

impl LogEvent {
    fn name(&self) -> &'static str {
        match self {
            LogEvent::DaemonStarted { .. } => "daemon_started",
            LogEvent::DaemonStopping => "daemon_stopping",
            LogEvent::RequestRejected { .. } => "request_rejected",
            LogEvent::TranscribeDone { .. } => "transcribe_done",
            LogEvent::TranscribeFailed { .. } => "transcribe_failed",
            LogEvent::ConfigInvalid { .. } => "config_invalid",
        }
    }

    fn fields(&self) -> Vec<(&'static str, Value<'_>)> {
        match self {
            LogEvent::DaemonStarted { version } => vec![("version", Value::Str(version))],
            LogEvent::DaemonStopping => vec![],
            LogEvent::RequestRejected { status, code } => {
                vec![
                    ("status", Value::Num(u64::from(*status))),
                    ("code", Value::Str(code.as_str())),
                ]
            }
            LogEvent::TranscribeDone {
                client,
                id,
                audio_ms,
                ms,
                model,
            } => vec![
                ("client", Value::Str(client.as_str())),
                ("id", Value::Str(id.as_str())),
                ("audio_ms", Value::Num(*audio_ms)),
                ("ms", Value::Num(*ms)),
                ("model", Value::Str(model.as_str())),
            ],
            LogEvent::TranscribeFailed { client, id, code } => vec![
                ("client", Value::Str(client.as_str())),
                ("id", Value::Str(id.as_str())),
                ("code", Value::Str(code.as_str())),
            ],
            LogEvent::ConfigInvalid { line } => {
                vec![("line", line.map_or(Value::Null, |l| Value::Num(l as u64)))]
            }
        }
    }
}

/// One log line, without the trailing newline.
pub fn format_line(at: OffsetDateTime, level: LogLevel, event: &LogEvent) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    let mut out = format!(
        "{{\"ts\":\"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z\",\"level\":\"{}\",\"event\":\"{}\"",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond(),
        level.as_str(),
        event.name(),
    );
    for (key, value) in event.fields() {
        out.push_str(&format!(",\"{key}\":"));
        match value {
            Value::Str(s) => {
                out.push('"');
                out.push_str(&safe(s));
                out.push('"');
            }
            Value::Num(n) => out.push_str(&n.to_string()),
            Value::Null => out.push_str("null"),
        }
    }
    out.push('}');
    out
}

/// Keeps only characters that cannot carry sentences or break the JSON line.
fn safe(s: &str) -> String {
    let filtered: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._:-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if filtered.is_empty() {
        "_".into()
    } else {
        filtered
    }
}

/// Writes log lines to `utter.log` and rotates it by size.
#[derive(Debug)]
pub struct LogWriter {
    dir: PathBuf,
    file: File,
    size: u64,
    max_files: u32,
    max_size_bytes: u64,
    level: LogLevel,
    rotation_error: Option<io::Error>,
    /// The last write failed part-way, so the file may end in half a line.
    broken_line: bool,
}

impl LogWriter {
    /// Opens (or creates, mode 0600) `utter.log` in `dir` for appending.
    pub fn open(
        dir: &Path,
        max_files: u32,
        max_size_bytes: u64,
        level: LogLevel,
    ) -> io::Result<LogWriter> {
        let file = open_log(&dir.join(FILE_NAME))?;
        let size = file.metadata()?.len();
        Ok(LogWriter {
            dir: dir.to_path_buf(),
            file,
            size,
            max_files: max_files.max(1),
            max_size_bytes,
            level,
            rotation_error: None,
            broken_line: false,
        })
    }

    /// Writes one event at `level`, if the writer's level lets it through.
    pub fn write(&mut self, level: LogLevel, event: &LogEvent) -> io::Result<()> {
        if level > self.level {
            return Ok(());
        }
        let mut line = format_line(OffsetDateTime::now_utc(), level, event);
        line.push('\n');
        let len = line.len() as u64;
        if self.size > 0 && self.size + len > self.max_size_bytes {
            match self.rotate() {
                Ok(()) => self.rotation_error = None,
                Err(e) => {
                    // Keep writing to the current file. Counting from zero again means
                    // the next attempt comes only after another full file's worth, so a
                    // full disk cannot cause a storm of rotations.
                    self.rotation_error = Some(e);
                    self.size = 0;
                }
            }
        }
        write_line(&mut self.file, &line, &mut self.broken_line)?;
        self.size += len;
        Ok(())
    }

    /// The error from the last rotation attempt, if it failed (for `utter status` and
    /// `utter doctor`). Cleared by the next successful rotation.
    pub fn rotation_error(&self) -> Option<&io::Error> {
        self.rotation_error.as_ref()
    }

    /// Rotates the files. The new file is created first, so nothing is moved or deleted
    /// unless the new file can exist.
    fn rotate(&mut self) -> io::Result<()> {
        let path = |n: u32| {
            if n == 0 {
                self.dir.join(FILE_NAME)
            } else {
                self.dir.join(format!("{FILE_NAME}.{n}"))
            }
        };
        let fresh_path = self.dir.join(format!("{FILE_NAME}.new"));
        let fresh = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&fresh_path)?;
        let shifted = (|| {
            let oldest = self.max_files - 1;
            remove_if_present(&path(oldest))?;
            for n in (0..oldest).rev() {
                match std::fs::rename(path(n), path(n + 1)) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
            std::fs::rename(&fresh_path, path(0))
        })();
        if let Err(e) = shifted {
            let _ = std::fs::remove_file(&fresh_path);
            return Err(e);
        }
        self.file = fresh;
        self.size = 0;
        Ok(())
    }
}

/// Writes one line. After a failed write the file may end in half a line, so the next
/// line starts with a newline of its own; the half line is then on a line by itself and
/// `utter log` skips it.
fn write_line<W: Write>(w: &mut W, line: &str, broken: &mut bool) -> io::Result<()> {
    if *broken {
        w.write_all(b"\n")?;
        *broken = false;
    }
    w.write_all(line.as_bytes()).inspect_err(|_| *broken = true)
}

fn open_log(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::id_from_parts;
    use std::os::unix::fs::PermissionsExt;
    use time::{Date, Month};

    fn fixed_time() -> time::OffsetDateTime {
        Date::from_calendar_date(2026, Month::November, 28)
            .expect("date")
            .with_hms_milli(23, 10, 0, 123)
            .expect("time")
            .assume_utc()
    }

    fn done() -> LogEvent {
        LogEvent::TranscribeDone {
            client: "switchboard".parse().expect("name"),
            id: id_from_parts(0, [0; 10]),
            audio_ms: 14230,
            ms: 812,
            model: "parakeet-unified-en-0.6b".parse().expect("model"),
        }
    }

    fn all_events() -> Vec<LogEvent> {
        vec![
            LogEvent::DaemonStarted { version: "0.1.0" },
            LogEvent::DaemonStopping,
            LogEvent::RequestRejected {
                status: 401,
                code: ErrorCode::Unauthorized,
            },
            done(),
            LogEvent::TranscribeFailed {
                client: "cli".parse().expect("name"),
                id: id_from_parts(1, [1; 10]),
                code: ErrorCode::Timeout,
            },
            LogEvent::ConfigInvalid { line: Some(3) },
            LogEvent::ConfigInvalid { line: None },
        ]
    }

    #[test]
    fn format_line_exact() {
        let line = format_line(fixed_time(), LogLevel::Info, &done());
        assert_eq!(
            line,
            format!(
                "{{\"ts\":\"2026-11-28T23:10:00.123Z\",\"level\":\"info\",\"event\":\"transcribe_done\",\
                 \"client\":\"switchboard\",\"id\":\"{}\",\"audio_ms\":14230,\"ms\":812,\
                 \"model\":\"parakeet-unified-en-0.6b\"}}",
                "0".repeat(26)
            )
        );
    }

    #[test]
    fn every_line_is_one_json_object() {
        for event in all_events() {
            let line = format_line(fixed_time(), LogLevel::Warn, &event);
            assert!(!line.contains('\n'), "{line}");
            let v: serde_json::Value = serde_json::from_str(&line).expect("json");
            let obj = v.as_object().expect("object");
            for key in ["ts", "level", "event"] {
                assert!(obj.contains_key(key), "{line} lacks {key}");
            }
        }
    }

    #[test]
    fn no_event_can_carry_text() {
        let allowed = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
        };
        for event in all_events() {
            let line = format_line(fixed_time(), LogLevel::Info, &event);
            let v: serde_json::Value = serde_json::from_str(&line).expect("json");
            for (key, value) in v.as_object().expect("object") {
                if let Some(s) = value.as_str() {
                    assert!(allowed(s), "{key}={s:?} in {line}");
                }
            }
        }
    }

    #[test]
    fn rotation_keeps_max_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut w = LogWriter::open(dir.path(), 3, 200, LogLevel::Info).expect("open");
        for _ in 0..50 {
            w.write(LogLevel::Info, &done()).expect("write");
        }
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("dir")
            .map(|e| e.expect("entry").file_name().into_string().expect("utf8"))
            .collect();
        names.sort();
        assert_eq!(names, vec!["utter.log", "utter.log.1", "utter.log.2"]);
    }

    #[test]
    fn single_file_limit_truncates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut w = LogWriter::open(dir.path(), 1, 200, LogLevel::Info).expect("open");
        for _ in 0..20 {
            w.write(LogLevel::Info, &done()).expect("write");
        }
        let names: Vec<_> = std::fs::read_dir(dir.path()).expect("dir").collect();
        assert_eq!(names.len(), 1);
        assert!(
            std::fs::metadata(dir.path().join("utter.log"))
                .expect("meta")
                .len()
                < 400
        );
    }

    #[test]
    fn failed_rotation_keeps_logging_and_deletes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let logs = dir.path().join("logs");
        std::fs::create_dir(&logs).expect("mkdir");
        let mut w = LogWriter::open(&logs, 3, 200, LogLevel::Info).expect("open");
        for _ in 0..10 {
            w.write(LogLevel::Info, &done()).expect("write");
        }
        let before: Vec<_> = std::fs::read_dir(&logs)
            .expect("dir")
            .map(|e| e.expect("e").file_name())
            .collect();
        let lines_before = std::fs::read_to_string(logs.join("utter.log"))
            .expect("read")
            .lines()
            .count();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o500)).expect("read-only");
        for _ in 0..10 {
            w.write(LogLevel::Info, &done())
                .expect("logging keeps working");
        }
        let after: Vec<_> = std::fs::read_dir(&logs)
            .expect("dir")
            .map(|e| e.expect("e").file_name())
            .collect();
        let lines_after = std::fs::read_to_string(logs.join("utter.log"))
            .expect("read")
            .lines()
            .count();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o700)).expect("restore");
        assert_eq!(before, after, "no file deleted or renamed");
        assert_eq!(
            lines_after,
            lines_before + 10,
            "lines still written to the current file"
        );
        assert!(w.rotation_error().is_some());
    }

    /// Accepts `room` bytes, then fails every write.
    struct FillsUp {
        out: Vec<u8>,
        room: usize,
    }

    impl std::io::Write for FillsUp {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.room == 0 {
                return Err(std::io::Error::other("disk full"));
            }
            let n = buf.len().min(self.room);
            self.out.extend_from_slice(&buf[..n]);
            self.room -= n;
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn line_after_a_half_written_one_starts_on_its_own_line() {
        let mut sink = FillsUp {
            out: Vec::new(),
            room: 10,
        };
        let mut broken = false;
        assert!(write_line(&mut sink, "{\"a\":1}\n{\"b\":2}\n", &mut broken).is_err());
        assert!(broken);
        sink.room = 1000;
        write_line(&mut sink, "{\"c\":3}\n", &mut broken).expect("write");
        assert!(!broken);
        let text = String::from_utf8(sink.out).expect("utf8");
        assert_eq!(text.lines().last(), Some("{\"c\":3}"), "{text:?}");
    }

    #[test]
    fn reopening_appends_and_counts_existing_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        LogWriter::open(dir.path(), 5, 10_000, LogLevel::Info)
            .expect("open")
            .write(LogLevel::Info, &done())
            .expect("w1");
        LogWriter::open(dir.path(), 5, 10_000, LogLevel::Info)
            .expect("open")
            .write(LogLevel::Info, &done())
            .expect("w2");
        let text = std::fs::read_to_string(dir.path().join("utter.log")).expect("read");
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn debug_events_dropped_at_info_level() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut w = LogWriter::open(dir.path(), 5, 10_000, LogLevel::Info).expect("open");
        w.write(LogLevel::Debug, &LogEvent::DaemonStopping)
            .expect("write");
        w.write(LogLevel::Error, &LogEvent::DaemonStopping)
            .expect("write");
        let text = std::fs::read_to_string(dir.path().join("utter.log")).expect("read");
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("\"level\":\"error\""));
    }

    #[test]
    fn log_file_is_0600() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut w = LogWriter::open(dir.path(), 5, 10_000, LogLevel::Info).expect("open");
        w.write(LogLevel::Info, &done()).expect("write");
        let mode = std::fs::metadata(dir.path().join("utter.log"))
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
