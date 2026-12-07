//! Commands that talk to the running utter: `utter status` and `utter transcribe`.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use utter_core::models::Entry;
use utter_core::paths::UtterHome;

use crate::client::{Client, ClientError, QUICK};
use crate::cmd::{CmdError, Out};

/// The largest audio file utter accepts (the contract's 10 MB).
const MAX_AUDIO_BYTES: u64 = 10_485_760;
/// Longest wait for a transcription: well over utter's own job limit for 5 minutes.
const TRANSCRIBE_WAIT: Duration = Duration::from_secs(15 * 60);

const NO_TOKEN: &str =
    "this command needs utter's own client token; create it with `utter clients add cli`";

/// `utter status [--json]`.
pub fn status(
    home: &UtterHome,
    client: &Client,
    list: &[Entry],
    io: &mut Out<'_>,
    json: bool,
) -> Result<(), CmdError> {
    let why_health = if client.has_token() {
        let reply = client.get("/v1/status", QUICK)?;
        match reply.status {
            200 if reply.body.is_object() => {
                let body = reply.body;
                if json {
                    let mut with_socket = body.clone();
                    with_socket["socket"] = json!(home.socket());
                    writeln!(io.out, "{with_socket}")?;
                } else {
                    print_status(home, list, &body, io)?;
                }
                build_note(&body, io)?;
                return Ok(());
            }
            401 => "utter does not accept the `cli` token yet. If you just added it, wait 2 seconds; otherwise run `utter clients rotate cli`.".to_owned(),
            other => format!("utter answered {other} for its details, so this is only its health."),
        }
    } else {
        format!("For details, {NO_TOKEN}.")
    };
    let health = client.get("/v1/health", QUICK)?;
    if json {
        writeln!(io.out, "{}", health.body)?;
    } else {
        writeln!(io.out, "utter is running: {}", state_line(&health.body))?;
    }
    writeln!(io.err, "{why_health}")?;
    build_note(&health.body, io)?;
    Ok(())
}

/// A note when the running utter is another version or build than this command.
fn build_note(body: &Value, io: &mut Out<'_>) -> Result<(), CmdError> {
    let (Some(version), Some(build)) = (body["version"].as_str(), body["build"].as_str()) else {
        return Ok(());
    };
    if version != utter_core::VERSION || build != utter_core::BUILD_ID {
        writeln!(
            io.err,
            "Note: the running utter is {} (build {}); this command is {} (build {}). Run `utter restart` to use the new one.",
            crate::cmd::printable(version),
            crate::cmd::printable(build),
            utter_core::VERSION,
            utter_core::BUILD_ID
        )?;
    }
    Ok(())
}

fn state_line(health: &Value) -> String {
    let state = crate::cmd::printable(health["state"].as_str().unwrap_or("unknown"));
    match health["detail"].as_str() {
        Some(detail) => format!("{state} ({})", crate::cmd::printable(detail)),
        None => state,
    }
}

fn print_status(
    home: &UtterHome,
    list: &[Entry],
    s: &Value,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    let w = &mut *io.out;
    writeln!(
        w,
        "utter {} (build {}): {}",
        s["version"].as_str().unwrap_or("?"),
        s["build"].as_str().unwrap_or("?"),
        s["state"].as_str().unwrap_or("unknown")
    )?;
    if let Some(detail) = s["detail"].as_str() {
        writeln!(w, "  problem    {}", crate::cmd::printable(detail))?;
    }
    let model = &s["model"];
    let loaded = model["loaded"].as_bool() == Some(true);
    match model["id"].as_str() {
        Some(id) => {
            let when = match (loaded, s["unload_in_s"].as_u64()) {
                (true, Some(secs)) => format!("loaded (unloads in {})", minutes(secs)),
                (true, None) => "loaded".to_owned(),
                (false, _) => "not loaded (loads on the next request)".to_owned(),
            };
            writeln!(w, "  model      {id}, {when}")?;
        }
        None => writeln!(w, "  model      none chosen")?,
    }
    writeln!(
        w,
        "  busy       {}",
        if s["busy"] == true { "yes" } else { "no" }
    )?;
    let m = &s["memory"];
    let worker = m["worker_mb"].as_u64();
    let graphics = model["id"]
        .as_str()
        .filter(|_| loaded)
        .and_then(|id| list.iter().find(|e| e.id == id))
        .map(|e| e.graphics_mb);
    let mut memory = Vec::new();
    match (worker, graphics) {
        (Some(wk), Some(gr)) if gr > 0 => memory.push(format!(
            "about {} MB for the model: worker {wk} MB + graphics about {gr} MB (estimate)",
            u64::from(gr) + wk
        )),
        (Some(wk), _) => memory.push(format!("worker {wk} MB")),
        (None, _) => memory.push("no worker running".to_owned()),
    }
    if let Some(d) = m["daemon_mb"].as_u64() {
        memory.push(format!("daemon {d} MB"));
    }
    if let Some(p) = m["pressure"].as_str() {
        memory.push(format!("macOS memory pressure {p}"));
    }
    writeln!(w, "  memory     {}", memory.join("; "))?;
    let speed = &s["speed"];
    if let Some(ms) = speed["ms_per_s"].as_u64() {
        let source = match speed["samples"].as_u64() {
            Some(0) | None => "from the self-test".to_owned(),
            Some(n) => format!("over the last {n} jobs"),
        };
        writeln!(w, "  speed      {ms} ms per second of audio, {source}")?;
    }
    if let Some(job) = s["last_job"].as_object() {
        writeln!(
            w,
            "  last job   {:.1} s of audio in {:.1} s, {} ago",
            job["audio_ms"].as_u64().unwrap_or(0) as f64 / 1000.0,
            job["ms"].as_u64().unwrap_or(0) as f64 / 1000.0,
            minutes(job["age_s"].as_u64().unwrap_or(0))
        )?;
    }
    writeln!(w, "  socket     {}", home.socket().display())?;
    Ok(())
}

