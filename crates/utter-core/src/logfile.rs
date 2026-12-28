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
        /// The build ID.
        build: &'static str,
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
        /// Time taken in all, from the upload read to the text (what the client sees).
        ms: u64,
        /// Of which waiting for its turn (apps never see this split).
        wait_ms: u64,
        /// Of which loading the model, if this job loaded it.
        load_ms: Option<u64>,
        /// Model ID.
        model: ModelId,
        /// The worker's highest memory footprint so far, in MB, if it could be read.
        peak_mb: Option<u64>,
        /// macOS's memory pressure when the job ended.
        pressure: &'static str,
    },
    /// A job asked for silence trimming but ran untrimmed (the silence detector is
    /// missing or failed).
    SilenceTrimUnavailable,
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
    /// The word list has a problem (its words are never logged).
    WordsInvalid {
        /// The line, when known.
        line: Option<usize>,
    },
    /// A worker process started.
    WorkerStarted {
        /// Its process ID.
        pid: u32,
    },
    /// A worker process ended.
    WorkerExited {
        /// Why, as a fixed name from code.
        cause: &'static str,
        /// Its exit code, if it exited.
        code: Option<i32>,
        /// The signal that ended it, if any.
        signal: Option<i32>,
    },
    /// The self-test finished.
    SelfTestDone {
        /// "passed", "slow", "wrong_text", "stopped", "error" or "bad_clip".
        result: &'static str,
        /// Milliseconds of compute per second of audio on the long run, when measured.
        ms_per_s: Option<u64>,
    },
    /// macOS's memory pressure level changed.
    PressureChanged {
        /// The new level, as a fixed name.
        level: &'static str,
    },
    /// The worker went over the memory target (once per worker).
    MemoryOverTarget {
        /// Its footprint plus its graphics memory, in MB.
        mb: u64,
        /// The graphics part, in MB.
        graphics_mb: u64,
    },
    /// The worker went over the memory limit and is being ended.
    MemoryOverLimit {
        /// Its footprint plus its graphics memory, in MB.
        mb: u64,
        /// The graphics part, in MB.
        graphics_mb: u64,
    },
    /// The model was loaded.
    ModelLoaded {
        /// Time the load took.
        load_ms: u64,
        /// Whether the worker ran in its sandbox (doctor compares these loads).
        sandboxed: bool,
    },
    /// The idle unload was put off once because the person is at the Mac.
    ModelUnloadExtended {
        /// Time until the new unload deadline.
        after_ms: u64,
    },
    /// The worker program could not be started.
    SpawnFailed {
        /// The system's error kind, as a fixed name from code.
        kind: &'static str,
    },
    /// utter entered the `error` state.
    EnteredError {
        /// Why, as a fixed name from code.
        reason: &'static str,
    },
    /// utter left the `error` state.
    LeftError,
    /// The clients folder could not be read; the tokens already loaded stay in force.
    ClientsUnreadable,
    /// `utter cancel` asked to stop the running job and the worker.
    JobStopRequested,
    /// The chosen model will not be loaded (spec 17d, M5-b).
    ModelRefused {
        /// Why, as a fixed name from code: `not_listed`, `other_engine`, `missing` or
        /// `not_verified`.
        reason: &'static str,
    },
    /// A recording could not be saved to history.
    HistoryWriteFailed {
        /// The transcription's ID.
        id: TranscriptionId,
        /// The system's error kind, as a fixed name from code.
        kind: &'static str,
    },
    /// The worker sandbox's self-check ran: `passed`, `leaked` or `could_not_run`.
    SandboxChecked {
        /// The result.
        result: &'static str,
        /// The first try that leaked (a fixed name from code), if any.
        first: Option<&'static str>,
    },
    /// A dictation gave no text.
    DictationFailed {
        /// Its ID.
        id: TranscriptionId,
        /// Why, as a fixed name.
        reason: &'static str,
    },
    /// Live words stopped early; the dictation itself goes on.
    LiveFailed {
        /// Why, as a fixed name.
        reason: &'static str,
    },
    /// Entries that were not utter's own dictations were deleted at start.
    HistoryCleared {
        /// How many entries were deleted.
        count: usize,
    },
    /// A recording was not saved because saves were queued up.
    HistorySkipped {
        /// The transcription's ID.
        id: TranscriptionId,
    },
    /// Client tokens were (re)loaded.
    ClientsLoaded {
        /// Tokens loaded.
        count: usize,
        /// Files skipped.
        skipped: usize,
    },
    /// The settings were reloaded.
    ConfigReloaded,
    /// A connection was closed before any request was read.
    ConnectionRefused {
        /// Why, as a fixed name from code.
        reason: &'static str,
    },
    /// Lines of one kind left out to keep the log short.
    Suppressed {
        /// The event name left out.
        event: &'static str,
        /// How many.
        count: u64,
    },
}

