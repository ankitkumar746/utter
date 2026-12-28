//! Contract tests: the daemon's API over a real unix socket, with the fake worker.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::watch;
use utter_core::clients::ClientStore;
use utter_core::logfile::{LogLevel, LogWriter};
use utter_core::paths::UtterHome;
use utter_core::proto::LoadSpec;
use utter_daemon::api::{self, ApiSettings, App, DaemonState, Phase};
use utter_daemon::history::History;
use utter_daemon::logger::Logger;
use utter_daemon::pools::Pools;
use utter_daemon::server::{self, ServerOptions};
use utter_daemon::supervisor::{Supervisor, SupervisorConfig, WorkerSpawn};

const MAGIC: i16 = 0x7FAE;

struct Env {
    _tmp: tempfile::TempDir,
    home: UtterHome,
    sock: PathBuf,
    token: String,
    app: Arc<App>,
    _stop: watch::Sender<bool>,
}

/// A model file name containing `with-vad` also gives the fake a silence detector.
fn spec(file: &str) -> LoadSpec {
    LoadSpec {
        model_id: "m-1".parse().expect("id"),
        model_path: format!("/models/{file}").into(),
        vad_path: file.contains("with-vad").then(|| "/models/vad.bin".into()),
        model_check: None,
        vad_check: None,
    }
}

async fn start_with(model: Option<&str>, settings: ApiSettings) -> Env {
    let tmp = tempfile::Builder::new()
        .prefix("ut")
        .tempdir_in("/tmp")
        .expect("tempdir");
    let home = UtterHome::at(tmp.path().join("h"));
    home.ensure().expect("home");
    let store = ClientStore::new(&home);
    let token = store
        .add(&"cli".parse().expect("name"))
        .expect("add")
        .as_str()
        .to_owned();
    let tokens = store.load_all().expect("tokens");
    let lock = Arc::new(std::sync::Mutex::new(()));
    let supervisor = Arc::new(Supervisor::new(SupervisorConfig {
        spawn: WorkerSpawn {
            program: env!("CARGO_BIN_EXE_utter-fake-worker").into(),
            args: vec![],
        },
        model: model.map(spec),
        load_limit: Duration::from_secs(5),
        crash_window: Duration::from_secs(60),
        crash_limit: 3,
        crash_cooldown: Duration::from_millis(500),
        events: None,
        spawn_lock: Some(lock.clone()),
        changed: None,
        sandbox: None,
        presence: None,
        live_step_limit: utter_daemon::supervisor::LIVE_STEP_LIMIT,
    }));
    let logger = Logger::start(
        LogWriter::open(&home.logs_dir(), 2, 5_000_000, LogLevel::Debug).expect("log"),
    );
    let history = History::start(home.history_dir(), settings.keep_recordings, logger.clone());
    let opts = ServerOptions {
        request_window: Duration::from_secs(2),
        silent_drop_after: Duration::from_millis(200),
        ..ServerOptions::default()
    };
    let pools = Pools::new(3, opts.silent_drop_after);
    let app = Arc::new(App {
        supervisor,
        tokens: ArcSwap::from_pointee(tokens),
        state: ArcSwap::from_pointee(DaemonState {
            phase: Phase::Running,
            settings_problem: None,
            model_problem: None,
            home_unsafe: false,
        }),
        settings: ArcSwap::from_pointee(settings),
        words: Default::default(),
        pools: pools.clone(),
        history,
        logger: logger.clone(),
        speed: Default::default(),
        bad: Default::default(),
        draining: Default::default(),
        last_jobs: Default::default(),
        dictating: std::sync::atomic::AtomicBool::new(false),
        requests: Default::default(),
    });
    let sock = home.socket();
    let listener = server::bind(&sock).expect("bind");
    let (stop, rx) = watch::channel(false);
    tokio::spawn(server::serve(
        listener,
        opts,
        pools,
        api::handler(app.clone()),
        Some(logger),
        lock,
        rx,
    ));
    Env {
        _tmp: tmp,
        home,
        sock,
        token,
        app,
        _stop: stop,
    }
}

async fn start(model: &str) -> Env {
    start_with(Some(model), test_settings()).await
}

fn test_settings() -> ApiSettings {
    ApiSettings {
        limit_cap: Some(Duration::from_secs(5)),
        ..ApiSettings::default()
    }
}

fn wav_with(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2 * u32::from(channels)).to_le_bytes());
    out.extend_from_slice(&(2 * channels).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

fn wav(samples: &[i16]) -> Vec<u8> {
    wav_with(1, 16_000, samples)
}

fn plain_wav() -> Vec<u8> {
    wav(&[0; 16_000])
}

fn command_wav(cmd: i16, arg: i16) -> Vec<u8> {
    let mut s = vec![0i16; 1600];
    s[0] = MAGIC;
    s[1] = cmd;
    s[2] = arg;
    wav(&s)
}

const BOUNDARY: &str = "utterBOUNDARYx7";

fn multipart(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, body) in parts {
        out.extend_from_slice(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    out
}

#[derive(Debug)]
struct Reply {
    status: u16,
    head: String,
    body: serde_json::Value,
}

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
        })
    }
}

async fn read_reply(s: &mut UnixStream) -> Reply {
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(15), s.read_to_end(&mut raw)).await;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        head: head.to_owned(),
        body: serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
    }
}

async fn send_raw(env: &Env, head: &str, body: &[u8]) -> Reply {
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    let _ = s.write_all(head.as_bytes()).await;
    let _ = s.write_all(body).await;
    read_reply(&mut s).await
}

fn post_head(token: Option<&str>, len: usize, content_type: &str) -> String {
    let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    format!(
        "POST /v1/transcribe HTTP/1.1\r\nHost: utter\r\n{auth}Content-Type: {content_type}\r\nContent-Length: {len}\r\n\r\n"
    )
}

