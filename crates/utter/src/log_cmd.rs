//! `utter log [--tail N] [-f] [--json]`: reads `logs/utter.log` (spec 10). Lines that
//! are not JSON (a half-written line after a failed write) are skipped.

use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use utter_core::paths::UtterHome;

use crate::cmd::{CmdError, Out, printable};

/// How far back each file is read for `--tail` (lines are short; this holds thousands).
const TAIL_BYTES: u64 = 4 << 20;
/// How often `-f` looks for new lines.
const FOLLOW_EVERY: Duration = Duration::from_millis(250);

pub(crate) fn log_file(home: &UtterHome, n: u32) -> PathBuf {
    let dir = home.logs_dir();
    if n == 0 {
        dir.join("utter.log")
    } else {
        dir.join(format!("utter.log.{n}"))
    }
}

fn open(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
}

/// The last whole lines of one file (at most `TAIL_BYTES` back).
pub(crate) fn last_lines(path: &Path) -> Vec<String> {
    let Ok(mut file) = open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(TAIL_BYTES).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // probably cut in the middle
    }
    lines
}

/// Appends what `file` has past `pos` to `partial` and moves `pos` along.
fn read_new(file: &mut std::fs::File, pos: &mut u64, partial: &mut String) {
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(*pos)).is_ok() && file.read_to_end(&mut bytes).is_ok() {
        *pos += bytes.len() as u64;
        partial.push_str(&String::from_utf8_lossy(&bytes));
    }
}

/// One line for people: time, level, event, then the other fields as `key=value`.
fn pretty(line: &str) -> Option<String> {
    let Value::Object(map) = serde_json::from_str::<Value>(line).ok()? else {
        return None;
    };
    let field = |k: &str| printable(map.get(k).and_then(Value::as_str).unwrap_or("?"));
    let mut out = format!(
        "{} {:<5} {}",
        field("ts").replace('T', " "),
        field("level"),
        field("event")
    );
    for (k, v) in &map {
        if matches!(k.as_str(), "ts" | "level" | "event") {
            continue;
        }
        let k = printable(k);
        match v {
            Value::String(s) => out.push_str(&format!(" {k}={}", printable(s))),
            other => out.push_str(&format!(" {k}={}", printable(&other.to_string()))),
        }
    }
    Some(out)
}

fn show(line: &str, json: bool, io: &mut Out<'_>) -> Result<(), CmdError> {
    if json {
        if serde_json::from_str::<Value>(line).is_ok_and(|v| v.is_object()) {
            writeln!(io.out, "{}", printable(line))?;
        }
    } else if let Some(p) = pretty(line) {
        writeln!(io.out, "{p}")?;
    }
    Ok(())
}

/// The last `tail` log lines, oldest first, across rotated files.
fn tail_lines(home: &UtterHome, tail: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for n in 0..10 {
        let mut older: Vec<String> = last_lines(&log_file(home, n))
            .into_iter()
            .filter(|l| serde_json::from_str::<Value>(l).is_ok_and(|v| v.is_object()))
            .collect();
        older.append(&mut lines);
        lines = older;
        if lines.len() >= tail || !log_file(home, n + 1).exists() {
            break;
        }
    }
    let skip = lines.len().saturating_sub(tail);
    lines.split_off(skip)
}