enum Value<'a> {
    Str(&'a str),
    Num(u64),
    Bool(bool),
    Null,
}

impl LogEvent {
    fn name(&self) -> &'static str {
        match self {
            LogEvent::DaemonStarted { .. } => "daemon_started",
            LogEvent::DaemonStopping => "daemon_stopping",
            LogEvent::RequestRejected { .. } => "request_rejected",
            LogEvent::TranscribeDone { .. } => "transcribe_done",
            LogEvent::SilenceTrimUnavailable => "silence_trim_unavailable",
            LogEvent::TranscribeFailed { .. } => "transcribe_failed",
            LogEvent::ConfigInvalid { .. } => "config_invalid",
            LogEvent::WordsInvalid { .. } => "words_invalid",
            LogEvent::WorkerStarted { .. } => "worker_started",
            LogEvent::WorkerExited { .. } => "worker_exited",
            LogEvent::SelfTestDone { .. } => "self_test_done",
            LogEvent::PressureChanged { .. } => "pressure_changed",
            LogEvent::MemoryOverTarget { .. } => "memory_over_target",
            LogEvent::MemoryOverLimit { .. } => "memory_over_limit",
            LogEvent::ModelLoaded { .. } => "model_loaded",
            LogEvent::ModelUnloadExtended { .. } => "model_unload_extended",
            LogEvent::SpawnFailed { .. } => "spawn_failed",
            LogEvent::EnteredError { .. } => "entered_error",
            LogEvent::LeftError => "left_error",
            LogEvent::ModelRefused { .. } => "model_refused",
            LogEvent::ClientsUnreadable => "clients_unreadable",
            LogEvent::JobStopRequested => "job_stop_requested",
            LogEvent::HistoryWriteFailed { .. } => "history_write_failed",
            LogEvent::HistoryCleared { .. } => "history_cleared",
            LogEvent::SandboxChecked { .. } => "sandbox_checked",
            LogEvent::DictationFailed { .. } => "dictation_failed",
            LogEvent::LiveFailed { .. } => "live_failed",
            LogEvent::HistorySkipped { .. } => "history_skipped",
            LogEvent::ClientsLoaded { .. } => "clients_loaded",
            LogEvent::ConfigReloaded => "config_reloaded",
            LogEvent::ConnectionRefused { .. } => "connection_refused",
            LogEvent::Suppressed { .. } => "suppressed",
        }
    }

    /// The event's name as written in the log.
    pub fn event_name(&self) -> &'static str {
        self.name()
    }

    fn fields(&self) -> Vec<(&'static str, Value<'_>)> {
        match self {
            LogEvent::DaemonStarted { version, build } => {
                vec![
                    ("version", Value::Str(version)),
                    ("build", Value::Str(build)),
                ]
            }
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
                wait_ms,
                load_ms,
                model,
                peak_mb,
                pressure,
            } => vec![
                ("client", Value::Str(client.as_str())),
                ("id", Value::Str(id.as_str())),
                ("audio_ms", Value::Num(*audio_ms)),
                ("ms", Value::Num(*ms)),
                ("wait_ms", Value::Num(*wait_ms)),
                ("load_ms", load_ms.map_or(Value::Null, Value::Num)),
                ("model", Value::Str(model.as_str())),
                ("peak_mb", peak_mb.map_or(Value::Null, Value::Num)),
                ("pressure", Value::Str(pressure)),
            ],
            LogEvent::SelfTestDone { result, ms_per_s } => vec![
                ("result", Value::Str(result)),
                ("ms_per_s", ms_per_s.map_or(Value::Null, Value::Num)),
            ],
            LogEvent::PressureChanged { level } => vec![("pressure", Value::Str(level))],
            LogEvent::MemoryOverTarget { mb, graphics_mb }
            | LogEvent::MemoryOverLimit { mb, graphics_mb } => vec![
                ("mb", Value::Num(*mb)),
                ("graphics_mb", Value::Num(*graphics_mb)),
            ],
            LogEvent::TranscribeFailed { client, id, code } => vec![
                ("client", Value::Str(client.as_str())),
                ("id", Value::Str(id.as_str())),
                ("code", Value::Str(code.as_str())),
            ],
            LogEvent::ConfigInvalid { line } | LogEvent::WordsInvalid { line } => {
                vec![("line", line.map_or(Value::Null, |l| Value::Num(l as u64)))]
            }
            LogEvent::WorkerStarted { pid } => vec![("pid", Value::Num(u64::from(*pid)))],
            LogEvent::WorkerExited {
                cause,
                code,
                signal,
            } => vec![
                ("cause", Value::Str(cause)),
                ("code", opt_num(*code)),
                ("signal", opt_num(*signal)),
            ],
            LogEvent::ModelUnloadExtended { after_ms } => vec![("after_ms", Value::Num(*after_ms))],
            LogEvent::ModelLoaded { load_ms, sandboxed } => vec![
                ("load_ms", Value::Num(*load_ms)),
                ("sandboxed", Value::Bool(*sandboxed)),
            ],
            LogEvent::SpawnFailed { kind } => vec![("kind", Value::Str(kind))],
            LogEvent::EnteredError { reason } | LogEvent::ModelRefused { reason } => {
                vec![("reason", Value::Str(reason))]
            }
            LogEvent::LeftError
            | LogEvent::ConfigReloaded
            | LogEvent::SilenceTrimUnavailable
            | LogEvent::ClientsUnreadable
            | LogEvent::JobStopRequested => {
                vec![]
            }
            LogEvent::HistoryWriteFailed { id, kind } => {
                vec![("id", Value::Str(id.as_str())), ("kind", Value::Str(kind))]
            }
            LogEvent::HistorySkipped { id } => vec![("id", Value::Str(id.as_str()))],
            LogEvent::HistoryCleared { count } => vec![("count", Value::Num(*count as u64))],
            LogEvent::LiveFailed { reason } => vec![("reason", Value::Str(reason))],
            LogEvent::DictationFailed { id, reason } => {
                vec![
                    ("id", Value::Str(id.as_str())),
                    ("reason", Value::Str(reason)),
                ]
            }
            LogEvent::SandboxChecked { result, first } => vec![
                ("result", Value::Str(result)),
                ("first", first.map_or(Value::Null, Value::Str)),
            ],
            LogEvent::ClientsLoaded { count, skipped } => vec![
                ("count", Value::Num(*count as u64)),
                ("skipped", Value::Num(*skipped as u64)),
            ],
            LogEvent::ConnectionRefused { reason } => vec![("reason", Value::Str(reason))],
            LogEvent::Suppressed { event, count } => vec![
                ("suppressed_event", Value::Str(event)),
                ("count", Value::Num(*count)),
            ],
        }
    }
}