async fn transcribe_parts(env: &Env, parts: &[(&str, &[u8])]) -> Reply {
    let body = multipart(parts);
    let head = post_head(
        Some(&env.token),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    send_raw(env, &head, &body).await
}

async fn transcribe(env: &Env, audio: &[u8]) -> Reply {
    transcribe_parts(env, &[("audio", audio)]).await
}

async fn get(env: &Env, path: &str, extra: &str) -> Reply {
    send_raw(
        env,
        &format!("GET {path} HTTP/1.1\r\nHost: utter\r\n{extra}\r\n"),
        b"",
    )
    .await
}

async fn health(env: &Env) -> Reply {
    get(env, "/v1/health", "").await
}

async fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < until, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_error(r: &Reply, status: u16, code: &str) {
    assert_eq!(r.status, status, "{r:?}");
    assert_eq!(r.body["error"], code, "{r:?}");
    assert!(r.body["message"].is_string(), "{r:?}");
    assert_eq!(
        r.header("content-type").as_deref(),
        Some("application/json"),
        "{r:?}"
    );
}

fn history_count(env: &Env) -> usize {
    env.app.history.flush();
    utter_daemon::history::list(&env.home.history_dir())
        .expect("list")
        .len()
}

fn log_text(env: &Env) -> String {
    env.app.logger.flush();
    std::fs::read_to_string(env.home.logs_dir().join("utter.log")).unwrap_or_default()
}

// ---------- health ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_keys_stay_as_pinned_after_a_load() {
    // The contract is pinned (v1): nothing new, such as the backend, appears in health.
    // `queued` was added with the job queue (contract change, user 2026-12-13).
    let env = start("ok.gguf").await;
    transcribe(&env, &plain_wav()).await;
    let r = health(&env).await;
    let keys = |v: &serde_json::Value| {
        let mut k: Vec<String> = v.as_object().expect("object").keys().cloned().collect();
        k.sort();
        k
    };
    assert_eq!(
        keys(&r.body),
        [
            "api", "build", "busy", "limits", "models", "queued", "state", "version"
        ],
        "{r:?}"
    );
    assert_eq!(
        keys(&r.body["models"][0]),
        ["hints", "id", "languages", "loaded"],
        "{r:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_without_token() {
    let env = start("ok.gguf").await;
    let r = health(&env).await;
    assert_eq!(r.status, 200, "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_ignores_bad_token() {
    let env = start("ok.gguf").await;
    let r = get(&env, "/v1/health", "Authorization: Bearer nope\r\n").await;
    assert_eq!(r.status, 200, "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_fields_match_contract() {
    let env = start("ok.gguf").await;
    let r = health(&env).await;
    assert_eq!(r.body["api"], serde_json::json!(["v1"]));
    assert_eq!(
        r.body["version"],
        utter_core::VERSION,
        "plain x.y.z, as pinned"
    );
    assert_eq!(r.body["build"], utter_core::BUILD_ID);
    assert_eq!(r.body["state"], "ready");
    assert_eq!(
        r.body["models"],
        serde_json::json!([{"id": "m-1", "loaded": false}])
    );
    assert_eq!(r.body["busy"], false);
    assert_eq!(
        r.body["limits"],
        serde_json::json!({"max_audio_ms": 300000, "max_bytes": 10485760})
    );
    assert!(r.body.get("detail").is_none(), "{r:?}");
    assert_eq!(
        r.header("content-type").as_deref(),
        Some("application/json")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_detail_only_in_error() {
    let env = start("ok.gguf").await;
    env.app.supervisor.set_model(None);
    wait_for("no model", || {
        env.app.supervisor.snapshot().state != utter_daemon::health::State::Ready
    })
    .await;
    let r = health(&env).await;
    assert_eq!(r.body["state"], "error");
    assert_eq!(r.body["models"], serde_json::json!([]));
    assert!(
        r.body["detail"]
            .as_str()
            .is_some_and(|d| d.contains("no model")),
        "{r:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_shows_starting_stopping_and_settings_problem() {
    let env = start("ok.gguf").await;
    let set = |phase, problem: Option<&str>| {
        env.app.state.store(Arc::new(DaemonState {
            phase,
            settings_problem: problem.map(str::to_owned),
            model_problem: None,
            home_unsafe: false,
        }));
    };
    set(Phase::Starting, None);
    assert_eq!(health(&env).await.body["state"], "starting");
    set(
        Phase::Running,
        Some("config.toml line 2: keep_recordings must be 0 to 10"),
    );
    let r = health(&env).await;
    assert_eq!(r.body["state"], "error");
    assert_eq!(
        r.body["detail"],
        "config.toml line 2: keep_recordings must be 0 to 10"
    );
    set(Phase::Stopping, None);
    let r = health(&env).await;
    assert_eq!(r.body["state"], "error");
    assert_eq!(r.body["detail"], "utter is stopping");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_fast_in_every_state() {
    let env = start("slow-load-1500.gguf").await;
    async fn best_of(env: &Env, n: usize) -> Duration {
        let mut best = Duration::MAX;
        for _ in 0..n {
            let t = Instant::now();
            let r = health(env).await;
            assert_eq!(r.status, 200);
            best = best.min(t.elapsed());
        }
        best
    }
    let _ = best_of(&env, 3).await;
    assert!(
        best_of(&env, 20).await < Duration::from_millis(100),
        "ready"
    );
    let self_test = start_self_test(&env);
    wait_for("loading", || {
        env.app.supervisor.snapshot().state == utter_daemon::health::State::Loading
    })
    .await;
    assert_eq!(health(&env).await.body["state"], "loading");
    assert!(
        best_of(&env, 20).await < Duration::from_millis(100),
        "loading"
    );
    // The self-test's jobs follow the load; until they end, other jobs get 503.
    self_test.await.expect("self-test");
    let job = tokio::spawn({
        let audio = command_wav(3, 100);
        let sock = env.sock.clone();
        let token = env.token.clone();
        async move {
            let body = multipart(&[("audio", &audio)]);
            let mut s = UnixStream::connect(&sock).await.expect("connect");
            let head = post_head(
                Some(&token),
                body.len(),
                &format!("multipart/form-data; boundary={BOUNDARY}"),
            );
            s.write_all(head.as_bytes()).await.expect("head");
            s.write_all(&body).await.expect("body");
            read_reply(&mut s).await
        }
    });
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    assert_eq!(health(&env).await.body["busy"], true);
    assert!(best_of(&env, 20).await < Duration::from_millis(100), "busy");
    assert_eq!(job.await.expect("join").status, 200);
}

// ---------- transcribe: success ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transcribe_ok_has_all_fields() {
    let env = start("ok.gguf").await;
    let r = transcribe(&env, &plain_wav()).await;
    assert_eq!(r.status, 200, "{r:?}");
    let b = &r.body;
    assert!(b["id"].as_str().is_some_and(|s| s.len() == 26), "{b}");
    assert_eq!(b["raw"], "fake transcript of 1000 ms");
    assert_eq!(b["text"], b["raw"]);
    assert_eq!(b["model"], "m-1");
    assert!(b["lang"].is_string(), "{b}");
    assert!(b["ms"].as_u64().is_some(), "{b}");
    assert_eq!(b["audio_ms"], 1000);
    assert_eq!(b["hints_used"], false);
    assert_eq!(
        r.header("content-type").as_deref(),
        Some("application/json")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_options_part_and_correct_true_accepted() {
    let env = start("ok.gguf").await;
    let r = transcribe_parts(
        &env,
        &[
            ("audio", &plain_wav()),
            ("options", br#"{"correct": true, "future": 1}"#),
        ],
    )
    .await;
    assert_eq!(r.status, 200, "{r:?}");
    let r = transcribe_parts(&env, &[("extra", b"skip me"), ("audio", &plain_wav())]).await;
    assert_eq!(r.status, 200, "unknown parts are skipped: {r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_word_list_changes_text_only_when_asked_and_never_raw() {
    let env = start("ok.gguf").await;
    let words = utter_core::words::parse("\"Fake transcript\" = \"kubectl\"").expect("valid");
    env.app.words.store(Arc::new(words));
    let heard = "fake transcript of 1000 ms";
    for (options, text) in [
        (&br#"{"correct": true}"#[..], "kubectl of 1000 ms"),
        (br#"{"correct": false}"#, heard),
        (b"{}", heard),
    ] {
        let r = transcribe_parts(&env, &[("audio", &plain_wav()), ("options", options)]).await;
        assert_eq!(r.status, 200, "{r:?}");
        assert_eq!(
            (&r.body["text"], &r.body["raw"]),
            (&text.into(), &heard.into())
        );
    }
}

// ---------- transcribe: auth and routing ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_token_401() {
    let env = start("ok.gguf").await;
    let body = multipart(&[("audio", &plain_wav())]);
    let head = post_head(
        None,
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    let r = send_raw(&env, &head, &body).await;
    assert_error(&r, 401, "unauthorized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_token_401_with_header() {
    let env = start("ok.gguf").await;
    let body = multipart(&[("audio", &plain_wav())]);
    let head = post_head(
        Some(&"0".repeat(64)),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    let r = send_raw(&env, &head, &body).await;
    assert_error(&r, 401, "unauthorized");
    assert_eq!(r.header("www-authenticate").as_deref(), Some("Bearer"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoked_token_401_after_reload() {
    let env = start("ok.gguf").await;
    let store = ClientStore::new(&env.home);
    store.revoke(&"cli".parse().expect("name")).expect("revoke");
    env.app
        .tokens
        .store(Arc::new(store.load_all().expect("reload")));
    let r = transcribe(&env, &plain_wav()).await;
    assert_error(&r, 401, "unauthorized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_path_404() {
    let env = start("ok.gguf").await;
    assert_error(&get(&env, "/v2/health", "").await, 404, "not_found");
    assert_error(&get(&env, "/", "").await, 404, "not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_method_405_with_allow() {
    let env = start("ok.gguf").await;
    let r = get(&env, "/v1/transcribe", "").await;
    assert_error(&r, 405, "method_not_allowed");
    assert_eq!(r.header("allow").as_deref(), Some("POST"));
    let r = send_raw(
        &env,
        "POST /v1/health HTTP/1.1\r\nHost: utter\r\nContent-Length: 0\r\n\r\n",
        b"",
    )
    .await;
    assert_error(&r, 405, "method_not_allowed");
    assert_eq!(r.header("allow").as_deref(), Some("GET"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_query_string_ignored() {
    let env = start("ok.gguf").await;
    assert_eq!(get(&env, "/v1/health?x=1", "").await.status, 200);
}

// ---------- transcribe: body problems ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_multipart_400() {
    let env = start("ok.gguf").await;
    let head = post_head(Some(&env.token), 2, "application/json");
    assert_error(&send_raw(&env, &head, b"{}").await, 400, "bad_audio");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_audio_part_400() {
    let env = start("ok.gguf").await;
    let r = transcribe_parts(&env, &[("options", b"{}")]).await;
    assert_error(&r, 400, "bad_audio");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_parts_400() {
    let env = start("ok.gguf").await;
    let w = plain_wav();
    let r = transcribe_parts(&env, &[("audio", &w), ("audio", &w)]).await;
    assert_error(&r, 400, "bad_audio");
    let r = transcribe_parts(
        &env,
        &[("audio", &w), ("options", b"{}"), ("options", b"{}")],
    )
    .await;
    assert_error(&r, 400, "bad_options");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_wav_400() {
    let env = start("ok.gguf").await;
    assert_error(
        &transcribe(&env, b"not a wav file at all").await,
        400,
        "bad_audio",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_bad_audio_400() {
    let env = start("ok.gguf").await;
    assert_error(
        &transcribe(&env, &command_wav(4, 0)).await,
        400,
        "bad_audio",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stereo_415() {
    let env = start("ok.gguf").await;
    let r = transcribe(&env, &wav_with(2, 16_000, &[0; 3200])).await;
    assert_error(&r, 415, "bad_format");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_10mb_413_without_reading() {
    let env = start("ok.gguf").await;
    let head = post_head(
        Some(&env.token),
        20_000_000,
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    let started = Instant::now();
    let r = send_raw(&env, &head, b"").await;
    assert_error(&r, 413, "too_large");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunked_over_cap_413() {
    let env = start("ok.gguf").await;
    let auth = format!("Authorization: Bearer {}\r\n", env.token);
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    let head = format!(
        "POST /v1/transcribe HTTP/1.1\r\nHost: utter\r\n{auth}Content-Type: multipart/form-data; boundary={BOUNDARY}\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    s.write_all(head.as_bytes()).await.expect("head");
    let mut first =
        format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"audio\"\r\n\r\n")
            .into_bytes();
    first.extend_from_slice(&wav(&[0; 8]));
    let chunk = vec![0u8; 1 << 20];
    let writer = async {
        s.write_all(format!("{:x}\r\n", first.len()).as_bytes())
            .await?;
        s.write_all(&first).await?;
        s.write_all(b"\r\n").await?;
        for _ in 0..12 {
            s.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                .await?;
            s.write_all(&chunk).await?;
            s.write_all(b"\r\n").await?;
        }
        std::io::Result::Ok(())
    };
    let _ = writer.await;
    let r = read_reply(&mut s).await;
    assert_error(&r, 413, "too_large");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_5min_413() {
    let env = start("ok.gguf").await;
    let r = transcribe(&env, &wav(&vec![0; 16_000 * 301])).await;
    assert_error(&r, 413, "too_large");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn huge_options_part_400() {
    let env = start("ok.gguf").await;
    let big = format!("{{\"x\": \"{}\"}}", "a".repeat(100_000));
    let r = transcribe_parts(
        &env,
        &[("options", big.as_bytes()), ("audio", &plain_wav())],
    )
    .await;
    assert_error(&r, 400, "bad_options");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_options_400() {
    let env = start("ok.gguf").await;
    let w = plain_wav();
    let long = format!("{{\"hints\": [\"{}\"]}}", "h".repeat(65));
    for options in [
        "{not json".to_owned(),
        r#"{"keep": "yes"}"#.to_owned(),
        long,
        r#"{"lang": "english"}"#.to_owned(),
        r#"{"hints": ["tab\there"]}"#.to_owned(),
    ] {
        let r = transcribe_parts(&env, &[("audio", &w), ("options", options.as_bytes())]).await;
        assert_error(&r, 400, "bad_options");
    }
}

// ---------- transcribe: state and failures ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_429_with_retry_after() {
    let env = start("ok.gguf").await;
    let first = tokio::spawn({
        let audio = command_wav(3, 150);
        let sock = env.sock.clone();
        let token = env.token.clone();
        async move {
            let body = multipart(&[("audio", &audio)]);
            let mut s = UnixStream::connect(&sock).await.expect("connect");
            let head = post_head(
                Some(&token),
                body.len(),
                &format!("multipart/form-data; boundary={BOUNDARY}"),
            );
            s.write_all(head.as_bytes()).await.expect("head");
            s.write_all(&body).await.expect("body");
            read_reply(&mut s).await
        }
    });
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let r = transcribe_parts(
        &env,
        &[("audio", &plain_wav()), ("options", br#"{"wait_ms": 0}"#)],
    )
    .await;
    assert_error(&r, 429, "busy");
    let after: u64 = r
        .header("retry-after")
        .and_then(|v| v.parse().ok())
        .expect("Retry-After");
    assert!(after >= 1, "{after}");
    assert_eq!(first.await.expect("join").status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_and_loading_503() {
    let env = start("slow-load-1500.gguf").await;
    env.app.state.store(Arc::new(DaemonState {
        phase: Phase::Starting,
        settings_problem: None,
        model_problem: None,
        home_unsafe: false,
    }));
    assert_error(&transcribe(&env, &plain_wav()).await, 503, "not_ready");
    env.app.state.store(Arc::new(DaemonState {
        phase: Phase::Running,
        settings_problem: None,
        model_problem: None,
        home_unsafe: false,
    }));
    start_self_test(&env);
    wait_for("loading", || {
        env.app.supervisor.snapshot().state == utter_daemon::health::State::Loading
    })
    .await;
    assert_error(&transcribe(&env, &plain_wav()).await, 503, "not_ready");
}

/// A request sent while `POST /v1/warm`'s load runs waits for it and is served; health
/// stays `ready` meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_during_a_warm_up_is_served() {
    let env = start("slow-load-800.gguf").await;
    let sup = env.app.supervisor.clone();
    tokio::spawn(async move { sup.warm().await });
    wait_for("warming", || env.app.supervisor.snapshot().warming).await;
    assert_eq!(health(&env).await.body["state"], "ready");
    let r = transcribe(&env, &plain_wav()).await;
    assert_eq!(r.status, 200, "{r:?}");
}

/// Starts the self-test (state `loading` while the slow model loads).
fn start_self_test(env: &Env) -> tokio::task::JoinHandle<()> {
    use utter_daemon::selftest::{Clip, Clips, jobs};
    let clip = Clip {
        wav: plain_wav().into(),
        text: "x".into(),
    };
    let jobs = jobs(&Clips {
        short: clip.clone(),
        long: clip,
    })
    .expect("jobs");
    let sup = env.app.supervisor.clone();
    tokio::spawn(async move {
        let _ = sup.self_test(jobs).await;
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_problem_and_missing_model_503() {
    let env = start("ok.gguf").await;
    env.app.state.store(Arc::new(DaemonState {
        phase: Phase::Running,
        settings_problem: Some("config.toml line 1: unknown setting".into()),
        model_problem: None,
        home_unsafe: false,
    }));
    assert_error(&transcribe(&env, &plain_wav()).await, 503, "not_ready");
    env.app.state.store(Arc::new(DaemonState {
        phase: Phase::Running,
        settings_problem: None,
        model_problem: Some("the model file is missing; run `utter models download m`".into()),
        home_unsafe: false,
    }));
    assert_error(&transcribe(&env, &plain_wav()).await, 503, "not_ready");
    let r = health(&env).await;
    assert!(
        r.body["detail"]
            .as_str()
            .is_some_and(|d| d.contains("model file is missing")),
        "{r:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_model_503_with_detail() {
    let env = start_with(None, test_settings()).await;
    let r = transcribe(&env, &plain_wav()).await;
    assert_error(&r, 503, "not_ready");
    assert!(
        r.body["message"]
            .as_str()
            .is_some_and(|m| m.contains("no model")),
        "{r:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_504() {
    let env = start_with(
        Some("ok.gguf"),
        ApiSettings {
            limit_cap: Some(Duration::from_millis(500)),
            ..ApiSettings::default()
        },
    )
    .await;
    assert_error(&transcribe(&env, &command_wav(2, 0)).await, 504, "timeout");
    assert_eq!(transcribe(&env, &plain_wav()).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_crash_500() {
    let env = start("ok.gguf").await;
    assert_error(&transcribe(&env, &command_wav(1, 0)).await, 500, "internal");
    assert_eq!(transcribe(&env, &plain_wav()).await.status, 200);
}

// ---------- history and log ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_requests_are_never_kept_in_history() {
    // Only utter's own dictations are kept; `keep` is accepted and has no effect.
    let env = start("ok.gguf").await;
    for options in [&br#"{"keep": true}"#[..], b"{}"] {
        let r = transcribe_parts(&env, &[("audio", &plain_wav()), ("options", options)]).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.body["raw"], "fake transcript of 1000 ms");
    }
    env.app.history.flush();
    assert_eq!(history_count(&env), 0, "{}", log_text(&env));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keep_false_stores_nothing() {
    let env = start("ok.gguf").await;
    let r = transcribe_parts(
        &env,
        &[("audio", &plain_wav()), ("options", br#"{"keep": false}"#)],
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(history_count(&env), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn log_has_no_text_hints_or_token() {
    let env = start("ok.gguf").await;
    let r = transcribe_parts(
        &env,
        &[
            ("audio", &plain_wav()),
            ("options", br#"{"hints": ["zzhintword"], "lang": "en"}"#),
        ],
    )
    .await;
    assert_eq!(r.status, 200);
    let _ = transcribe(&env, b"junk").await;
    let text = log_text(&env);
    assert!(text.contains("transcribe_done"), "{text}");
    assert!(!text.contains("fake transcript"), "{text}");
    assert!(!text.contains("zzhintword"), "{text}");
    assert!(!text.contains(&env.token), "{text}");
}

// ---------- review focus ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_disconnect_mid_job_cancels_and_frees_gate() {
    let env = start("ok.gguf").await;
    let body = multipart(&[("audio", &command_wav(2, 0))]);
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    let head = post_head(
        Some(&env.token),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    s.write_all(head.as_bytes()).await.expect("head");
    s.write_all(&body).await.expect("body");
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    drop(s);
    wait_for("gate free", || {
        !env.app.supervisor.snapshot().busy && !env.app.supervisor.queue().active()
    })
    .await;
    assert_eq!(transcribe(&env, &plain_wav()).await.status, 200);
    assert!(log_text(&env).contains("\"code\":\"cancelled\""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_disconnect_mid_upload() {
    let env = start("ok.gguf").await;
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    let head = post_head(
        Some(&env.token),
        1_000_000,
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    s.write_all(head.as_bytes()).await.expect("head");
    s.write_all(&vec![b'x'; 100_000]).await.expect("part");
    wait_for("upload slot taken", || env.app.supervisor.queue().active()).await;
    drop(s);
    wait_for("slot free", || !env.app.supervisor.queue().active()).await;
    assert_eq!(transcribe(&env, &plain_wav()).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_upload_closed_and_others_served() {
    let env = start_with(
        Some("ok.gguf"),
        ApiSettings {
            body_window: Duration::from_millis(500),
            ..test_settings()
        },
    )
    .await;
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    let head = post_head(
        Some(&env.token),
        100_000,
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    s.write_all(head.as_bytes()).await.expect("head");
    s.write_all(b"--").await.expect("a little");
    assert_eq!(
        health(&env).await.status,
        200,
        "others are served meanwhile"
    );
    let started = Instant::now();
    let r = read_reply(&mut s).await;
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(r.status == 0 || r.status == 400, "{r:?}");
    wait_for("slot free", || !env.app.supervisor.queue().active()).await;
}

// ---------- final review fixes ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn half_close_cancels_without_a_body() {
    let env = start("ok.gguf").await;
    let body = multipart(&[("audio", &command_wav(2, 0))]);
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    let head = post_head(
        Some(&env.token),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    s.write_all(head.as_bytes()).await.expect("head");
    s.write_all(&body).await.expect("body");
    s.shutdown().await.expect("half close");
    let r = read_reply(&mut s).await;
    assert_eq!(r.status, 0, "closed without a response: {r:?}");
    wait_for("gate free", || !env.app.supervisor.snapshot().busy).await;
    // Depending on when hyper sees the half-close, the job is cancelled or never starts;
    // either way the next request is served.
    assert_eq!(transcribe(&env, &plain_wav()).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejections_before_the_token_are_throttled() {
    let env = start("ok.gguf").await;
    for _ in 0..30 {
        assert_eq!(get(&env, "/nope", "").await.status, 404);
    }
    let lines = log_text(&env)
        .lines()
        .filter(|l| l.contains("\"event\":\"request_rejected\""))
        .count();
    assert!(lines <= 2, "{lines} lines");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_finishing_during_shutdown_gets_503() {
    let env = start("ok.gguf").await;
    let body = multipart(&[("audio", &plain_wav())]);
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    let head = post_head(
        Some(&env.token),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    s.write_all(head.as_bytes()).await.expect("head");
    s.write_all(&body[..100]).await.expect("part");
    wait_for("upload slot taken", || env.app.supervisor.queue().active()).await;
    env.app.state.store(Arc::new(DaemonState {
        phase: Phase::Stopping,
        settings_problem: None,
        model_problem: None,
        home_unsafe: false,
    }));
    s.write_all(&body[100..]).await.expect("rest");
    assert_error(&read_reply(&mut s).await, 503, "not_ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_audio_containers_415() {
    let env = start("ok.gguf").await;
    let mut m4a = b"\0\0\0\x20ftypM4A ".to_vec();
    m4a.resize(64, 0);
    let mut riff_avi = b"RIFF\x24\0\0\0AVI LIST".to_vec();
    riff_avi.resize(64, 0);
    for audio in [
        b"ID3\x04\0\0\0\0\0\0rest of an mp3".to_vec(),
        vec![0xFF, 0xFB, 0x90, 0x64, 0, 0, 0, 0],
        m4a,
        b"OggS\0\x02\0\0\0\0\0\0".to_vec(),
        b"fLaC\0\0\0\x22".to_vec(),
        b"FORM\0\0\0\x20AIFF".to_vec(),
        riff_avi,
    ] {
        assert_error(&transcribe(&env, &audio).await, 415, "bad_format");
    }
    assert_error(
        &transcribe(&env, b"plain junk bytes").await,
        400,
        "bad_audio",
    );
}

// ---------- M4 additions: trimming, incomplete text, capabilities, hints ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reply_says_untrimmed_without_a_silence_detector_and_logs_it() {
    let env = start("ok.gguf").await;
    let r = transcribe(&env, &plain_wav()).await;
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(r.body["trimmed"], false, "{}", r.body);
    assert!(r.body["speech_ms"].is_null(), "{}", r.body);
    assert_eq!(r.body["incomplete"], false, "{}", r.body);
    assert_eq!(r.body["gaps"], serde_json::json!([]), "{}", r.body);
    assert!(log_text(&env).contains("silence_trim_unavailable"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reply_carries_speech_ms_when_trimmed() {
    let env = start("ok-with-vad.gguf").await;
    let r = transcribe(&env, &plain_wav()).await;
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(r.body["trimmed"], true, "{}", r.body);
    assert_eq!(r.body["speech_ms"], 1000, "{}", r.body);
    assert!(!log_text(&env).contains("silence_trim_unavailable"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trim_silence_option_false_skips_trimming_for_that_request() {
    let env = start("ok-with-vad.gguf").await;
    let r = transcribe_parts(
        &env,
        &[
            ("audio", &plain_wav()),
            ("options", br#"{"trim_silence": false}"#),
        ],
    )
    .await;
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(r.body["trimmed"], false, "{}", r.body);
    assert!(!log_text(&env).contains("silence_trim_unavailable"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trim_silence_option_true_overrides_the_setting() {
    let env = start_with(
        Some("ok-with-vad.gguf"),
        ApiSettings {
            trim_silence: false,
            ..test_settings()
        },
    )
    .await;
    let r = transcribe_parts(
        &env,
        &[
            ("audio", &plain_wav()),
            ("options", br#"{"trim_silence": true}"#),
        ],
    )
    .await;
    assert_eq!(r.body["trimmed"], true, "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trim_silence_option_of_the_wrong_type_is_bad_options() {
    let env = start("ok.gguf").await;
    let r = transcribe_parts(
        &env,
        &[
            ("audio", &plain_wav()),
            ("options", br#"{"trim_silence": "yes"}"#),
        ],
    )
    .await;
    assert_eq!(r.status, 400, "{r:?}");
    assert_eq!(r.body["error"], "bad_options");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_text_is_returned_and_flagged() {
    let env = start("ok.gguf").await;
    let r = transcribe(&env, &command_wav(9, 0)).await;
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(r.body["incomplete"], true, "{}", r.body);
    assert!(r.body["text"].as_str().is_some_and(|t| !t.is_empty()));
    assert_eq!(
        r.body["gaps"],
        serde_json::json!([{"start_ms": 20, "end_ms": 50}, {"start_ms": 50, "end_ms": 100}]),
        "{}",
        r.body
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_lists_languages_and_hints_once_the_model_has_loaded() {
    let env = start("ok.gguf").await;
    let before = health(&env).await;
    assert!(
        before.body["models"][0].get("languages").is_none(),
        "{}",
        before.body
    );
    transcribe(&env, &plain_wav()).await;
    let after = health(&env).await;
    assert_eq!(
        after.body["models"][0]["languages"],
        serde_json::json!(["en"])
    );
    assert_eq!(after.body["models"][0]["hints"], false, "use_hints is off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hints_reach_the_engine_only_with_use_hints_on() {
    let hints = br#"{"hints": ["htmx"]}"#;
    let off = start("ok.gguf").await;
    let r = transcribe_parts(&off, &[("audio", &plain_wav()), ("options", hints)]).await;
    assert_eq!(r.body["hints_used"], false, "{}", r.body);
    let on = start_with(
        Some("ok.gguf"),
        ApiSettings {
            use_hints: true,
            ..test_settings()
        },
    )
    .await;
    let r = transcribe_parts(&on, &[("audio", &plain_wav()), ("options", hints)]).await;
    assert_eq!(r.body["hints_used"], true, "{}", r.body);
    assert_eq!(health(&on).await.body["models"][0]["hints"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jobs_with_enough_speech_teach_the_speed() {
    let env = start("ok-with-vad.gguf").await;
    let file = env.home.state_dir().join("speed-m-1.json");
    env.app.speed.set(Some(file.clone()), Default::default());
    transcribe(&env, &wav(&[0; 16_000 * 2])).await;
    assert!(
        env.app.speed.current().1.samples.is_empty(),
        "2 s is too short"
    );
    let r = transcribe(&env, &wav(&[0; 16_000 * 4])).await;
    assert_eq!(r.body["speech_ms"], 4000, "{}", r.body);
    assert_eq!(env.app.speed.current().1.samples.len(), 1);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(&file).is_ok_and(|s| s.contains("samples\":[")) {
        assert!(
            std::time::Instant::now() < until,
            "speed file never written"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------- POST /v1/warm and GET /v1/status ----------

async fn warm(env: &Env, token: Option<&str>) -> Reply {
    let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    send_raw(
        env,
        &format!("POST /v1/warm HTTP/1.1\r\nHost: utter\r\n{auth}Content-Length: 0\r\n\r\n"),
        b"",
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_needs_a_token() {
    let env = start("ok.gguf").await;
    assert_error(&warm(&env, None).await, 401, "unauthorized");
    assert_error(&warm(&env, Some("nope")).await, 401, "unauthorized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_starts_loading_and_is_a_no_op_when_loaded() {
    let env = start("slow-load-300.gguf").await;
    let token = env.token.clone();
    let r = warm(&env, Some(&token)).await;
    assert_eq!(r.status, 202, "{r:?}");
    assert_eq!(r.body["state"], "loading", "{r:?}");
    wait_for("loaded", || env.app.supervisor.snapshot().loaded).await;
    let r = warm(&env, Some(&token)).await;
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(r.body["state"], "ready", "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_in_error_is_not_ready() {
    let env = start("ok.gguf").await;
    env.app.supervisor.set_model(None);
    wait_for("error", || {
        matches!(
            env.app.supervisor.snapshot().state,
            utter_daemon::health::State::Error(_)
        )
    })
    .await;
    let token = env.token.clone();
    assert_error(&warm(&env, Some(&token)).await, 503, "not_ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_wrong_method_is_405() {
    let env = start("ok.gguf").await;
    assert_error(&get(&env, "/v1/warm", "").await, 405, "method_not_allowed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_shows_a_model_on_the_cpu() {
    let env = start("cpu-backend.gguf").await;
    transcribe(&env, &plain_wav()).await;
    let auth = format!("Authorization: Bearer {}\r\n", env.token);
    let r = get(&env, "/v1/status", &auth).await;
    assert_eq!(r.body["model"]["backend"], "cpu", "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_shows_whether_the_worker_is_sandboxed() {
    let env = start("ok.gguf").await;
    let auth = format!("Authorization: Bearer {}\r\n", env.token);
    let r = get(&env, "/v1/status", &auth).await;
    assert_eq!(
        r.body["sandbox"],
        serde_json::json!({"on": false, "check": "not_run"}),
        "no sandbox in these tests: {r:?}"
    );
}

/// How long someone spoke, and when, is not for the other apps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_shows_an_app_only_its_own_last_job() {
    let env = start("ok.gguf").await;
    let cli = env.token.clone();
    let app = add_client(&env, "notes");
    let auth = |token: &str| format!("Authorization: Bearer {token}\r\n");
    transcribe(&env, &plain_wav()).await;
    let r = get(&env, "/v1/status", &auth(&app)).await;
    assert_eq!(r.status, 200, "{r:?}");
    assert!(r.body["last_job"].is_null(), "another app's job: {r:?}");

    let own = Env {
        token: app.clone(),
        ..env
    };
    transcribe(&own, &wav(&[300; 32_000])).await;
    let r = get(&own, "/v1/status", &auth(&app)).await;
    assert_eq!(r.body["last_job"]["audio_ms"], 2000, "its own: {r:?}");

    transcribe(&own, &wav(&[300; 48_000])).await;
    let r = get(&own, "/v1/status", &auth(&cli)).await;
    assert_eq!(
        r.body["last_job"]["audio_ms"], 3000,
        "`utter status` shows the last one of all: {r:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_needs_a_token() {
    let env = start("ok.gguf").await;
    assert_error(&get(&env, "/v1/status", "").await, 401, "unauthorized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_shows_memory_speed_and_model() {
    let env = start("ok.gguf").await;
    transcribe(&env, &plain_wav()).await;
    let auth = format!("Authorization: Bearer {}\r\n", env.token);
    let r = get(&env, "/v1/status", &auth).await;
    assert_eq!(r.status, 200, "{r:?}");
    let b = &r.body;
    assert_eq!(b["state"], "ready", "{b}");
    assert_eq!(b["version"], utter_core::VERSION);
    assert_eq!(b["build"], utter_core::BUILD_ID);
    assert_eq!(b["model"]["id"], "m-1", "{b}");
    assert_eq!(b["model"]["loaded"], true, "{b}");
    assert_eq!(b["model"]["backend"], "gpu", "{b}");
    assert!(
        b["memory"]["daemon_mb"].as_u64().is_some_and(|m| m > 0),
        "{b}"
    );
    assert!(b["memory"]["worker_mb"].as_u64().is_some(), "{b}");
    assert!(b["memory"]["worker_peak_mb"].as_u64().is_some(), "{b}");
    // On top of the model, whose file is missing here (0 MB); this fake has no graphics.
    assert_eq!(b["memory"]["target_mb"], 600, "{b}");
    assert_eq!(b["memory"]["limit_mb"], 1300, "{b}");
    assert_eq!(b["memory"]["graphics_mb"], 0, "{b}");
    assert!(b["memory"]["pressure"].is_string(), "{b}");
    assert!(b["speed"]["ms_per_s"].as_u64().is_some(), "{b}");
    assert_eq!(b["speed"]["samples"], 0, "{b}");
    assert!(b["speed"]["self_test"].is_null(), "{b}");
    assert_eq!(b["trim_silence"], true, "{b}");
    assert_eq!(b["busy"], false, "{b}");
    assert_eq!(b["limits"]["one_minute_clip_s"], 30, "the floor: {b}");
    assert_eq!(b["last_job"]["audio_ms"], 1000, "{b}");
    assert!(b["last_job"]["ms"].as_u64().is_some(), "{b}");
    assert!(b["last_job"]["age_s"].as_u64().is_some(), "{b}");
    assert!(
        b["unload_in_s"].is_null(),
        "no idle unload set in this test: {b}"
    );
    env.app
        .supervisor
        .set_idle_unload(Some(Duration::from_secs(300)), 100);
    transcribe(&env, &plain_wav()).await;
    let b = get(&env, "/v1/status", &auth).await.body;
    assert!(
        b["unload_in_s"]
            .as_u64()
            .is_some_and(|s| (295..=300).contains(&s)),
        "{b}"
    );
}

// ---------- recordings that keep failing (M4-c) ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_that_crashes_twice_is_refused_at_once() {
    let env = start("ok.gguf").await;
    let crash = command_wav(1, 0);
    let first = transcribe(&env, &crash).await;
    assert_eq!(first.status, 500, "{first:?}");
    assert_eq!(transcribe(&env, &crash).await.status, 500);
    let third = transcribe(&env, &crash).await;
    assert_eq!(third.status, first.status, "{third:?}");
    assert_eq!(third.body["error"], first.body["error"]);
    // Had the third run, it would be the third crash in a row: the crash-loop error.
    let other = transcribe(&env, &plain_wav()).await;
    assert_eq!(
        other.status, 200,
        "not run again, and others are served: {other:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recording_that_times_out_twice_is_refused_with_the_timeout() {
    let env = start_with(
        Some("ok.gguf"),
        ApiSettings {
            limit_cap: Some(Duration::from_millis(300)),
            ..test_settings()
        },
    )
    .await;
    let hang = command_wav(2, 0);
    assert_eq!(transcribe(&env, &hang).await.status, 504);
    assert_eq!(transcribe(&env, &hang).await.status, 504);
    let started = Instant::now();
    let third = transcribe(&env, &hang).await;
    assert_error(&third, 504, "timeout");
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "answered at once"
    );
}

// ---------- refusals drain the upload first (Q1 = A) ----------

/// Sends the whole request the way most HTTP libraries do (no waiting after the
/// headers); `None` if writing failed, as a strict client would then give up.
async fn send_strict(env: &Env, head: &str, body: &[u8]) -> Option<Reply> {
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    s.write_all(head.as_bytes()).await.ok()?;
    s.write_all(body).await.ok()?;
    Some(read_reply(&mut s).await)
}

fn big_upload() -> Vec<u8> {
    multipart(&[("audio", &wav(&vec![0i16; 16_000 * 150]))])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_refusal_reaches_a_client_that_sends_everything() {
    let env = start("ok.gguf").await;
    let env = Arc::new(env);
    let first = tokio::spawn({
        let env = env.clone();
        async move { transcribe(&env, &command_wav(3, 150)).await }
    });
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    // The app already has a request waiting: a third is refused before its upload.
    let waiting = send_job(&env, &env.token, plain_wav(), None);
    wait_for("one waits", || env.app.supervisor.queue().queued() == 1).await;
    let body = big_upload();
    let head = post_head(
        Some(&env.token),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    let r = send_strict(&env, &head, &body)
        .await
        .expect("the whole upload was accepted");
    assert_error(&r, 429, "busy");
    assert!(r.header("retry-after").is_some(), "{r:?}");
    assert_eq!(waiting.await.expect("join").status, 200);
    assert_eq!(first.await.expect("join").status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthorized_refusal_reaches_a_client_that_sends_everything() {
    let env = start("ok.gguf").await;
    let body = big_upload();
    let head = post_head(
        Some("not-a-token"),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    let r = send_strict(&env, &head, &body)
        .await
        .expect("the whole upload was accepted");
    assert_error(&r, 401, "unauthorized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_asks_first_is_refused_without_sending_audio() {
    let env = start("ok.gguf").await;
    let body = big_upload();
    let head = post_head(
        Some("not-a-token"),
        body.len(),
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    )
    .replace("\r\n\r\n", "\r\nExpect: 100-continue\r\n\r\n");
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    s.write_all(head.as_bytes()).await.expect("head");
    let r = read_reply(&mut s).await;
    assert_error(&r, 401, "unauthorized");
    assert!(!r.head.contains("100 Continue"), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_upload_is_refused_after_the_drain_window() {
    let env = start("ok.gguf").await;
    let head = post_head(
        Some("not-a-token"),
        5_000_000,
        &format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    let mut s = UnixStream::connect(&env.sock).await.expect("connect");
    s.write_all(head.as_bytes()).await.expect("head");
    s.write_all(&[0u8; 1000]).await.expect("some body");
    let started = Instant::now();
    let r = read_reply(&mut s).await;
    assert_error(&r, 401, "unauthorized");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(1_500) && waited < Duration::from_secs(4),
        "{waited:?}"
    );
}

// ---------- job queue ----------

/// Adds an app and makes utter accept its token at once.
fn add_client(env: &Env, name: &str) -> String {
    let store = ClientStore::new(&env.home);
    let token = store
        .add(&name.parse().expect("name"))
        .expect("add")
        .as_str()
        .to_owned();
    env.app
        .tokens
        .store(Arc::new(store.load_all().expect("tokens")));
    token
}

/// Sends a transcription in the background.
fn send_job(
    env: &Env,
    token: &str,
    audio: Vec<u8>,
    options: Option<&str>,
) -> tokio::task::JoinHandle<Reply> {
    let sock = env.sock.clone();
    let token = token.to_owned();
    let options = options.map(str::to_owned);
    tokio::spawn(async move {
        let mut parts: Vec<(&str, &[u8])> = vec![("audio", &audio)];
        if let Some(o) = &options {
            parts.push(("options", o.as_bytes()));
        }
        let body = multipart(&parts);
        let mut s = UnixStream::connect(&sock).await.expect("connect");
        let head = post_head(
            Some(&token),
            body.len(),
            &format!("multipart/form-data; boundary={BOUNDARY}"),
        );
        s.write_all(head.as_bytes()).await.expect("head");
        s.write_all(&body).await.expect("body");
        read_reply(&mut s).await
    })
}

fn set_wait(env: &Env, name: &str, wait: Duration) {
    let mut settings = (**env.app.settings.load()).clone();
    settings.waits.insert(name.to_owned(), wait);
    env.app.settings.store(Arc::new(settings));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_waits_for_the_running_job_and_ms_is_the_total() {
    let env = start("ok.gguf").await;
    let other = add_client(&env, "other");
    let first = send_job(&env, &env.token, command_wav(3, 150), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let started = Instant::now();
    let r = transcribe_with_token(&env, &other, &plain_wav(), None).await;
    assert_eq!(r.status, 200, "{r:?}");
    assert!(started.elapsed() >= Duration::from_millis(500), "it waited");
    let ms = r.body["ms"].as_u64().expect("ms");
    assert!(ms >= 500, "ms counts the wait: {ms}");
    assert!(r.body.get("waited_ms").is_none(), "no breakdown for apps");
    assert_eq!(first.await.expect("join").status, 200);
    let log = log_text(&env);
    assert!(log.contains("\"wait_ms\""), "utter's log has the split");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_ms_zero_is_told_busy_at_once() {
    let env = start("ok.gguf").await;
    let other = add_client(&env, "other");
    let first = send_job(&env, &env.token, command_wav(3, 150), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let started = Instant::now();
    let r = transcribe_with_token(&env, &other, &plain_wav(), Some(r#"{"wait_ms": 0}"#)).await;
    assert_error(&r, 429, "busy");
    assert!(started.elapsed() < Duration::from_millis(800));
    let after: u64 = r
        .header("retry-after")
        .and_then(|v| v.parse().ok())
        .expect("Retry-After");
    assert!(after >= 1, "{after}");
    assert_eq!(first.await.expect("join").status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_apps_limit_caps_its_wait() {
    let env = start("ok.gguf").await;
    let other = add_client(&env, "other");
    set_wait(&env, "other", Duration::from_millis(300));
    let first = send_job(&env, &env.token, command_wav(3, 300), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let started = Instant::now();
    let r = transcribe_with_token(&env, &other, &plain_wav(), Some(r#"{"wait_ms": 60000}"#)).await;
    assert_error(&r, 429, "busy");
    let message = r.body["message"].as_str().expect("message");
    assert!(message.contains("wait ran out"), "{message}");
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_secs(2),
        "{took:?}"
    );
    assert!(r.header("retry-after").is_some());
    assert_eq!(env.app.supervisor.queue().queued(), 0, "it left the line");
    assert_eq!(first.await.expect("join").status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_waiting_request_per_app_and_the_line_is_capped() {
    let env = start("ok.gguf").await;
    let b = add_client(&env, "b");
    let c = add_client(&env, "c");
    let first = send_job(&env, &env.token, command_wav(3, 150), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let waiting = send_job(&env, &b, plain_wav(), None);
    wait_for("b waits", || env.app.supervisor.queue().queued() == 1).await;
    let started = Instant::now();
    let again = transcribe_with_token(&env, &b, &plain_wav(), None).await;
    assert_error(&again, 429, "busy");
    let says = |r: &Reply| r.body["message"].as_str().expect("message").to_owned();
    assert!(says(&again).contains("already has a request"), "{again:?}");
    env.app.supervisor.queue().set_max(1);
    let full = transcribe_with_token(&env, &c, &plain_wav(), None).await;
    assert_error(&full, 429, "busy");
    assert!(says(&full).contains("waiting for their turn"), "{full:?}");
    assert!(
        started.elapsed() < Duration::from_millis(800),
        "both at once"
    );
    assert_eq!(waiting.await.expect("join").status, 200);
    assert_eq!(first.await.expect("join").status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_and_status_show_the_line_and_stay_fast() {
    let env = start("ok.gguf").await;
    let b = add_client(&env, "b");
    set_wait(&env, "b", Duration::from_secs(30));
    let first = send_job(&env, &env.token, command_wav(3, 150), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let waiting = send_job(&env, &b, plain_wav(), None);
    wait_for("b waits", || env.app.supervisor.queue().queued() == 1).await;
    let started = Instant::now();
    let h = health(&env).await;
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(h.body["queued"], 1);
    assert_eq!(h.body["busy"], true);
    let st = get(
        &env,
        "/v1/status",
        &format!("Authorization: Bearer {b}\r\n"),
    )
    .await;
    assert_eq!(st.body["queued"], 1);
    assert_eq!(st.body["wait_ms"], 30_000, "the caller's own limit");
    assert_eq!(waiting.await.expect("join").status, 200);
    first.await.expect("join");
    assert_eq!(health(&env).await.body["queued"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_turns_away_the_waiting_requests() {
    let env = start("ok.gguf").await;
    let b = add_client(&env, "b");
    let first = send_job(&env, &env.token, command_wav(3, 300), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let waiting = send_job(&env, &b, plain_wav(), None);
    wait_for("b waits", || env.app.supervisor.queue().queued() == 1).await;
    env.app.supervisor.stop_job();
    assert_error(&waiting.await.expect("join"), 503, "not_ready");
    assert_error(&first.await.expect("join"), 500, "internal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_client_that_hangs_up_leaves_the_line() {
    let env = start("ok.gguf").await;
    let b = add_client(&env, "b");
    let first = send_job(&env, &env.token, command_wav(3, 200), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let waiting = send_job(&env, &b, plain_wav(), None);
    wait_for("b waits", || env.app.supervisor.queue().queued() == 1).await;
    waiting.abort();
    wait_for("b left", || env.app.supervisor.queue().queued() == 0).await;
    assert_eq!(first.await.expect("join").status, 200);
    wait_for("nothing runs", || !env.app.supervisor.snapshot().busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_revoked_while_waiting_is_refused_at_its_turn() {
    let env = start("ok.gguf").await;
    let b = add_client(&env, "b");
    let first = send_job(&env, &env.token, command_wav(3, 150), None);
    wait_for("busy", || env.app.supervisor.snapshot().busy).await;
    let waiting = send_job(&env, &b, plain_wav(), None);
    wait_for("b waits", || env.app.supervisor.queue().queued() == 1).await;
    let store = ClientStore::new(&env.home);
    store.revoke(&"b".parse().expect("name")).expect("revoke");
    env.app
        .tokens
        .store(Arc::new(store.load_all().expect("tokens")));
    assert_error(&waiting.await.expect("join"), 401, "unauthorized");
    assert_eq!(first.await.expect("join").status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_wait_ms_is_bad_options() {
    let env = start("ok.gguf").await;
    for options in [
        r#"{"wait_ms": -1}"#,
        r#"{"wait_ms": "soon"}"#,
        r#"{"wait_ms": 1.5}"#,
    ] {
        let r = transcribe_with_token(&env, &env.token, &plain_wav(), Some(options)).await;
        assert_error(&r, 400, "bad_options");
    }
}

async fn transcribe_with_token(
    env: &Env,
    token: &str,
    audio: &[u8],
    options: Option<&str>,
) -> Reply {
    send_job(env, token, audio.to_vec(), options)
        .await
        .expect("join")
}

// ---------- docs/openapi.json stays true ----------

fn openapi() -> serde_json::Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("openapi.json")).expect("json")
}

fn keys(v: &serde_json::Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().expect("object").keys().cloned().collect();
    k.sort();
    k
}

fn schema<'a>(spec: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    &spec["components"]["schemas"][name]
}

fn required(spec: &serde_json::Value, name: &str) -> Vec<String> {
    let mut r: Vec<String> = schema(spec, name)["required"]
        .as_array()
        .expect("required")
        .iter()
        .map(|v| v.as_str().expect("str").to_owned())
        .collect();
    r.sort();
    r
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_openapi_file_matches_what_utter_answers() {
    let spec = openapi();
    // Every endpoint, with its method.
    let mut paths = Vec::new();
    for (path, ops) in spec["paths"].as_object().expect("paths") {
        for method in keys(ops) {
            paths.push(format!("{method} {path}"));
        }
    }
    paths.sort();
    assert_eq!(
        paths,
        [
            "get /v1/health",
            "get /v1/status",
            "post /v1/transcribe",
            "post /v1/warm"
        ]
    );
    let env = start("ok.gguf").await;
    // A transcription: every field of the reply, no more.
    let done = transcribe(&env, &plain_wav()).await;
    assert_eq!(done.status, 200);
    assert_eq!(
        keys(&done.body),
        keys(&schema(&spec, "Transcription")["properties"])
    );
    assert_eq!(keys(&done.body), required(&spec, "Transcription"));
    // Health after a load: every field but `detail` (only in `error`).
    let h = health(&env).await.body;
    let mut documented = keys(&schema(&spec, "Health")["properties"]);
    documented.retain(|k| k != "detail");
    assert_eq!(keys(&h), documented);
    assert_eq!(keys(&h), required(&spec, "Health"));
    assert_eq!(
        keys(&h["models"][0]),
        keys(&schema(&spec, "Model")["properties"])
    );
    // Status: what the file lists is there (status may hold more, for people).
    let st = get(
        &env,
        "/v1/status",
        &format!("Authorization: Bearer {}\r\n", env.token),
    )
    .await;
    for k in required(&spec, "Status") {
        assert!(st.body.get(&k).is_some(), "status lacks {k}");
    }
    // Warm.
    let w = warm(&env, Some(&env.token)).await;
    assert_eq!(keys(&w.body), keys(&schema(&spec, "Warm")["properties"]));
    // Options: exactly the fields utter reads.
    let options = serde_json::to_value(utter_core::types::RequestOptions::default()).expect("json");
    assert_eq!(
        keys(&options),
        keys(&schema(&spec, "Options")["properties"])
    );
    // Error codes: exactly those a client can get.
    let mut codes: Vec<String> = schema(&spec, "Error")["properties"]["error"]["enum"]
        .as_array()
        .expect("enum")
        .iter()
        .map(|v| v.as_str().expect("str").to_owned())
        .collect();
    codes.sort();
    let mut sent: Vec<String> = utter_core::types::ErrorCode::ALL
        .iter()
        .filter(|c| c.sent_to_clients())
        .map(|c| c.as_str().to_owned())
        .collect();
    sent.sort();
    assert_eq!(codes, sent);
    let refused = transcribe_parts(&env, &[("nothing", b"x")]).await;
    assert_eq!(
        keys(&refused.body),
        keys(&schema(&spec, "Error")["properties"])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_shows_the_graphics_memory_the_worker_reports() {
    let env = start("gpu-200.gguf").await;
    transcribe(&env, &plain_wav()).await;
    let auth = format!("Authorization: Bearer {}\r\n", env.token);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let b = get(&env, "/v1/status", &auth).await.body;
        if b["memory"]["graphics_mb"] == 200 {
            break;
        }
        assert!(Instant::now() < deadline, "{b}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
