//! `utter status`: what the running utter says about itself.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use utter_core::models::Entry;
use utter_core::paths::UtterHome;

use crate::client::{Client, ClientError, QUICK};
use crate::cmd::{CmdError, Out};

/// What a command says when there is no `cli` token.
pub const NO_TOKEN: &str =
    "this command needs utter's own client token; create it with `utter clients add cli`";

/// What `utter status` knows besides utter's own answer.
#[derive(Debug, Default, Clone)]
pub struct View {
    /// launchd's view of utter; `None` for a home other than the default one, which
    /// has no start at login.
    pub service: Option<crate::service::ServiceFacts>,
    /// Colour the summary lines (a terminal without `NO_COLOR`).
    pub colour: bool,
    /// The default home's dictation line (see [`crate::summary::dictation_line`]);
    /// `None` elsewhere (no menu bar app, no dictation).
    pub dictation: Option<String>,
}

impl View {
    fn login(&self) -> Option<bool> {
        self.service.map(|f| f.login)
    }

    fn pid(&self) -> Option<u32> {
        self.service.and_then(|f| f.pid)
    }

    /// The summary lines for what health or status says.
    fn summary(&self, body: &Value) -> String {
        let run = crate::summary::run_from_health(
            body["state"].as_str().unwrap_or("unknown"),
            body["detail"].as_str(),
            self.pid(),
        );
        let mut text = crate::summary::lines(&run, self.login(), self.colour);
        if let Some(line) = &self.dictation {
            text.push_str(line);
        }
        text
    }

    /// `body` with what `--json` adds: running, and start at login. A body that is not
    /// an object (not utter's) is replaced, so adding to it cannot fail.
    fn with_facts(&self, mut body: Value) -> Value {
        if !body.is_object() {
            body = json!({});
        }
        body["running"] = json!(true);
        body["start_at_login"] = json!(self.login());
        body
    }
}