fn opt_num(n: Option<i32>) -> Value<'static> {
    n.and_then(|n| u64::try_from(n).ok())
        .map_or(Value::Null, Value::Num)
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
            Value::Bool(b) => out.push_str(if b { "true" } else { "false" }),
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

    /// Changes the lowest level written.
    pub fn set_level(&mut self, level: LogLevel) {
        self.level = level;
    }

    /// Changes how many files are kept and how large each may grow.
    pub fn set_limits(&mut self, max_files: u32, max_size_bytes: u64) {
        let old = self.max_files;
        self.max_files = max_files.max(1);
        self.max_size_bytes = max_size_bytes;
        for n in self.max_files..old {
            let _ = std::fs::remove_file(self.dir.join(format!("{FILE_NAME}.{n}")));
        }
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
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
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

/// Shortens a file that others append to (launchd's `stderr.log`) to about its last `keep`
/// bytes, from the start of a line, once it is over `max`. Whether it did. Programs that
/// have it open must append (`O_APPEND`), or their next write leaves a hole.
pub fn shorten(path: &Path, max: u64, keep: u64) -> io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() <= max {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(meta.len().saturating_sub(keep)))?;
    let mut last = Vec::new();
    (&mut file).take(keep).read_to_end(&mut last)?;
    let line = last.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
    file.set_len(0)?;
    file.write_all(&last[line..])?;
    Ok(true)
}

