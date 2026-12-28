//! `utter history list [--json] | clear [--yes]`: the last recordings utter kept
//! (`keep_recordings`), read from `~/.utter/history/`.

use std::io::BufRead;

use serde_json::Value;
use utter_core::paths::UtterHome;
use utter_daemon::history;

use crate::cmd::{CmdError, Out, printable};

/// The longest text shown per entry in `list`.
const SHOWN_CHARS: usize = 70;

/// `utter history list [--json]`, oldest first.
pub fn list(home: &UtterHome, io: &mut Out<'_>, json: bool) -> Result<(), CmdError> {
    let dir = home.history_dir();
    let ids = history::list(&dir)?;
    let mut entries = Vec::new();
    for id in ids {
        let path = dir.join(format!("{id}.json"));
        // Entries are small; a broken or huge one is skipped rather than read whole.
        let Ok(bytes) = utter_core::statefile::read_capped(&path, 1 << 20) else {
            continue;
        };
        let Ok(mut v @ Value::Object(_)) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let wav = dir.join(format!("{id}.wav"));
        v["wav"] = if wav.exists() {
            serde_json::json!(wav)
        } else {
            Value::Null
        };
        entries.push(v);
    }
    if json {
        writeln!(io.out, "{}", serde_json::json!({ "history": entries }))?;
        return Ok(());
    }
    if entries.is_empty() {
        writeln!(
            io.out,
            "No recordings kept. utter keeps the last `keep_recordings` (see `utter config get keep_recordings`)."
        )?;
        return Ok(());
    }
    for e in &entries {
        let text = printable(e["text"].as_str().or(e["raw"].as_str()).unwrap_or(""));
        let shown: String = text.chars().take(SHOWN_CHARS).collect();
        let more = if text.chars().count() > SHOWN_CHARS {
            "…"
        } else {
            ""
        };
        writeln!(
            io.out,
            "{}  {}  {:<10} {:>5.1} s  \"{shown}{more}\"",
            printable(e["id"].as_str().unwrap_or("?")),
            printable(&e["time"].as_str().unwrap_or("?").replace('T', " ")),
            printable(e["client"].as_str().unwrap_or("?")),
            e["audio_ms"].as_u64().unwrap_or(0) as f64 / 1000.0,
        )?;
    }
    writeln!(io.out, "\nFolder: {}", dir.display())?;
    Ok(())
}

/// `utter history clear [--yes]`: asks first unless `yes`; without a terminal, `--yes`
/// is needed.
pub fn clear(
    home: &UtterHome,
    yes: bool,
    interactive: bool,
    input: &mut dyn BufRead,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    let dir = home.history_dir();
    let count = history::list(&dir)?.len();
    if count == 0 {
        writeln!(io.out, "No recordings to delete.")?;
        return Ok(());
    }
    if !yes {
        if !interactive {
            return Err(CmdError(format!(
                "this deletes {count} recordings and their text; add --yes to confirm"
            )));
        }
        write!(
            io.err,
            "Delete {count} recordings and their text from {}? [y/N] ",
            dir.display()
        )?;
        io.err.flush()?;
        let mut answer = String::new();
        input.read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            writeln!(io.out, "Nothing deleted.")?;
            return Ok(());
        }
    }
    let deleted = history::clear(&dir).map_err(|e| CmdError(format!("{}: {e}", dir.display())))?;
    writeln!(io.out, "Deleted {deleted} recordings.")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_with(n: usize) -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        home.ensure().expect("home");
        let hist = home.history_dir();
        std::fs::create_dir_all(&hist).expect("history");
        for i in 0..n {
            let id = utter_core::ids::id_from_parts(1_000 + i as u64, [i as u8; 10]);
            let entry = serde_json::json!({
                "schema": 2, "source": "dictation", "id": id.to_string(),
                "time": "2026-12-06T10:00:00Z", "client": "utter", "raw": format!("hello {i}\u{1b}[31m red\u{202e}x"),
                "audio_ms": 3200,
            });
            std::fs::write(hist.join(format!("{id}.json")), entry.to_string()).expect("json");
            std::fs::write(hist.join(format!("{id}.wav")), b"RIFF").expect("wav");
        }
        (dir, home)
    }

    fn run(
        f: impl FnOnce(&mut Out<'_>) -> Result<(), CmdError>,
    ) -> (String, String, Result<(), CmdError>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = f(&mut Out {
            out: &mut out,
            err: &mut err,
        });
        (
            String::from_utf8(out).expect("utf8"),
            String::from_utf8(err).expect("utf8"),
            r,
        )
    }

    #[test]
    fn list_shows_the_corrected_text_where_there_is_one() {
        let (_d, home) = home_with(2);
        let id = utter_core::ids::id_from_parts(1_001, [1; 10]);
        let file = home.history_dir().join(format!("{id}.json"));
        let text = std::fs::read_to_string(&file).expect("read");
        std::fs::write(&file, text.replacen('{', "{\"text\":\"corrected\",", 1)).expect("write");
        let (out, _, r) = run(|io| list(&home, io, false));
        r.expect("list");
        assert!(
            out.contains("\"hello 0") && out.contains("\"corrected\""),
            "{out}"
        );
        assert!(!out.contains("hello 1"), "{out}");
    }

    #[test]
    fn list_shows_entries_without_terminal_escapes() {
        let (_d, home) = home_with(2);
        let (out, _, r) = run(|io| list(&home, io, false));
        r.expect("list");
        assert!(out.contains("2026-12-06 10:00:00Z  utter"), "{out}");
        assert!(out.contains("3.2 s  \"hello 0[31m redx\""), "{out}");
        assert!(!out.contains('\u{1b}') && !out.contains('\u{202e}'));
        let (out, _, _) = run(|io| list(&home, io, true));
        let v: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["history"].as_array().expect("array").len(), 2);
        assert!(
            v["history"][1]["wav"]
                .as_str()
                .is_some_and(|p| p.ends_with(".wav"))
        );
    }

    #[test]
    fn clear_asks_and_needs_yes_without_a_terminal() {
        let (_d, home) = home_with(2);
        let (_, _, r) = run(|io| clear(&home, false, false, &mut std::io::empty(), io));
        assert!(r.is_err_and(|e| e.0.contains("--yes")));
        let mut no = std::io::Cursor::new(b"n\n".to_vec());
        let (out, _, _) = run(|io| clear(&home, false, true, &mut no, io));
        assert!(out.contains("Nothing deleted"));
        assert_eq!(history::list(&home.history_dir()).expect("list").len(), 2);
        let mut y = std::io::Cursor::new(b"y\n".to_vec());
        let (out, err, r) = run(|io| clear(&home, false, true, &mut y, io));
        r.expect("clear");
        assert!(err.contains("Delete 2 recordings"), "{err}");
        assert!(out.contains("Deleted 2 recordings"), "{out}");
        assert!(history::list(&home.history_dir()).expect("list").is_empty());
    }
}