/// A reply, or `None` when nothing listens on the socket.
fn reach(
    reply: Result<crate::client::Reply, ClientError>,
) -> Result<Option<crate::client::Reply>, CmdError> {
    match reply {
        Ok(reply) => Ok(Some(reply)),
        Err(ClientError::NotRunning) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// `utter status [--json]`.
pub fn status(
    home: &UtterHome,
    client: &Client,
    list: &[Entry],
    io: &mut Out<'_>,
    json: bool,
    view: &View,
) -> Result<(), CmdError> {
    if view.service.is_some_and(|f| f.outdated) {
        writeln!(
            io.err,
            "utter's login entry runs another utter program than this one, or was set up by an older utter; `utter restart` updates it."
        )?;
    }
    let why_health = if client.has_token() {
        let Some(reply) = reach(client.get("/v1/status", QUICK))? else {
            return down(view, json, io);
        };
        match reply.status {
            200 if reply.body.is_object() => {
                let body = reply.body;
                if json {
                    let mut with_socket = view.with_facts(body.clone());
                    with_socket["socket"] = json!(home.socket());
                    writeln!(io.out, "{with_socket}")?;
                } else {
                    write!(io.out, "{}", view.summary(&body))?;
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
    let Some(health) = reach(client.get("/v1/health", QUICK))? else {
        return down(view, json, io);
    };
    if json {
        writeln!(io.out, "{}", view.with_facts(health.body.clone()))?;
    } else {
        write!(io.out, "{}", view.summary(&health.body))?;
    }
    writeln!(io.err, "{why_health}")?;
    build_note(&health.body, io)?;
    Ok(())
}

/// Nothing answers on the socket: still the summary. Fails (exit 1, nothing more to
/// say) when utter is not running at all; launchd's process without a socket yet is
/// utter starting.
fn down(view: &View, json: bool, io: &mut Out<'_>) -> Result<(), CmdError> {
    let starting = view.pid().is_some();
    if json {
        writeln!(
            io.out,
            "{}",
            json!({"running": starting, "start_at_login": view.login()})
        )?;
    } else {
        let run = if starting {
            crate::summary::Run::Starting
        } else {
            crate::summary::Run::NotRunning
        };
        write!(
            io.out,
            "{}",
            crate::summary::lines(&run, view.login(), view.colour)
        )?;
    }
    if starting {
        Ok(())
    } else {
        Err(CmdError(crate::cmd::SAID_ALREADY.to_owned()))
    }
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

fn print_status(
    home: &UtterHome,
    list: &[Entry],
    s: &Value,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    // Built first, then printed line by line through `printable`, so no value from the
    // daemon can reach the terminal with escapes in it.
    let mut block = Vec::new();
    write_details(home, list, s, &mut block)?;
    for line in String::from_utf8_lossy(&block).lines() {
        writeln!(io.out, "{}", crate::cmd::printable(line))?;
    }
    Ok(())
}

fn write_details(
    home: &UtterHome,
    list: &[Entry],
    s: &Value,
    w: &mut Vec<u8>,
) -> Result<(), CmdError> {
    use std::io::Write as _;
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
    if let Some(seconds) = s["checking"]["seconds"].as_u64() {
        writeln!(w, "  checking   the speech model, for {}", minutes(seconds))?;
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
            let place = match (loaded, model["backend"].as_str()) {
                (true, Some("gpu")) => ", on the GPU",
                (true, Some("cpu")) => match utter_core::models::find(id) {
                    Some(e) if e.on_cpu => ", on the CPU",
                    _ => ", on the CPU (slow)",
                },
                _ => "",
            };
            writeln!(w, "  model      {id}, {when}{place}")?;
        }
        None => writeln!(w, "  model      none chosen")?,
    }
    if s["sandbox"]["on"].as_bool() == Some(false) {
        writeln!(
            w,
            "  sandbox: OFF  the speech worker can reach the network and your files \
             (utter config set worker_sandbox true)"
        )?;
    }
    writeln!(
        w,
        "  busy       {}",
        match (s["busy"] == true, s["queued"].as_u64().unwrap_or(0)) {
            (false, 0) => "no".to_owned(),
            (true, 0) => "yes".to_owned(),
            (_, n) => format!("yes, {n} waiting"),
        }
    )?;
    let m = &s["memory"];
    let worker = m["worker_mb"].as_u64();
    let graphics = model["id"]
        .as_str()
        .filter(|_| loaded)
        .and_then(|id| list.iter().find(|e| e.id == id))
        .map(|e| e.graphics_mb);
    let measured = m["graphics_mb"].as_u64().filter(|&g| g > 0 && loaded);
    let mut memory = Vec::new();
    match (worker, graphics) {
        (Some(wk), _) if let Some(gr) = measured => memory.push(format!(
            "{} MB for the model: worker {wk} MB + graphics {gr} MB",
            gr + wk
        )),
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
            Some(0) | None if speed["self_test"]["ms_per_s"].is_null() => {
                "a guess until it has done a few jobs".to_owned()
            }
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

/// The test of a model takes less than this, unless the Mac is busy (on an M-series Mac, 10
/// to 25 s).
pub const CHECK_IS_SHORT: Duration = Duration::from_secs(30);

/// How waiting for the model ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelWait {
    /// utter can transcribe.
    Ready,
    /// It is still testing the model (or loading it).
    StillAtIt,
    /// It cannot transcribe.
    Trouble,
    /// It does not run.
    NotRunning,
}

/// Waits until utter has tested the model in the settings, at most `limit`.
pub fn wait_for_model(home: &UtterHome, limit: Duration) -> ModelWait {
    /// utter reads new settings within this.
    const READS: Duration = Duration::from_secs(5);
    let began = Instant::now();
    let client = Client::with_token(home.socket(), None);
    loop {
        let health = match client.get("/v1/health", QUICK) {
            Ok(reply) => reply.body,
            Err(ClientError::NotRunning) => return ModelWait::NotRunning,
            Err(_) => return ModelWait::Trouble,
        };
        let other = other_model(home, &health);
        match health["state"].as_str() {
            Some("ready") if !other => return ModelWait::Ready,
            Some("ready" | "loading" | "starting") => {}
            Some("error") if other && began.elapsed() < READS => {}
            _ => return ModelWait::Trouble,
        }
        if began.elapsed() >= limit {
            return ModelWait::StillAtIt;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// What utter says of its health is about another model than the one in the settings: it has
/// not read them yet.
pub fn other_model(home: &UtterHome, health: &Value) -> bool {
    utter_core::config::load_config(&home.config_file())
        .ok()
        .and_then(|config| config.model)
        .is_some_and(|chosen| health["models"][0]["id"] != chosen.as_str())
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
            "speed": {"ms_per_s": 57, "samples": 0, "self_test": {"ms_per_s": 36}},
            "last_job": {"audio_ms": 62155, "ms": 1608, "age_s": 200},
        })
    }

    #[test]
    fn status_tells_of_the_check_and_of_a_speed_never_measured() {
        let mut body = status_body(utter_core::BUILD_ID);
        body["checking"] = json!({"seconds": 75, "first": true});
        body["speed"]["self_test"]["ms_per_s"] = Value::Null;
        let f = fake_utter(move |_| json_reply(200, &body));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (list, view) = (utter_core::models::LIST, View::default());
        let (out, _, r) = run(|io| status(&home, &c, list, io, false, &view));
        r.expect("status");
        assert!(
            out.contains("checking   the speech model, for 1 min"),
            "{out}"
        );
        assert!(out.contains("57 ms per second of audio, a guess"), "{out}");
    }

    /// Waits while utter answers with `states` in turn (the last one again and again).
    fn waits(limit: Duration, config: &str, states: &[&'static str]) -> ModelWait {
        let left = std::sync::Mutex::new(states.to_vec());
        let f = fake_utter(move |_| {
            let mut left = left.lock().expect("left");
            let state = if left.len() > 1 {
                left.remove(0)
            } else {
                left[0]
            };
            json_reply(200, &json!({"state": state, "models": [{"id": "m-one"}]}))
        });
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        std::fs::write(home.config_file(), config).expect("write");
        wait_for_model(&home, limit)
    }

    #[test]
    fn waiting_for_the_model_ends_with_it_or_at_the_limit() {
        let long = Duration::from_secs(20);
        let short = Duration::from_millis(300);
        let one = "model = \"m-one\"\n";
        assert_eq!(
            waits(long, one, &["starting", "loading", "ready"]),
            ModelWait::Ready
        );
        assert_eq!(waits(short, one, &["loading"]), ModelWait::StillAtIt);
        assert_eq!(waits(long, one, &["loading", "error"]), ModelWait::Trouble);
        // It has not read the settings yet, and tells about the model before.
        let two = "model = \"m-two\"\n";
        assert_eq!(waits(short, two, &["ready"]), ModelWait::StillAtIt);
        assert_eq!(waits(short, two, &["error"]), ModelWait::StillAtIt);
        let dir = tempfile::tempdir().expect("dir");
        let nobody = UtterHome::at(dir.path());
        assert_eq!(wait_for_model(&nobody, long), ModelWait::NotRunning);
    }

    #[test]
    fn status_shows_state_model_memory_and_speed() {
        let f = fake_utter(|_| json_reply(200, &status_body(utter_core::BUILD_ID)));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (out, err, r) = run(|io| {
            status(
                &home,
                &c,
                utter_core::models::LIST,
                io,
                false,
                &View::default(),
            )
        });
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
    fn status_shows_the_measured_graphics_memory_when_the_daemon_reports_it() {
        let mut body = status_body(utter_core::BUILD_ID);
        body["memory"]["graphics_mb"] = json!(697);
        let f = fake_utter(move |_| json_reply(200, &body));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (out, _, r) = run(|io| {
            status(
                &home,
                &c,
                utter_core::models::LIST,
                io,
                false,
                &View::default(),
            )
        });
        r.expect("status");
        assert!(
            out.contains("887 MB for the model: worker 190 MB + graphics 697 MB;"),
            "{out}"
        );
        assert!(!out.contains("estimate"), "{out}");
    }

    #[test]
    fn status_warns_about_another_build() {
        let f = fake_utter(|_| json_reply(200, &status_body("0123456789ab")));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (_, err, r) = run(|io| {
            status(
                &home,
                &c,
                utter_core::models::LIST,
                io,
                false,
                &View::default(),
            )
        });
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
        let (out, err, r) = run(|io| status(&home, &c, &[], io, false, &View::default()));
        r.expect("status");
        assert!(out.starts_with("utter      ● running\n"), "{out}");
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
        let (_, err, r) = run(|io| status(&home, &c, &[], io, false, &View::default()));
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
        let (out, err, r) = run(|io| status(&home, &c, &[], io, false, &View::default()));
        r.expect("status");
        assert!(out.contains("● error — no model chosen"), "{out}");
        assert!(err.contains("utter clients add cli"), "{err}");
    }

    fn launchd(login: bool, pid: Option<u32>) -> View {
        View {
            dictation: None,
            service: Some(crate::service::ServiceFacts {
                login,
                pid,
                outdated: false,
            }),
            colour: false,
        }
    }

    #[test]
    fn status_opens_with_running_and_start_at_login() {
        let f = fake_utter(|_| json_reply(200, &status_body(utter_core::BUILD_ID)));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let view = launchd(true, Some(5));
        let (out, _, r) = run(|io| status(&home, &c, utter_core::models::LIST, io, false, &view));
        r.expect("status");
        assert!(
            out.starts_with("utter      ● running (pid 5)\nat login   ● enabled\n"),
            "{out}"
        );
        assert!(
            out.contains("parakeet-unified-en-0.6b-Q8_0"),
            "the details follow: {out}"
        );
    }

    #[test]
    fn status_when_down_still_shows_both_lines_and_exits_1_quietly() {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path());
        let c = Client::with_token(dir.path().join("utter.sock"), Some("t".into()));
        let view = launchd(false, None);
        let (out, err, r) = run(|io| status(&home, &c, &[], io, false, &view));
        assert_eq!(
            out,
            "utter      ● not running\nat login   ● disabled\n           start: utter start · login start: utter enable\n"
        );
        assert!(err.is_empty(), "{err}");
        assert!(
            r.is_err_and(|e| e.0 == crate::cmd::SAID_ALREADY),
            "exit 1, nothing more to say"
        );
    }

    #[test]
    fn status_with_a_process_but_no_socket_yet_is_starting() {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path());
        let c = Client::with_token(dir.path().join("utter.sock"), Some("t".into()));
        let view = launchd(true, Some(9));
        let (out, _, r) = run(|io| status(&home, &c, &[], io, false, &view));
        r.expect("starting is not a failure");
        assert!(out.starts_with("utter      ● starting…\n"), "{out}");
    }

    #[test]
    fn status_json_says_running_and_start_at_login() {
        let f = fake_utter(|_| json_reply(200, &status_body(utter_core::BUILD_ID)));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let view = View {
            dictation: None,
            colour: true,
            ..launchd(true, Some(5))
        };
        let (out, _, r) = run(|io| status(&home, &c, &[], io, true, &view));
        r.expect("status");
        assert!(!out.contains('\u{1b}'), "never coloured");
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(
            (v["running"].clone(), v["start_at_login"].clone()),
            (json!(true), json!(true))
        );

        let dir = tempfile::tempdir().expect("dir");
        let down = Client::with_token(dir.path().join("utter.sock"), Some("t".into()));
        let (out, _, r) = run(|io| status(&home, &down, &[], io, true, &launchd(false, None)));
        assert!(r.is_err());
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v, json!({"running": false, "start_at_login": false}));
    }

    #[test]
    fn status_says_when_the_login_entry_is_outdated() {
        let f = fake_utter(|_| json_reply(200, &status_body(utter_core::BUILD_ID)));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let mut view = launchd(true, Some(5));
        if let Some(facts) = view.service.as_mut() {
            facts.outdated = true;
        }
        let (_, err, _) = run(|io| status(&home, &c, &[], io, false, &view));
        assert!(err.contains("`utter restart` updates it"), "{err}");
    }

    #[test]
    fn status_json_survives_a_health_reply_that_is_not_an_object() {
        let f = fake_utter(|_| json_reply(200, &json!([1, 2])));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), None);
        let (out, _, _) = run(|io| status(&home, &c, &[], io, true, &launchd(true, Some(5))));
        let v: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["running"], json!(true), "{out}");
    }

    #[test]
    fn status_details_never_pass_terminal_escapes() {
        let mut body = status_body(utter_core::BUILD_ID);
        body["version"] = json!("1\u{1b}[31m");
        body["model"]["id"] = json!("m\u{1b}]0;x\u{7}");
        body["memory"]["pressure"] = json!("p\u{1b}[2J");
        let f = fake_utter(move |_| json_reply(200, &body));
        let home = UtterHome::at(f.socket.parent().expect("dir"));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let (out, _, _) = run(|io| status(&home, &c, &[], io, false, &View::default()));
        assert!(!out.contains('\u{1b}') && !out.contains('\u{7}'), "{out:?}");
    }

    #[test]
    fn status_says_where_the_model_runs() {
        for (backend, shown) in [("gpu", "on the GPU"), ("cpu", "on the CPU (slow)")] {
            let mut body = status_body(utter_core::BUILD_ID);
            body["model"]["backend"] = json!(backend);
            let f = fake_utter(move |_| json_reply(200, &body));
            let home = UtterHome::at(f.socket.parent().expect("dir"));
            let c = Client::with_token(f.socket.clone(), Some("t".into()));
            let (out, _, r) = run(|io| status(&home, &c, &[], io, false, &View::default()));
            r.expect("status");
            assert!(
                out.contains(&format!("loaded (unloads in 4 min), {shown}")),
                "{out}"
            );
        }
    }

    #[test]
    fn status_warns_when_the_worker_is_not_sandboxed() {
        for (sandbox, warned) in [
            (json!({"on": false, "check": "not_run"}), true),
            (json!({"on": true, "check": "passed"}), false),
            (json!(null), false),
        ] {
            let mut body = status_body(utter_core::BUILD_ID);
            body["sandbox"] = sandbox.clone();
            let f = fake_utter(move |_| json_reply(200, &body));
            let home = UtterHome::at(f.socket.parent().expect("dir"));
            let c = Client::with_token(f.socket.clone(), Some("t".into()));
            let (out, _, r) = run(|io| status(&home, &c, &[], io, false, &View::default()));
            r.expect("status");
            assert_eq!(out.contains("sandbox: OFF"), warned, "{sandbox}: {out}");
        }
    }

    #[test]
    fn status_says_how_many_wait() {
        for (busy, queued, shown) in [
            (false, 0, "busy       no"),
            (true, 0, "busy       yes"),
            (true, 2, "busy       yes, 2 waiting"),
        ] {
            let mut body = status_body(utter_core::BUILD_ID);
            body["busy"] = json!(busy);
            body["queued"] = json!(queued);
            let mut out = Vec::new();
            let home = UtterHome::at(std::path::PathBuf::from("/nonexistent"));
            write_details(&home, utter_core::models::LIST, &body, &mut out).expect("print");
            let out = String::from_utf8(out).expect("utf8");
            assert!(out.contains(shown), "{out}");
        }
    }
}