/// Opens the log for appending, never through a link (which could send log lines into
/// some other file).
fn open_log(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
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
            wait_ms: 0,
            load_ms: None,
            model: "parakeet-unified-en-0.6b".parse().expect("model"),
            peak_mb: Some(231),
            pressure: "warning",
        }
    }

    fn all_events() -> Vec<LogEvent> {
        vec![
            LogEvent::ModelUnloadExtended { after_ms: 150_000 },
            LogEvent::DaemonStarted {
                version: "0.1.0",
                build: "0123456789ab",
            },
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
            LogEvent::WordsInvalid { line: Some(3) },
            LogEvent::RequestRejected {
                status: 405,
                code: ErrorCode::MethodNotAllowed,
            },
            LogEvent::WorkerStarted { pid: 42 },
            LogEvent::WorkerExited {
                cause: "crashed",
                code: Some(70),
                signal: None,
            },
            LogEvent::WorkerExited {
                cause: "killed",
                code: None,
                signal: Some(9),
            },
            LogEvent::ModelLoaded {
                load_ms: 900,
                sandboxed: true,
            },
            LogEvent::SpawnFailed { kind: "not_found" },
            LogEvent::EnteredError {
                reason: "crash_loop",
            },
            LogEvent::LeftError,
            LogEvent::HistoryWriteFailed {
                id: id_from_parts(1, [2; 10]),
                kind: "storage_full",
            },
            LogEvent::HistorySkipped {
                id: id_from_parts(1, [3; 10]),
            },
            LogEvent::ClientsLoaded {
                count: 2,
                skipped: 1,
            },
            LogEvent::ConfigReloaded,
            LogEvent::ConnectionRefused {
                reason: "other_user",
            },
            LogEvent::Suppressed {
                event: "connection_refused",
                count: 12,
            },
            done(),
            LogEvent::SilenceTrimUnavailable,
            LogEvent::SelfTestDone {
                result: "passed",
                ms_per_s: Some(40),
            },
            LogEvent::PressureChanged { level: "warning" },
            LogEvent::MemoryOverTarget {
                mb: 900,
                graphics_mb: 700,
            },
            LogEvent::MemoryOverLimit {
                mb: 2100,
                graphics_mb: 1800,
            },
            LogEvent::ModelRefused { reason: "missing" },
            LogEvent::ClientsUnreadable,
            LogEvent::JobStopRequested,
            LogEvent::HistoryCleared { count: 3 },
            LogEvent::SandboxChecked {
                result: "leaked",
                first: Some("tcp"),
            },
            LogEvent::LiveFailed {
                reason: "no_streaming",
            },
            LogEvent::DictationFailed {
                id: crate::ids::id_from_parts(1, [0; 10]),
                reason: "busy",
            },
        ]
    }

    /// `all_events` has every kind of event: a new kind fails to compile here until it
    /// is given a number, and the test below fails until `all_events` has one.
    fn kind(e: &LogEvent) -> usize {
        match e {
            LogEvent::DaemonStarted { .. } => 0,
            LogEvent::DaemonStopping => 1,
            LogEvent::RequestRejected { .. } => 2,
            LogEvent::TranscribeDone { .. } => 3,
            LogEvent::SilenceTrimUnavailable => 4,
            LogEvent::TranscribeFailed { .. } => 5,
            LogEvent::ConfigInvalid { .. } => 6,
            LogEvent::WorkerStarted { .. } => 7,
            LogEvent::WorkerExited { .. } => 8,
            LogEvent::SelfTestDone { .. } => 9,
            LogEvent::PressureChanged { .. } => 10,
            LogEvent::MemoryOverTarget { .. } => 11,
            LogEvent::ModelLoaded { .. } => 12,
            LogEvent::SpawnFailed { .. } => 13,
            LogEvent::EnteredError { .. } => 14,
            LogEvent::LeftError => 15,
            LogEvent::ModelRefused { .. } => 16,
            LogEvent::ClientsUnreadable => 17,
            LogEvent::JobStopRequested => 18,
            LogEvent::HistoryWriteFailed { .. } => 19,
            LogEvent::HistorySkipped { .. } => 20,
            LogEvent::ClientsLoaded { .. } => 21,
            LogEvent::ConfigReloaded => 22,
            LogEvent::ConnectionRefused { .. } => 23,
            LogEvent::Suppressed { .. } => 24,
            LogEvent::HistoryCleared { .. } => 25,
            LogEvent::SandboxChecked { .. } => 26,
            LogEvent::DictationFailed { .. } => 27,
            LogEvent::ModelUnloadExtended { .. } => 28,
            LogEvent::LiveFailed { .. } => 29,
            LogEvent::MemoryOverLimit { .. } => 30,
            LogEvent::WordsInvalid { .. } => 31,
        }
    }

    #[test]
    fn all_events_has_every_kind() {
        let mut seen: Vec<usize> = all_events().iter().map(kind).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen, (0..32).collect::<Vec<_>>());
    }

    #[test]
    fn log_setters_apply() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut w = LogWriter::open(dir.path(), 5, 1_000_000, LogLevel::Info).expect("open");
        w.write(LogLevel::Debug, &LogEvent::LeftError)
            .expect("write");
        w.set_level(LogLevel::Debug);
        w.write(LogLevel::Debug, &LogEvent::ConfigReloaded)
            .expect("write");
        let text = std::fs::read_to_string(dir.path().join("utter.log")).expect("read");
        assert!(!text.contains("left_error"), "{text}");
        assert!(text.contains("config_reloaded"), "{text}");
        w.set_limits(2, 200);
        for _ in 0..20 {
            w.write(LogLevel::Info, &done()).expect("write");
        }
        let count = std::fs::read_dir(dir.path()).expect("dir").count();
        assert_eq!(count, 2, "files after lowering limits");
    }

    #[test]
    fn format_line_exact() {
        let line = format_line(fixed_time(), LogLevel::Info, &done());
        assert_eq!(
            line,
            format!(
                "{{\"ts\":\"2026-11-28T23:10:00.123Z\",\"level\":\"info\",\"event\":\"transcribe_done\",\
                 \"client\":\"switchboard\",\"id\":\"{}\",\"audio_ms\":14230,\"ms\":812,\
                 \"wait_ms\":0,\"load_ms\":null,\"model\":\"parakeet-unified-en-0.6b\",\"peak_mb\":231,\"pressure\":\"warning\"}}",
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
    fn no_event_field_reuses_a_line_key() {
        for event in all_events() {
            for (key, _) in event.fields() {
                assert!(
                    !matches!(key, "ts" | "level" | "event"),
                    "{} has a field {key}, which hides the line's own",
                    event.name()
                );
            }
        }
        let line = format_line(
            fixed_time(),
            LogLevel::Info,
            &LogEvent::PressureChanged { level: "warning" },
        );
        assert!(
            line.ends_with(
                "\"level\":\"info\",\"event\":\"pressure_changed\",\"pressure\":\"warning\"}"
            ),
            "{line}"
        );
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
    fn a_long_error_file_keeps_its_last_whole_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("stderr.log");
        let text: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, &text).expect("write");
        // launchd's descriptor, open all along.
        let mut open = OpenOptions::new().append(true).open(&path).expect("open");
        assert!(!shorten(&path, text.len() as u64, 100).expect("not over"));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);

        assert!(shorten(&path, 1000, 100).expect("shorten"));
        open.write_all(b"after\n").expect("write");
        let now = std::fs::read_to_string(&path).expect("read");
        assert!(now.starts_with("line 9"), "a whole line: {now:?}");
        assert!(now.ends_with("line 999\nafter\n"), "{now:?}");
        assert!(now.len() <= 106);

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).expect("link");
        assert!(shorten(&link, 1, 1).is_err(), "never through a link");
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

    #[test]
    fn log_file_link_is_not_followed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "keep me").expect("victim");
        let logs = dir.path().join("logs");
        std::fs::create_dir(&logs).expect("logs");
        std::os::unix::fs::symlink(&victim, logs.join("utter.log")).expect("symlink");
        if let Ok(mut w) = LogWriter::open(&logs, 2, 1_000_000, LogLevel::Debug) {
            let _ = w.write(LogLevel::Info, &LogEvent::DaemonStopping);
        }
        assert_eq!(std::fs::read_to_string(&victim).expect("read"), "keep me");
    }
}