/// `utter log [--tail N] [--json]`, and with `follow`, keeps printing new lines until
/// `stop` says so (Ctrl-C in the CLI).
pub fn log(
    home: &UtterHome,
    tail: usize,
    follow: bool,
    json: bool,
    io: &mut Out<'_>,
    stop: &dyn Fn() -> bool,
) -> Result<(), CmdError> {
    let path = log_file(home, 0);
    if !follow && !path.exists() {
        return Err(CmdError(format!(
            "no log yet at {}; utter writes it once it has run",
            path.display()
        )));
    }
    for line in tail_lines(home, tail) {
        show(&line, json, io)?;
    }
    if !follow {
        return Ok(());
    }
    io.out.flush()?;
    // Follow from the current end. The open file is read to its end before switching to
    // a new `utter.log` (rotation), so lines written just before a rotation are shown.
    let mut current = open(&path).ok().and_then(|f| {
        let m = f.metadata().ok()?;
        Some((f, m.ino(), m.len()))
    });
    let mut partial = String::new();
    while !stop() {
        std::thread::sleep(FOLLOW_EVERY);
        if let Some((file, _, pos)) = current.as_mut() {
            read_new(file, pos, &mut partial);
        }
        if let Ok(file) = open(&path)
            && let Ok(meta) = file.metadata()
        {
            match current.as_mut() {
                Some((_, ino, pos)) if *ino == meta.ino() => {
                    if meta.len() < *pos {
                        *pos = 0; // emptied in place
                    }
                }
                _ => {
                    if !partial.is_empty() {
                        partial.push('\n'); // the old file's unfinished last line
                    }
                    let mut new = (file, meta.ino(), 0);
                    read_new(&mut new.0, &mut new.2, &mut partial);
                    current = Some(new);
                }
            }
        }
        while let Some(end) = partial.find('\n') {
            let line: String = partial.drain(..=end).collect();
            show(line.trim_end(), json, io)?;
        }
        io.out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn home() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        home.ensure().expect("home");
        (dir, home)
    }

    fn line(n: u32) -> String {
        format!(
            "{{\"ts\":\"2026-12-06T10:00:{n:02}.000Z\",\"level\":\"info\",\"event\":\"e{n}\",\"ms\":{n}}}\n"
        )
    }

    fn run(f: impl FnOnce(&mut Out<'_>) -> Result<(), CmdError>) -> String {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        f(&mut Out {
            out: &mut out,
            err: &mut err,
        })
        .expect("log");
        String::from_utf8(out).expect("utf8")
    }

    #[test]
    fn tail_reads_across_rotation_and_skips_broken_lines() {
        let (_d, home) = home();
        std::fs::write(log_file(&home, 1), [line(1), line(2)].concat()).expect("old");
        std::fs::write(
            log_file(&home, 0),
            [line(3), "{\"ts\":\"half".into(), "\n".into(), line(4)].concat(),
        )
        .expect("new");
        let out = run(|io| log(&home, 3, false, false, io, &|| true));
        let events: Vec<&str> = out
            .lines()
            .map(|l| l.split_whitespace().nth(3).unwrap_or(""))
            .collect();
        assert_eq!(events, ["e2", "e3", "e4"], "{out}");
        assert!(
            out.lines()
                .next()
                .is_some_and(|l| l.starts_with("2026-12-06 10:00:02.000Z info  e2 ms=2")),
            "{out}"
        );
        let raw = run(|io| log(&home, 1, false, true, io, &|| true));
        assert_eq!(raw, line(4));
    }

    #[test]
    fn log_lines_cannot_drive_the_terminal() {
        let (_d, home) = home();
        std::fs::write(
            log_file(&home, 0),
            "{\"ts\":\"t\",\"level\":\"info\",\"event\":\"e\\u001b[2J\",\"k\\u202e\":\"v\u{9b}\"}\n",
        )
        .expect("log");
        let out = run(|io| log(&home, 5, false, false, io, &|| true));
        assert!(
            !out.contains('\u{1b}') && !out.contains('\u{202e}') && !out.contains('\u{9b}'),
            "{out:?}"
        );
        let raw = run(|io| log(&home, 5, false, true, io, &|| true));
        assert!(!raw.contains('\u{9b}'), "{raw:?}");
    }

    #[test]
    fn follow_prints_new_lines_and_survives_rotation() {
        let (_d, home) = home();
        let path = log_file(&home, 0);
        std::fs::write(&path, line(1)).expect("log");
        let ticks = Arc::new(AtomicUsize::new(0));
        let t = ticks.clone();
        let writer_home = home.clone();
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            std::thread::sleep(Duration::from_millis(400));
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(log_file(&writer_home, 0))
                .expect("append");
            // A line, then at once a rotation: the line is in the old file only.
            f.write_all(line(2).as_bytes()).expect("write");
            std::fs::rename(log_file(&writer_home, 0), log_file(&writer_home, 1)).expect("rotate");
            std::fs::write(log_file(&writer_home, 0), line(3)).expect("new file");
        });
        let out = run(|io| {
            log(&home, 10, true, false, io, &|| {
                t.fetch_add(1, Ordering::SeqCst) > 8
            })
        });
        writer.join().expect("writer");
        let events: Vec<&str> = out
            .lines()
            .map(|l| l.split_whitespace().nth(3).unwrap_or(""))
            .collect();
        assert_eq!(events, ["e1", "e2", "e3"], "{out}");
    }
}
