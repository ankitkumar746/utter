//! The log thread: one thread owns the [`LogWriter`], so nothing on the async runtime
//! ever waits for the disk. Sending never blocks; when the queue is full the event is
//! dropped. Refused connections and 401s are throttled, so a misbehaving client cannot
//! push real history out of the rotated files.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use utter_core::logfile::{ErrorCode, LogEvent, LogLevel, LogWriter};

/// Queue length before events are dropped.
pub const QUEUE: usize = 1024;
/// At most one throttled line per kind in this window.
pub const THROTTLE: Duration = Duration::from_secs(10);

enum Msg {
    Event(LogLevel, LogEvent),
    SetLevel(LogLevel),
    SetLimits(u32, u64),
    Flush(mpsc::Sender<()>),
}

/// A handle to the log thread. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Logger {
    tx: mpsc::SyncSender<Msg>,
}

impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Msg")
    }
}

impl Logger {
    /// Starts the log thread with the production queue and throttle window.
    pub fn start(writer: LogWriter) -> Logger {
        Logger::start_with(writer, QUEUE, THROTTLE)
    }

    /// Starts the log thread with a chosen queue length and throttle window.
    pub fn start_with(writer: LogWriter, queue: usize, throttle: Duration) -> Logger {
        let (tx, rx) = mpsc::sync_channel(queue);
        std::thread::Builder::new()
            .name("utter-log".into())
            .spawn(move || run(writer, rx, throttle))
            .map(|_| ())
            .unwrap_or_else(|_| eprintln!("utter: cannot start the log thread"));
        Logger { tx }
    }

    /// Queues an event. Never blocks; a full queue drops it.
    pub fn log(&self, level: LogLevel, event: LogEvent) {
        let _ = self.tx.try_send(Msg::Event(level, event));
    }

    /// Changes the lowest level written.
    pub fn set_level(&self, level: LogLevel) {
        let _ = self.tx.try_send(Msg::SetLevel(level));
    }

    /// Changes the rotation limits.
    pub fn set_limits(&self, max_files: u32, max_size_bytes: u64) {
        let _ = self.tx.try_send(Msg::SetLimits(max_files, max_size_bytes));
    }

    /// Waits until everything queued before this call is written. Blocking: call it from
    /// a plain thread or `spawn_blocking`.
    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Msg::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

/// Events that are throttled, by kind.
fn throttle_key(event: &LogEvent) -> Option<&'static str> {
    match event {
        LogEvent::ConnectionRefused { .. } => Some("connection_refused"),
        LogEvent::SilenceTrimUnavailable => Some("silence_trim_unavailable"),
        // Checked every 2 s while the folder stays unreadable.
        LogEvent::ClientsUnreadable => Some("clients_unreadable"),
        LogEvent::RequestRejected {
            code: ErrorCode::Unauthorized,
            ..
        } => Some("request_rejected"),
        // These can come before any token check, so anyone who can connect could
        // otherwise fill the log with them.
        LogEvent::RequestRejected {
            code: ErrorCode::NotFound | ErrorCode::MethodNotAllowed,
            ..
        } => Some("request_rejected_route"),
        LogEvent::RequestRejected {
            code: ErrorCode::NotReady,
            ..
        } => Some("request_rejected_not_ready"),
        _ => None,
    }
}

struct Window {
    since: Instant,
    left_out: u64,
}

fn run(mut writer: LogWriter, rx: mpsc::Receiver<Msg>, throttle: Duration) {
    let mut windows: HashMap<&'static str, Window> = HashMap::new();
    for msg in rx {
        match msg {
            Msg::Event(level, event) => {
                if let Some(key) = throttle_key(&event) {
                    let now = Instant::now();
                    match windows.get_mut(key) {
                        Some(w) if now.duration_since(w.since) < throttle => {
                            w.left_out += 1;
                            continue;
                        }
                        Some(w) => {
                            if w.left_out > 0 {
                                let _ = writer.write(
                                    level,
                                    &LogEvent::Suppressed {
                                        event: key,
                                        count: w.left_out,
                                    },
                                );
                            }
                            w.since = now;
                            w.left_out = 0;
                        }
                        None => {
                            windows.insert(
                                key,
                                Window {
                                    since: now,
                                    left_out: 0,
                                },
                            );
                        }
                    }
                }
                // A failed write has nowhere to be reported; the writer starts the next
                // line cleanly.
                let _ = writer.write(level, &event);
            }
            Msg::SetLevel(level) => writer.set_level(level),
            Msg::SetLimits(files, bytes) => writer.set_limits(files, bytes),
            Msg::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("utter.log")).unwrap_or_default()
    }

    fn writer(dir: &std::path::Path) -> LogWriter {
        LogWriter::open(dir, 5, 5_000_000, LogLevel::Info).expect("open")
    }

    #[test]
    fn logger_writes_and_flushes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = Logger::start(writer(dir.path()));
        log.log(LogLevel::Info, LogEvent::ConfigReloaded);
        log.flush();
        assert!(read(dir.path()).contains("config_reloaded"));
    }

    #[test]
    fn logger_set_level_applies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = Logger::start(writer(dir.path()));
        log.set_level(LogLevel::Debug);
        log.log(LogLevel::Debug, LogEvent::LeftError);
        log.flush();
        assert!(read(dir.path()).contains("left_error"));
    }

    #[test]
    fn logger_throttles_refusals() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = Logger::start_with(writer(dir.path()), QUEUE, Duration::from_millis(300));
        let refused = || LogEvent::ConnectionRefused {
            reason: "other_user",
        };
        let unauthorized = || LogEvent::RequestRejected {
            status: 401,
            code: ErrorCode::Unauthorized,
        };
        for _ in 0..5 {
            log.log(LogLevel::Warn, refused());
            log.log(LogLevel::Warn, unauthorized());
            log.log(LogLevel::Warn, LogEvent::ClientsUnreadable);
        }
        log.log(
            LogLevel::Info,
            LogEvent::RequestRejected {
                status: 429,
                code: ErrorCode::Busy,
            },
        );
        log.log(
            LogLevel::Info,
            LogEvent::RequestRejected {
                status: 429,
                code: ErrorCode::Busy,
            },
        );
        log.flush();
        let text = read(dir.path());
        assert_eq!(text.matches("connection_refused").count(), 1, "{text}");
        assert_eq!(
            text.matches("\"event\":\"clients_unreadable\"").count(),
            1,
            "its own event and throttle: {text}"
        );
        assert_eq!(text.matches("\"status\":401").count(), 1, "{text}");
        assert_eq!(
            text.matches("\"status\":429").count(),
            2,
            "429s (after the token check) are not throttled: {text}"
        );
        std::thread::sleep(Duration::from_millis(350));
        log.log(LogLevel::Warn, refused());
        log.flush();
        let text = read(dir.path());
        assert!(
            text.contains("\"suppressed_event\":\"connection_refused\",\"count\":4"),
            "{text}"
        );
        assert_eq!(
            text.matches("\"event\":\"connection_refused\"").count(),
            2,
            "{text}"
        );
    }

    #[test]
    fn logger_never_blocks_when_full() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = Logger::start_with(writer(dir.path()), 4, THROTTLE);
        let started = Instant::now();
        for _ in 0..20_000 {
            log.log(LogLevel::Info, LogEvent::ConfigReloaded);
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        log.flush();
        assert!(read(dir.path()).contains("config_reloaded"));
    }
}