fn minutes(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

/// Options of `utter transcribe`.
#[derive(Debug, Default)]
pub struct TranscribeOpts {
    /// `--lang`.
    pub lang: Option<String>,
    /// `--no-trim`.
    pub no_trim: bool,
    /// `--no-keep`.
    pub no_keep: bool,
    /// `--json`.
    pub json: bool,
}

/// `utter transcribe <file.wav>`.
pub fn transcribe(
    client: &Client,
    file: &Path,
    opts: &TranscribeOpts,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    if !client.has_token() {
        return Err(CmdError(format!("{NO_TOKEN}.")));
    }
    let at = |e: std::io::Error| CmdError(format!("{}: {e}", file.display()));
    let opened = std::fs::File::open(file).map_err(at)?;
    let meta = opened.metadata().map_err(at)?;
    if !meta.is_file() {
        return Err(CmdError(format!(
            "{} is not a file; give a WAV file",
            file.display()
        )));
    }
    let size = meta.len();
    if size > MAX_AUDIO_BYTES {
        return Err(CmdError(format!(
            "{} is {} MB; utter takes at most 10 MB (5 minutes of 16 kHz mono audio)",
            file.display(),
            size.div_ceil(1_000_000)
        )));
    }
    let mut wav = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(opened, MAX_AUDIO_BYTES + 1),
        &mut wav,
    )
    .map_err(at)?;
    if wav.len() as u64 > MAX_AUDIO_BYTES {
        return Err(CmdError(format!(
            "{} grew past 10 MB while being read",
            file.display()
        )));
    }
    let mut options = json!({});
    if let Some(lang) = &opts.lang {
        options["lang"] = json!(lang);
    }
    if opts.no_trim {
        options["trim_silence"] = json!(false);
    }
    if opts.no_keep {
        options["keep"] = json!(false);
    }
    let reply = match client.transcribe(&wav, &options, TRANSCRIBE_WAIT) {
        Err(ClientError::TimedOut) => {
            return Err(CmdError(
                "no answer after 15 minutes; see `utter status` and `utter log`".into(),
            ));
        }
        other => other?,
    };
    if reply.status == 200 {
        let Some(text) = reply.body["text"].as_str() else {
            return Err(CmdError(
                "utter's reply had no text; see `utter log`".into(),
            ));
        };
        if opts.json {
            writeln!(io.out, "{}", reply.body)?;
        } else {
            writeln!(io.out, "{}", crate::cmd::printable(text))?;
        }
        return Ok(());
    }
    let code = reply.body["error"].as_str().unwrap_or("");
    let message = reply.body["message"].as_str().unwrap_or("no message");
    if opts.json {
        writeln!(io.out, "{}", reply.body)?;
    }
    Err(CmdError(match code {
        "bad_format" => format!(
            "{message}. utter needs WAV, 16 kHz, mono, 16-bit; convert with: afconvert -f WAVE -d LEI16@16000 -c 1 <input> <output.wav>"
        ),
        "busy" => format!(
            "utter is busy with another recording; try again in {} s",
            reply.retry_after.unwrap_or(1)
        ),
        "unauthorized" => {
            "utter does not accept the `cli` token; run `utter clients rotate cli`".into()
        }
        "not_ready" => format!("utter is not ready: {message}; see `utter status`"),
        "timeout" => format!("{message}; the recording took longer than utter allows"),
        "internal" => format!("{message}; see `utter log`"),
        _ => format!("{message} ({}, {code})", reply.status),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{fake_utter, json_reply};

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

    fn status_body(build: &str) -> Value {
        json!({
            "state": "ready", "version": utter_core::VERSION, "build": build,
            "model": {"id": "parakeet-unified-en-0.6b-Q8_0", "loaded": true},
            "busy": false, "unload_in_s": 250,
            "memory": {"daemon_mb": 12, "worker_mb": 190, "pressure": "normal"},
            "speed": {"ms_per_s": 57, "samples": 0},
            "last_job": {"audio_ms": 62155, "ms": 1608, "age_s": 200},
        })
    }

    #[test]
    fn status_shows_state_model_memory_and_speed() {
        let f = fake_utter(|_| json_reply(200, &status_body(utter_core::BUILD_ID)));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (out, err, r) = run(|io| status(&home, &c, utter_core::models::LIST, io, false));
        r.expect("status");
        assert!(out.contains(": ready"), "{out}");
        assert!(
            out.contains("parakeet-unified-en-0.6b-Q8_0, loaded (unloads in 4 min)"),
            "{out}"
        );
        assert!(
            out.contains("about 930 MB for the model: worker 190 MB + graphics about 740 MB"),
            "{out}"
        );
        assert!(
            out.contains("57 ms per second of audio, from the self-test"),
            "{out}"
        );
        assert!(out.contains("62.2 s of audio in 1.6 s, 3 min ago"), "{out}");
        assert!(err.is_empty(), "{err}");
    }

    #[test]
    fn status_warns_about_another_build() {
        let f = fake_utter(|_| json_reply(200, &status_body("0123456789ab")));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (_, err, r) = run(|io| status(&home, &c, utter_core::models::LIST, io, false));
        r.expect("status");
        assert!(
            err.contains("build 0123456789ab") && err.contains("utter restart"),
            "{err}"
        );
    }

    #[test]
    fn status_falls_back_to_health_and_still_checks_the_build() {
        let f = fake_utter(|req| {
            if req.starts_with("GET /v1/status") {
                json_reply(404, &json!({"error": "not_found"}))
            } else {
                json_reply(
                    200,
                    &json!({"state": "ready", "version": "0.0.9", "build": "old"}),
                )
            }
        });
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (out, err, r) = run(|io| status(&home, &c, &[], io, false));
        r.expect("status");
        assert!(out.contains("utter is running: ready"), "{out}");
        assert!(
            err.contains("build old") && err.contains("utter restart"),
            "{err}"
        );
    }

    #[test]
    fn status_with_a_refused_token_says_to_wait_or_rotate() {
        let f = fake_utter(|req| {
            if req.starts_with("GET /v1/status") {
                json_reply(401, &json!({"error": "unauthorized"}))
            } else {
                json_reply(200, &json!({"state": "ready"}))
            }
        });
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (_, err, r) = run(|io| status(&home, &c, &[], io, false));
        r.expect("status");
        assert!(
            err.contains("wait 2 seconds") && err.contains("utter clients rotate cli"),
            "{err}"
        );
    }

    #[test]
    fn status_without_a_token_shows_health_and_how_to_get_one() {
        let f = fake_utter(|req| {
            assert!(req.starts_with("GET /v1/health"), "{req}");
            json_reply(200, &json!({"state": "error", "detail": "no model chosen"}))
        });
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), None);
        let (out, err, r) = run(|io| status(&home, &c, &[], io, false));
        r.expect("status");
        assert!(out.contains("error (no model chosen)"), "{out}");
        assert!(err.contains("utter clients add cli"), "{err}");
    }

    #[test]
    fn transcribe_prints_text_or_explains_the_error() {
        let f = fake_utter(|req| {
            if req.contains("\"keep\":false") {
                "HTTP/1.1 429 X\r\nRetry-After: 7\r\nContent-Length: 39\r\n\r\n{\"error\":\"busy\",\"message\":\"busy now\"}  "
                    .to_owned()
            } else {
                json_reply(200, &json!({"text": "hello there"}))
            }
        });
        let dir = tempfile::tempdir().expect("dir");
        let wav = dir.path().join("a.wav");
        std::fs::write(&wav, b"RIFF....").expect("wav");
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (out, _, r) = run(|io| transcribe(&c, &wav, &TranscribeOpts::default(), io));
        r.expect("transcribe");
        assert_eq!(out, "hello there\n");
        let busy = TranscribeOpts {
            no_keep: true,
            ..TranscribeOpts::default()
        };
        let (_, _, r) = run(|io| transcribe(&c, &wav, &busy, io));
        assert!(r.is_err_and(|e| e.0.contains("try again in 7 s")));
    }

    #[test]
    fn transcribe_refuses_what_is_not_a_plain_file() {
        let c = Client::with_token("/nonexistent.sock".into(), Some("t".into()));
        let (_, _, r) =
            run(|io| transcribe(&c, Path::new("/dev/zero"), &TranscribeOpts::default(), io));
        assert!(r.is_err_and(|e| e.0.contains("not a file")));
    }

    #[test]
    fn transcribe_refuses_a_file_over_10_mb_before_reading_it() {
        let dir = tempfile::tempdir().expect("dir");
        let wav = dir.path().join("big.wav");
        let f = std::fs::File::create(&wav).expect("create");
        f.set_len(MAX_AUDIO_BYTES + 1).expect("size");
        let c = Client::with_token(dir.path().join("none.sock"), Some("t".into()));
        let (_, _, r) = run(|io| transcribe(&c, &wav, &TranscribeOpts::default(), io));
        assert!(r.is_err_and(|e| e.0.contains("at most 10 MB")));
    }
}
