//! The daemon as a whole: start-up, reloading and shutdown, in a temporary home with
//! the fake worker.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::task::JoinHandle;
use utter_core::clients::ClientStore;
use utter_core::models::{Entry, Kind};
use utter_core::paths::UtterHome;
use utter_daemon::app_status::{AppStatus, DaemonPhase, Fault};
use utter_daemon::daemon::{
    ControlHandle, DaemonError, DaemonOptions, control, control_with_app, run,
};
use utter_daemon::supervisor::WorkerSpawn;

const MAGIC: i16 = 0x7FAE;

/// Every test model file holds these bytes.
const FAKE: &[u8] = b"fake";
const FAKE_SHA: &str = "b5d54c39e66671c9731b9f471e585d8262cd4f54963f0c93082d8dcf334d4c78";
const ENGINE: &str = "test-engine";
const VAD: &str = "vad.bin";

fn entry(id: &'static str, file: &'static str, kind: Kind) -> Entry {
    Entry {
        id,
        kind,
        name: "Test",
        about: "Test",
        file,
        repo: "r/m",
        commit: "0123456789abcdef0123456789abcdef01234567",
        path: file,
        size: FAKE.len() as u64,
        sha256: FAKE_SHA,
        licence: "Test",
        licence_url: "https://example.com",
        languages: &["en"],
        hints: true,
        live: false,
        silence: Some("vad"),
        needs_silence: false,
        on_cpu: false,
        in_setup: true,
        memory_mb: 1,
        graphics_mb: 0,
        engines: &[ENGINE],
        words_wrong_per_mille: None,
    }
}

/// The test model list.
fn test_models() -> Vec<Entry> {
    vec![
        entry("ok", "ok.gguf", Kind::Speech),
        entry("other", "other.gguf", Kind::Speech),
        entry("gpu", "gpu-3000.gguf", Kind::Speech),
        entry("streaming", "streaming.gguf", Kind::Speech),
        entry("x-fail-load", "x-fail-load.gguf", Kind::Speech),
        entry("slow", "slow-load-3000.gguf", Kind::Speech),
        Entry {
            needs_silence: true,
            ..entry("needs-vad", "needs-vad.gguf", Kind::Speech)
        },
        entry("vad", VAD, Kind::SilenceDetector),
    ]
}

/// Puts a test model file in place the way `utter models download` leaves it: verified
/// and recorded. A new file each time (a new inode), so the daemon sees a change.
fn place(home: &UtterHome, file: &str) {
    let dir = home.models_dir();
    let tmp = dir.join(format!(".{file}.tmp"));
    std::fs::write(&tmp, FAKE).expect("write");
    let mut record = utter_core::verified::hash_file(&tmp, |_| {}).expect("hash");
    assert_eq!(record.sha256, FAKE_SHA);
    file.clone_into(&mut record.file);
    let path = utter_core::verified::path(home);
    let mut verified = utter_core::verified::load(&path);
    verified.set(record);
    utter_core::verified::save(&path, &verified).expect("record");
    std::fs::rename(&tmp, dir.join(file)).expect("rename");
}

struct Home {
    _tmp: tempfile::TempDir,
    home: UtterHome,
    token: String,
}

fn new_home(config: &str, model_file: bool) -> Home {
    let tmp = tempfile::Builder::new()
        .prefix("ud")
        .tempdir_in("/tmp")
        .expect("tempdir");
    let home = UtterHome::at(tmp.path().join("h"));
    home.ensure().expect("home");
    std::fs::write(home.config_file(), config).expect("config");
    if model_file {
        place(&home, "ok.gguf");
    }
    let token = ClientStore::new(&home)
        .add(&"cli".parse().expect("name"))
        .expect("add")
        .as_str()
        .to_owned();
    Home {
        _tmp: tmp,
        home,
        token,
    }
}

fn options(home: &UtterHome) -> DaemonOptions {
    let mut o = DaemonOptions::new(
        home.clone(),
        WorkerSpawn {
            program: env!("CARGO_BIN_EXE_utter-fake-worker").into(),
            args: vec![],
        },
    );
    o.poll = Duration::from_millis(100);
    o.settle = Duration::from_millis(50);
    o.shutdown_grace = Duration::from_secs(5);
    o.crash_cooldown = Duration::from_millis(500);
    o.limit_cap = Some(Duration::from_secs(5));
    o.models = test_models();
    o.engine = ENGINE;
    o.notifier = utter_daemon::notify::Notifier::Off;
    o
}

struct Running {
    handle: ControlHandle,
    task: JoinHandle<Result<(), DaemonError>>,
}

async fn launch(opts: DaemonOptions) -> Running {
    let (handle, ctl) = control();
    let sock = opts.home.socket();
    let task = tokio::spawn(run(opts, ctl));
    wait_until("socket", || sock.exists()).await;
    Running { handle, task }
}

async fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(8);
    while !check() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn http(sock: &Path, head: &str, body: &[u8]) -> (u16, serde_json::Value) {
    let Ok(mut s) = UnixStream::connect(sock).await else {
        return (0, serde_json::Value::Null);
    };
    let _ = s.write_all(head.as_bytes()).await;
    let _ = s.write_all(body).await;
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(15), s.read_to_end(&mut raw)).await;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (h, b) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = h
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, serde_json::from_str(b).unwrap_or_default())
}

async fn health(home: &UtterHome) -> serde_json::Value {
    http(
        &home.socket(),
        "GET /v1/health HTTP/1.1\r\nHost: u\r\n\r\n",
        b"",
    )
    .await
    .1
}

async fn wait_state(home: &UtterHome, state: &str) -> serde_json::Value {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let h = health(home).await;
        if h["state"] == state {
            return h;
        }
        assert!(Instant::now() < until, "never reached {state}: last {h}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

fn command_wav(cmd: i16, arg: i16) -> Vec<u8> {
    let mut s = vec![0i16; 1600];
    s[0] = MAGIC;
    s[1] = cmd;
    s[2] = arg;
    wav(&s)
}

async fn transcribe(home: &UtterHome, token: &str, audio: &[u8]) -> (u16, serde_json::Value) {
    let b = "dAEMONb";
    let mut body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"a.wav\"\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(audio);
    body.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
    let head = format!(
        "POST /v1/transcribe HTTP/1.1\r\nHost: u\r\nAuthorization: Bearer {token}\r\nContent-Type: multipart/form-data; boundary={b}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    http(&home.socket(), &head, &body).await
}

const GOOD: &str = "model = \"ok\"\nkeep_recordings = 3\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_and_serves_health() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    let health = wait_state(&h.home, "ready").await;
    assert_eq!(health["models"][0]["id"], "ok");
    let (status, body) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(status, 200, "{body}");
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
    assert!(!h.home.socket().exists(), "socket removed at shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_model_set_is_error() {
    let h = new_home("", false);
    let d = launch(options(&h.home)).await;
    let health = wait_state(&h.home, "error").await;
    assert!(
        health["detail"]
            .as_str()
            .is_some_and(|s| s.contains("no model")),
        "{health}"
    );
    d.handle.shutdown();
    let _ = d.task.await;
}

/// Waits until the menu's status feed shows `want`.
async fn wait_phase(
    rx: &mut tokio::sync::watch::Receiver<Option<AppStatus>>,
    want: DaemonPhase,
) -> Vec<DaemonPhase> {
    let mut seen = Vec::new();
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = rx.borrow_and_update().clone() {
            if seen.last() != Some(&status.phase) {
                seen.push(status.phase.clone());
            }
            if status.phase == want {
                return seen;
            }
        }
        let left = until.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.changed()).await {
            Ok(Ok(())) => {}
            other => panic!("no {want:?} (seen {seen:?}): {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_menu_status_follows_the_daemon_and_ends_with_stopping() {
    let h = new_home(GOOD, true);
    let (handle, ctl, link) = control_with_app();
    let mut rx = link.status;
    // A long settings poll, so only the change signals can move the status along.
    let mut o = options(&h.home);
    o.poll = Duration::from_secs(60);
    let task = tokio::spawn(run(o, ctl));
    wait_phase(&mut rx, DaemonPhase::Ready).await;
    let job = tokio::spawn({
        let home = h.home.clone();
        let token = h.token.clone();
        async move { transcribe(&home, &token, &command_wav(3, 50)).await }
    });
    wait_phase(&mut rx, DaemonPhase::Busy).await;
    assert_eq!(job.await.expect("join").0, 200);
    wait_phase(&mut rx, DaemonPhase::Ready).await;
    handle.shutdown();
    wait_phase(&mut rx, DaemonPhase::Stopping).await;
    task.await.expect("join").expect("clean exit");
    assert!(rx.changed().await.is_err(), "nothing after Stopping");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_menu_status_shows_an_error_with_its_reason() {
    let h = new_home("model = \"ok\"\nkeep_recordings = 11\n", true);
    let (handle, ctl, link) = control_with_app();
    let mut rx = link.status;
    let task = tokio::spawn(run(options(&h.home), ctl));
    wait_phase(&mut rx, DaemonPhase::Error(Fault::Settings)).await;
    handle.shutdown();
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_without_the_lock_never_sends_a_status() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    let (_handle, ctl, link) = control_with_app();
    let mut rx = link.status;
    let second = run(options(&h.home), ctl).await;
    assert!(matches!(second, Err(DaemonError::AlreadyRunning { .. })));
    assert!(rx.borrow_and_update().is_none());
    assert!(
        rx.changed().await.is_err(),
        "the sender is gone, never having sent"
    );
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_daemon_refused() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    let (_handle, ctl) = control();
    let second = run(options(&h.home), ctl).await;
    assert!(
        matches!(second, Err(DaemonError::AlreadyRunning { .. })),
        "{second:?}"
    );
    assert_eq!(wait_state(&h.home, "ready").await["state"], "ready");
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_socket_replaced() {
    let h = new_home(GOOD, true);
    std::fs::write(h.home.socket(), b"left over").expect("stale");
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_config_is_error_then_fixed_file_recovers() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    std::fs::write(
        h.home.config_file(),
        "model = \"ok\"\nkeep_recordings = 11\n",
    )
    .expect("bad");
    let err = wait_state(&h.home, "error").await;
    assert_eq!(
        err["detail"],
        "config.toml line 2: keep_recordings must be 0 to 10"
    );
    let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 1600])).await;
    assert_eq!(status, 503);
    std::fs::write(h.home.config_file(), GOOD).expect("fixed");
    wait_state(&h.home, "ready").await;
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emptied_config_is_error_not_defaults() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    std::fs::write(h.home.config_file(), "").expect("emptied");
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("emptied")),
        "{err}"
    );
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_reloads_clients() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let fresh = ClientStore::new(&h.home)
        .add(&"second".parse().expect("name"))
        .expect("add")
        .as_str()
        .to_owned();
    d.handle.reload();
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (status, _) = transcribe(&h.home, &fresh, &wav(&[0; 1600])).await;
        if status == 200 {
            break;
        }
        assert!(Instant::now() < until, "new token never worked: {status}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleted_token_revoked_by_poll() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    ClientStore::new(&h.home)
        .revoke(&"cli".parse().expect("name"))
        .expect("revoke");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 1600])).await;
        if status == 401 {
            break;
        }
        assert!(Instant::now() < until, "revoked token kept working");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreadable_clients_dir_keeps_tokens() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let dir = h.home.clients_dir();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    d.handle.reload();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 1600])).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    assert_eq!(status, 200, "old tokens kept");
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_model_file_error_then_recovers() {
    let h = new_home(GOOD, false);
    let d = launch(options(&h.home)).await;
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("model file is missing")),
        "{err}"
    );
    place(&h.home, "ok.gguf");
    wait_state(&h.home, "ready").await;
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_change_applies() {
    let h = new_home(GOOD, true);
    place(&h.home, "other.gguf");
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    std::fs::write(h.home.config_file(), "model = \"other\"\n").expect("switch");
    let until = Instant::now() + Duration::from_secs(5);
    while health(&h.home).await["models"][0]["id"] != "other" {
        assert!(Instant::now() < until, "model never switched");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_waits_for_job() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let job = tokio::spawn({
        let home = h.home.clone();
        let token = h.token.clone();
        async move { transcribe(&home, &token, &command_wav(3, 50)).await }
    });
    wait_until_busy(&h.home).await;
    d.handle.shutdown();
    let (status, body) = job.await.expect("join");
    assert_eq!(status, 200, "{body}");
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_requests_sent_together_still_give_the_job_its_grace() {
    // Two Quit clicks, or Quit and `utter stop`, arriving before utter is stopping.
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let job = tokio::spawn({
        let home = h.home.clone();
        let token = h.token.clone();
        async move { transcribe(&home, &token, &command_wav(3, 50)).await }
    });
    wait_until_busy(&h.home).await;
    d.handle.shutdown();
    d.handle.shutdown();
    let (status, body) = job.await.expect("join");
    assert_eq!(status, 200, "{body}");
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_aborts_after_grace_with_503() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.shutdown_grace = Duration::from_millis(300);
    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    let job = tokio::spawn({
        let home = h.home.clone();
        let token = h.token.clone();
        async move { transcribe(&home, &token, &command_wav(2, 0)).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    d.handle.shutdown();
    let (status, body) = job.await.expect("join");
    assert_eq!(status, 503, "{body}");
    d.task.await.expect("join").expect("clean exit");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_home_refused() {
    let h = new_home(GOOD, true);
    std::fs::set_permissions(h.home.root(), std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let (_handle, ctl) = control();
    let r = run(options(&h.home), ctl).await;
    assert!(matches!(r, Err(DaemonError::Home(_))), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socket_path_too_long_is_clear_error() {
    let tmp = tempfile::tempdir_in("/tmp").expect("tempdir");
    let deep: PathBuf = tmp.path().join("a".repeat(100));
    let home = UtterHome::at(deep);
    let (_handle, ctl) = control();
    let r = run(options(&home), ctl).await;
    assert!(
        matches!(r, Err(DaemonError::SocketPathTooLong { .. })),
        "{r:?}"
    );
}

#[test]
fn real_sighup_and_sigterm() {
    let h = new_home(GOOD, true);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_utter-test-daemon"))
        .arg(h.home.root())
        .stdin(std::process::Stdio::null())
        .spawn()
        .expect("spawn test daemon");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        wait_until("socket", || h.home.socket().exists()).await;
        wait_state(&h.home, "ready").await;
        let fresh = ClientStore::new(&h.home)
            .add(&"second".parse().expect("name"))
            .expect("add")
            .as_str()
            .to_owned();
        let pid = rustix::process::Pid::from_raw(child.id() as i32).expect("pid");
        rustix::process::kill_process(pid, rustix::process::Signal::HUP).expect("hup");
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let (status, _) = transcribe(&h.home, &fresh, &wav(&[0; 1600])).await;
            if status == 200 {
                break;
            }
            assert!(Instant::now() < until, "SIGHUP did not reload: {status}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).expect("term");
    });
    let status = child.wait().expect("wait");
    assert!(status.success(), "{status:?}");
    assert!(!h.home.socket().exists());
}

#[test]
fn sigusr1_stops_the_running_job_and_utter_carries_on() {
    let h = new_home(GOOD, true);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_utter-test-daemon"))
        .arg(h.home.root())
        .stdin(std::process::Stdio::null())
        .spawn()
        .expect("spawn test daemon");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        wait_until("socket", || h.home.socket().exists()).await;
        wait_state(&h.home, "ready").await;
        let job = tokio::spawn({
            let home = h.home.clone();
            let token = h.token.clone();
            async move { transcribe(&home, &token, &command_wav(3, 1000)).await }
        });
        // The job sleeps 10 s in the fake engine; give it time to start.
        tokio::time::sleep(Duration::from_millis(800)).await;
        let pid = rustix::process::Pid::from_raw(child.id() as i32).expect("pid");
        let sent = Instant::now();
        rustix::process::kill_process(pid, rustix::process::Signal::USR1).expect("usr1");
        let (status, body) = job.await.expect("join");
        assert!(sent.elapsed() < Duration::from_secs(3), "stopped at once");
        assert_eq!(status, 500, "{body}");
        assert_eq!(body["error"], "internal");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("stopped from the command line")),
            "{body}"
        );
        assert_eq!(health(&h.home).await["state"], "ready");
        let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 1600])).await;
        assert_eq!(status, 200, "the next request works");
        let log = std::fs::read_to_string(h.home.logs_dir().join("utter.log")).unwrap_or_default();
        assert!(log.contains("\"job_stop_requested\""), "{log}");
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).expect("term");
    });
    assert!(child.wait().expect("wait").success());
}

#[test]
fn curl_transcribes_through_fake_engine() {
    let h = new_home(GOOD, true);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_utter-test-daemon"))
        .arg(h.home.root())
        .stdin(std::process::Stdio::null())
        .spawn()
        .expect("spawn test daemon");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        wait_until("socket", || h.home.socket().exists()).await;
        wait_state(&h.home, "ready").await;
    });
    let clip = h.home.root().join("clip.wav");
    std::fs::write(&clip, wav(&[0; 16_000])).expect("clip");
    let out = std::process::Command::new("/usr/bin/curl")
        .arg("--silent")
        .arg("--unix-socket")
        .arg(h.home.socket())
        .arg("-H")
        .arg(format!("Authorization: Bearer {}", h.token))
        .arg("-F")
        .arg(format!("audio=@{}", clip.display()))
        .arg("http://utter/v1/transcribe")
        .output()
        .expect("curl");
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(body["raw"], "fake transcript of 1000 ms", "{body}");
    let pid = rustix::process::Pid::from_raw(child.id() as i32).expect("pid");
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).expect("term");
    assert!(child.wait().expect("wait").success());
}

// ---------- final review fixes ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unload_off_warms_model_at_start() {
    let h = new_home("model = \"ok\"\nidle_unload_minutes = 0\n", true);
    let d = launch(options(&h.home)).await;
    let until = Instant::now() + Duration::from_secs(5);
    while health(&h.home).await["models"][0]["loaded"] != true {
        assert!(Instant::now() < until, "model never warmed");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

fn seed_history(home: &UtterHome, n: usize) {
    for _ in 0..n {
        let id = utter_core::ids::new_id();
        let dir = home.history_dir();
        std::fs::write(dir.join(format!("{}.wav", id.as_str())), b"w").expect("wav");
        let entry = br#"{"schema":2,"source":"dictation","raw":"x"}"#;
        std::fs::write(dir.join(format!("{}.json", id.as_str())), entry).expect("json");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn history_len(home: &UtterHome) -> usize {
    utter_daemon::history::list(&home.history_dir())
        .expect("list")
        .len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_settings_at_start_do_not_prune_history() {
    let h = new_home("model = \"ok\"\nkeep_recordings = 11\n", true);
    seed_history(&h.home, 8);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "error").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    d.handle.shutdown();
    let _ = d.task.await;
    assert_eq!(history_len(&h.home), 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn token_rewritten_in_place_is_picked_up() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let path = h.home.clients_dir().join("cli.token");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    std::fs::write(&path, "a".repeat(64)).expect("rewrite in place");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 1600])).await;
        if status == 401 {
            break;
        }
        assert!(Instant::now() < until, "old token still accepted");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (status, _) = transcribe(&h.home, &"a".repeat(64), &wav(&[0; 1600])).await;
    assert_eq!(status, 200);
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsafe_home_error_clears_when_fixed() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let root = h.home.root().to_path_buf();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("unsafe permissions")),
        "{err}"
    );
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    wait_state(&h.home, "ready").await;
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_is_visible_before_settings_load() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.settle = Duration::from_millis(600);
    let (handle, ctl) = control();
    let sock = o.home.socket();
    let task = tokio::spawn(run(o, ctl));
    wait_until("socket", || sock.exists()).await;
    assert_eq!(health(&h.home).await["state"], "starting");
    let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 1600])).await;
    assert_eq!(status, 503);
    wait_state(&h.home, "ready").await;
    handle.shutdown();
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn half_saved_config_never_shows_error() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    // The real wait: a busy machine can stretch the 10 ms below past a shorter one.
    o.settle = Duration::from_millis(200);
    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    let cfg = h.home.config_file();
    let writer = std::thread::spawn(move || {
        for _ in 0..5 {
            std::fs::write(&cfg, "model = \"ok\"\nkeep_recordings = ").expect("half");
            std::thread::sleep(Duration::from_millis(10));
            std::fs::write(&cfg, "model = \"ok\"\nkeep_recordings = 2\n").expect("full");
            std::thread::sleep(Duration::from_millis(400));
        }
    });
    let until = Instant::now() + Duration::from_millis(2200);
    while Instant::now() < until {
        assert_eq!(health(&h.home).await["state"], "ready");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    writer.join().expect("join");
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silence_detector_file_is_picked_up_and_dropped() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let (status, body) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["trimmed"], false, "no detector yet: {body}");

    let vad = h.home.models_dir().join(VAD);
    std::fs::write(&vad, FAKE).expect("vad");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (_, body) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(
        body["trimmed"], false,
        "an unverified detector is not used: {body}"
    );
    std::fs::remove_file(&vad).expect("remove unverified");
    place(&h.home, VAD);
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (_, body) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
        if body["trimmed"] == true {
            break;
        }
        assert!(Instant::now() < until, "detector never picked up: {body}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    std::fs::remove_file(&vad).expect("remove");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (_, body) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
        if body["trimmed"] == false {
            break;
        }
        assert!(Instant::now() < until, "removal never noticed: {body}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(wait_state(&h.home, "ready").await["state"], "ready");
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_that_needs_its_silence_detector_waits_for_it() {
    let h = new_home(&GOOD.replace("\"ok\"", "\"needs-vad\""), false);
    place(&h.home, "needs-vad.gguf");
    let d = launch(options(&h.home)).await;
    let health = wait_state(&h.home, "error").await;
    let detail = health["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("silence detector") && detail.contains("utter models download needs-vad"),
        "{health}"
    );
    place(&h.home, VAD);
    wait_state(&h.home, "ready").await;
    let (_, body) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(body["trimmed"], true, "{body}");
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_unloads_after_the_configured_idle_minutes() {
    let h = new_home(&format!("{GOOD}idle_unload_minutes = 2\n"), true);
    let mut o = options(&h.home);
    o.idle_minute = Duration::from_millis(150);
    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(status, 200);
    assert_eq!(health(&h.home).await["models"][0]["loaded"], true);
    let until = Instant::now() + Duration::from_secs(5);
    while health(&h.home).await["models"][0]["loaded"] != false {
        assert!(Instant::now() < until, "never unloaded");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(health(&h.home).await["state"], "ready");
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unload_off_reloads_after_a_timed_out_job() {
    let h = new_home(&format!("{GOOD}idle_unload_minutes = 0\n"), true);
    let mut o = options(&h.home);
    o.limit_cap = Some(Duration::from_millis(300));
    let d = launch(o).await;
    let until = Instant::now() + Duration::from_secs(5);
    while health(&h.home).await["models"][0]["loaded"] != true {
        assert!(Instant::now() < until, "never warmed at start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (status, _) = transcribe(&h.home, &h.token, &command_wav(2, 0)).await;
    assert_eq!(status, 504);
    let until = Instant::now() + Duration::from_secs(5);
    while health(&h.home).await["models"][0]["loaded"] != true {
        assert!(
            Instant::now() < until,
            "not loaded again after the time-out"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_retries_a_model_that_failed_to_load() {
    let h = new_home("model = \"x-fail-load\"\n", false);
    place(&h.home, "x-fail-load.gguf");
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(status, 503);
    assert_eq!(health(&h.home).await["state"], "error");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        health(&h.home).await["state"],
        "error",
        "polls alone do not retry"
    );
    d.handle.reload();
    wait_state(&h.home, "ready").await;
    d.handle.shutdown();
    let _ = d.task.await;
}

fn self_test_clips(cmd: i16) -> std::sync::Arc<utter_daemon::selftest::Clips> {
    self_test_clips_with(cmd, 0, 2, 3)
}

fn self_test_clips_with(
    cmd: i16,
    arg: i16,
    short_s: usize,
    long_s: usize,
) -> std::sync::Arc<utter_daemon::selftest::Clips> {
    let clip = |seconds: usize| {
        let mut s = vec![0i16; seconds * 16_000];
        s[0] = MAGIC;
        s[1] = cmd;
        s[2] = arg;
        utter_daemon::selftest::Clip {
            wav: wav(&s).into(),
            text: vec!["word"; seconds].join(" "),
        }
    };
    std::sync::Arc::new(utter_daemon::selftest::Clips {
        short: clip(short_s),
        long: clip(long_s),
    })
}

fn log_count(home: &UtterHome, needle: &str) -> usize {
    std::fs::read_to_string(home.logs_dir().join("utter.log"))
        .unwrap_or_default()
        .matches(needle)
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn self_test_runs_once_per_build_and_model_file() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips(10));
    let d = launch(o.clone()).await;
    let until = Instant::now() + Duration::from_secs(10);
    while log_count(&h.home, "\"self_test_done\"") == 0 {
        assert!(Instant::now() < until, "self-test never ran");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(log_count(&h.home, "\"result\":\"passed\""), 1);
    let speed = h.home.state_dir().join("speed-ok.json");
    wait_until("speed file", || speed.exists()).await;
    let saved = std::fs::read_to_string(&speed).expect("speed file");
    assert!(saved.contains(utter_core::BUILD_ID), "{saved}");
    assert_eq!(health(&h.home).await["state"], "ready");
    d.handle.shutdown();
    let _ = d.task.await;

    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        log_count(&h.home, "\"self_test_done\""),
        1,
        "a plain restart does not run it again"
    );
    place(&h.home, "ok.gguf");
    let until = Instant::now() + Duration::from_secs(10);
    while log_count(&h.home, "\"self_test_done\"") < 2 {
        assert!(
            Instant::now() < until,
            "a replaced model file is tested again"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_self_test_text_is_an_error_and_is_not_saved() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips(11));
    let d = launch(o).await;
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("self-test")),
        "{err}"
    );
    assert_eq!(log_count(&h.home, "\"result\":\"wrong_text\""), 1);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        log_count(&h.home, "\"self_test_done\""),
        1,
        "not retried by polls"
    );
    let saved =
        std::fs::read_to_string(h.home.state_dir().join("speed-ok.json")).unwrap_or_default();
    assert!(!saved.contains(utter_core::BUILD_ID), "{saved}");
    d.handle.reload();
    let until = Instant::now() + Duration::from_secs(10);
    while log_count(&h.home, "\"self_test_done\"") < 2 {
        assert!(Instant::now() < until, "utter reload runs it again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_over_the_memory_limit_is_ended() {
    let h = new_home(
        &format!("{GOOD}memory_target_mb = 60\nmemory_limit_mb = 120\n"),
        true,
    );
    let mut o = options(&h.home);
    o.memory_poll = Duration::from_millis(50);
    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    let (status, body) = transcribe(&h.home, &h.token, &command_wav(6, 300)).await;
    // Ended mid-job (a clean 500) or right after it.
    assert!(status == 500 || status == 200, "{status} {body}");
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("memory limit")),
        "{err}"
    );
    assert!(log_count(&h.home, "\"memory_limit\"") >= 1);
    assert!(log_count(&h.home, "\"pressure_changed\"") >= 1);
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_whose_graphics_memory_runs_away_is_ended() {
    // The fake reports 3000 MB of graphics memory; its own footprint is tiny.
    let h = new_home(
        "model = \"gpu\"\nmemory_target_mb = 500\nmemory_limit_mb = 1000\n",
        false,
    );
    place(&h.home, "gpu-3000.gguf");
    let mut o = options(&h.home);
    o.memory_poll = Duration::from_millis(50);
    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    let (status, body) = transcribe(&h.home, &h.token, &command_wav(6, 1)).await;
    assert!(status == 500 || status == 200, "{status} {body}");
    // The log, not the state: the error state lasts only the 500 ms cool-down here,
    // short enough to miss on a busy machine.
    let until = Instant::now() + Duration::from_secs(10);
    while log_count(&h.home, "\"memory_limit\"") < 1 {
        assert!(Instant::now() < until, "the worker is ended for memory");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(log_count(&h.home, "\"memory_over_limit\"") >= 1);
    assert!(log_count(&h.home, "\"graphics_mb\":3000") >= 1);
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transcribe_done_carries_peak_memory_and_pressure() {
    let h = new_home(GOOD, true);
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(status, 200);
    let until = Instant::now() + Duration::from_secs(5);
    let line = loop {
        let text = std::fs::read_to_string(h.home.logs_dir().join("utter.log")).unwrap_or_default();
        if let Some(l) = text.lines().find(|l| l.contains("\"transcribe_done\"")) {
            break l.to_owned();
        }
        assert!(Instant::now() < until, "no transcribe_done");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(line.contains("\"peak_mb\":"), "{line}");
    assert!(line.contains("\"pressure\":\""), "{line}");
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_self_test_counts_without_its_speed() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    // 1 s clips, 1.4 s per job: the long run is 5 s of audio in 1.4 s, a rate of 0.28.
    o.selftest = Some(self_test_clips_with(10, 140, 1, 1));
    o.self_test_retry = Duration::from_millis(300);
    let d = launch(o).await;
    wait_for_log(&h.home, "\"result\":\"slow\"").await;
    let saved =
        std::fs::read_to_string(h.home.state_dir().join("speed-ok.json")).unwrap_or_default();
    assert!(
        saved.contains(utter_core::BUILD_ID) && saved.contains("\"long_rate\":null"),
        "{saved}"
    );
    assert_eq!(
        health(&h.home).await["state"],
        "ready",
        "slow is not an error"
    );
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(log_count(&h.home, "\"self_test_done\""), 1, "not again");
    d.handle.shutdown();
    let _ = d.task.await;
}

async fn wait_for_log(home: &UtterHome, needle: &str) {
    let until = Instant::now() + Duration::from_secs(20);
    while log_count(home, needle) < 1 {
        assert!(Instant::now() < until, "never logged {needle}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Every model is tested once, also when the user goes back and forth.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn going_back_to_a_tested_model_does_not_test_it_again() {
    let h = new_home(GOOD, true);
    place(&h.home, "other.gguf");
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips(10));
    let d = launch(o).await;
    let done = "\"self_test_done\"";
    let wait_done = async |n: usize| {
        let until = Instant::now() + Duration::from_secs(20);
        while log_count(&h.home, done) < n {
            assert!(Instant::now() < until, "self-test {n} never ran");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    wait_done(1).await;
    for (model, tests) in [("other", 2), ("ok", 2), ("other", 2)] {
        std::fs::write(h.home.config_file(), GOOD.replace("ok", model)).expect("switch");
        wait_done(tests).await;
        let until = Instant::now() + Duration::from_secs(8);
        while health(&h.home).await["models"][0]["id"] != model {
            assert!(Instant::now() < until, "still not {model}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(log_count(&h.home, done), tests, "{model}");
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

/// The menu bar app is told of a self-test, and whether dictation waits for it: only
/// while this model file never passed here, and not after the test was stopped once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_knows_whether_dictation_waits_for_the_self_test() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips_with(3, 1000, 1, 1));
    o.self_test_retry = Duration::from_millis(500);
    let (d, link) = launch_with_app(o).await;
    let checking = || link.status.borrow().as_ref().and_then(|s| s.checking);
    wait_until("the first test", || checking() == Some(true)).await;
    assert_eq!(health(&h.home).await["state"], "loading");
    dictate(&link, &[0; 16_000]).await.expect("dictated");
    wait_until("it is over", || checking().is_none()).await;
    wait_until("the next one", || checking() == Some(false)).await;
    d.handle.shutdown();
    let _ = d.task.await;
}

/// After an update, the model was tested by the build before: dictation does not wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_an_update_dictation_does_not_wait_for_the_self_test() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips(10));
    let d = launch(o).await;
    wait_for_log(&h.home, "\"result\":\"passed\"").await;
    d.handle.shutdown();
    let _ = d.task.await;
    let file = h.home.state_dir().join("speed-ok.json");
    let saved = std::fs::read_to_string(&file).expect("saved");
    assert!(saved.contains(utter_core::BUILD_ID), "{saved}");
    std::fs::write(&file, saved.replace(utter_core::BUILD_ID, "older")).expect("write");
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips_with(3, 1000, 1, 1));
    let (d, link) = launch_with_app(o).await;
    let checking = || link.status.borrow().as_ref().and_then(|s| s.checking);
    wait_until("the test", || checking().is_some()).await;
    assert_eq!(checking(), Some(false));
    d.handle.shutdown();
    let _ = d.task.await;
}

/// A change of model does not wait for the old model's self-test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_model_stops_the_self_test() {
    let h = new_home(GOOD, true);
    place(&h.home, "other.gguf");
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips_with(3, 1000, 1, 1));
    let d = launch(o).await;
    wait_state(&h.home, "loading").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(h.home.config_file(), GOOD.replace("ok", "other")).expect("switch");
    let until = Instant::now() + Duration::from_secs(5);
    while health(&h.home).await["models"][0]["id"] != "other" {
        assert!(Instant::now() < until, "waited for the test");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

/// Entering `error` shows one notification (here: a broken settings file); staying in
/// it, or the same problem again soon, shows none; `notifications = false` silences it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entering_error_notifies_once() {
    let h = new_home(GOOD, true);
    let shown = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mut o = options(&h.home);
    o.notifier = utter_daemon::notify::Notifier::Custom({
        let shown = shown.clone();
        Arc::new(move |t: &str| shown.lock().expect("lock").push(t.to_owned()))
    });
    o.notify_every = Duration::from_millis(50);
    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    std::fs::write(h.home.config_file(), "keep_recordings = 99\n").expect("bad");
    wait_state(&h.home, "error").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    std::fs::write(h.home.config_file(), GOOD).expect("good");
    wait_state(&h.home, "ready").await;
    std::fs::write(h.home.config_file(), "keep_recordings = 99\n").expect("bad again");
    wait_state(&h.home, "error").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let texts = shown.lock().expect("lock").clone();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains("keep_recordings"), "{texts:?}");
    std::fs::write(
        h.home.config_file(),
        format!("{GOOD}notifications = false\n"),
    )
    .expect("off");
    wait_state(&h.home, "ready").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::remove_file(h.home.models_dir().join("ok.gguf")).expect("model gone");
    wait_state(&h.home, "error").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(shown.lock().expect("lock").len(), 1, "the setting is off");
    d.handle.shutdown();
    let _ = d.task.await;
}

/// Shutting down while a job runs is not a problem to report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_with_a_job_running_does_not_notify() {
    let h = new_home(GOOD, true);
    let shown = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mut o = options(&h.home);
    o.notifier = utter_daemon::notify::Notifier::Custom({
        let shown = shown.clone();
        Arc::new(move |t: &str| shown.lock().expect("lock").push(t.to_owned()))
    });
    o.notify_every = Duration::from_millis(20);
    let d = launch(o).await;
    wait_state(&h.home, "ready").await;
    let job = tokio::spawn({
        let (home, token) = (h.home.clone(), h.token.clone());
        async move { transcribe(&home, &token, &command_wav(3, 100)).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    d.handle.shutdown();
    let _ = job.await;
    let _ = d.task.await;
    assert!(shown.lock().expect("lock").is_empty(), "{:?}", shown.lock());
}

/// A self-test stopped from the command line is not an error and runs again later (not
/// at once: the stop freed the model's memory on purpose).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_self_test_runs_again_later() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips_with(10, 140, 1, 1));
    o.self_test_retry = Duration::from_millis(1500);
    let d = launch(o).await;
    wait_state(&h.home, "loading").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    d.handle.stop_job();
    let until = Instant::now() + Duration::from_secs(10);
    while log_count(&h.home, "\"result\":\"stopped\"") < 1 {
        assert!(Instant::now() < until, "no stopped self-test");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(health(&h.home).await["state"], "ready", "not an error");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        log_count(&h.home, "\"self_test_done\""),
        1,
        "not again at once"
    );
    let until = Instant::now() + Duration::from_secs(20);
    while log_count(&h.home, "\"self_test_done\"") < 2 {
        assert!(Instant::now() < until, "stopped self-test not retried");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

/// The self-test holds the model for up to minutes on a busy Mac, right after an update:
/// a dictation stops it instead of waiting, and it runs again later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_does_not_wait_for_the_self_test() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    // 10 s for each clip.
    o.selftest = Some(self_test_clips_with(3, 1000, 1, 1));
    o.self_test_retry = Duration::from_millis(1500);
    let (d, link) = launch_with_app(o).await;
    wait_state(&h.home, "loading").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = Instant::now();
    let done = dictate(&link, &[0; 16_000]).await.expect("dictated");
    assert_eq!(done.text, "fake transcript of 1000 ms");
    assert!(
        asked.elapsed() < Duration::from_secs(3),
        "waited {:?}",
        asked.elapsed()
    );
    assert_eq!(log_count(&h.home, "\"result\":\"gave_way\""), 1);
    assert_eq!(
        log_count(&h.home, "\"worker_exited\""),
        0,
        "the model stays loaded"
    );
    assert_eq!(health(&h.home).await["state"], "ready", "not again at once");
    wait_state(&h.home, "loading").await;
    d.handle.shutdown();
    let _ = d.task.await;
}

/// The key going down is enough, so the model is free by the time it is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn holding_the_key_stops_the_self_test() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips_with(3, 1000, 1, 1));
    let (d, link) = launch_with_app(o).await;
    wait_state(&h.home, "loading").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    link.dictation
        .send(utter_daemon::dictation::DictationMsg::Warm)
        .await
        .expect("warm");
    let until = Instant::now() + Duration::from_secs(3);
    while log_count(&h.home, "\"result\":\"gave_way\"") < 1 {
        assert!(Instant::now() < until, "the self-test went on");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(health(&h.home).await["state"], "ready");
    d.handle.shutdown();
    let _ = d.task.await;
}

/// A model that failed its self-test stays in `error` when only the silence detector
/// changes (the self-test runs untrimmed, so its verdict stands); a replaced model file
/// is tested again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_self_test_stays_until_the_model_file_changes() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.selftest = Some(self_test_clips(11));
    let d = launch(o).await;
    wait_state(&h.home, "error").await;
    place(&h.home, VAD);
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        assert_eq!(
            health(&h.home).await["state"],
            "error",
            "a failed model must not be served"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(log_count(&h.home, "\"result\":\"wrong_text\""), 1);
    place(&h.home, "ok.gguf");
    let until = Instant::now() + Duration::from_secs(10);
    while log_count(&h.home, "\"result\":\"wrong_text\"") < 2 {
        assert!(Instant::now() < until, "a new model file is tested");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    wait_state(&h.home, "error").await;
    d.handle.shutdown();
    let _ = d.task.await;
}

/// Only a listed model that `utter models download` verified loads (spec 17d, M5-b).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_listed_verified_model_loads() {
    let h = new_home(GOOD, false);
    std::fs::write(h.home.models_dir().join("ok.gguf"), FAKE).expect("hand-placed file");
    let d = launch(options(&h.home)).await;
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("not checked; run `utter models download ok`")),
        "{err}"
    );
    // The log is written by a thread of its own, so its line may come after the state.
    let refusals = || log_count(&h.home, "\"reason\":\"not_verified\"");
    wait_until("the refusal in the log", || refusals() > 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        refusals(),
        1,
        "logged once, not at every look at the folder"
    );
    let (status, _) = transcribe(&h.home, &h.token, &wav(&[0; 16_000])).await;
    assert_eq!(status, 503, "an unverified file is never loaded");
    std::fs::remove_file(h.home.models_dir().join("ok.gguf")).expect("remove");
    place(&h.home, "ok.gguf");
    wait_state(&h.home, "ready").await;

    std::fs::write(h.home.models_dir().join("ok.gguf"), b"evil").expect("tamper");
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("changed")),
        "{err}"
    );

    std::fs::write(h.home.config_file(), "model = \"stranger\"\n").expect("switch");
    std::fs::write(h.home.models_dir().join("stranger.gguf"), FAKE).expect("file");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let health = health(&h.home).await;
        if health["detail"]
            .as_str()
            .is_some_and(|s| s.contains("not a model utter knows"))
        {
            break;
        }
        assert!(Instant::now() < until, "{health}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    d.handle.shutdown();
    let _ = d.task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_not_tested_with_this_engine_is_refused() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.engine = "some later engine";
    let d = launch(o).await;
    let err = wait_state(&h.home, "error").await;
    assert!(
        err["detail"]
            .as_str()
            .is_some_and(|s| s.contains("needs another version of utter")),
        "{err}"
    );
    d.handle.shutdown();
    let _ = d.task.await;
}

/// A stand-in for sandbox-exec: the probe gets `answer`; a worker runs unsandboxed.
fn sandbox_stand_in(h: &Home, answer: &str) -> utter_daemon::sandbox::Setup {
    use std::os::unix::fs::PermissionsExt;
    let dir = h.home.root().join("state");
    let answer_file = dir.join("answer");
    std::fs::write(&answer_file, answer).expect("answer");
    let fake = dir.join("fake-sandbox-exec");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\ncase \"$*\" in *--sandbox-probe) cat > /dev/null; cat '{}'; exit 0;; esac\nshift 2\nwhile [ \"$1\" = -D ]; do shift 2; done\nexec \"$@\"\n",
            answer_file.display()
        ),
    )
    .expect("fake");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    utter_daemon::sandbox::Setup {
        exe: env!("CARGO_BIN_EXE_utter-fake-worker").into(),
        models: h.home.models_dir(),
        cache_root: Some(dir),
        sandbox_exec: fake,
    }
}

const WARM: &str = "model = \"ok\"\nidle_unload_minutes = 0\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leaking_sandbox_is_an_error_and_logged_by_its_first_leak() {
    let h = new_home(WARM, true);
    let mut o = options(&h.home);
    o.sandbox = Some(sandbox_stand_in(&h, "canary\trefused\ntcp\tallowed\n"));
    let d = launch(o).await;
    let health = wait_state(&h.home, "error").await;
    assert!(
        health["detail"]
            .as_str()
            .is_some_and(|d| d.contains("sandbox")),
        "{health}"
    );
    assert_eq!(
        log_count(
            &h.home,
            r#""event":"sandbox_checked","result":"leaked","first":"tcp""#
        ),
        1
    );
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_the_sandbox_off_and_on_reloads_a_model_kept_in_memory() {
    let h = new_home(WARM, true);
    let mut o = options(&h.home);
    o.sandbox = Some(sandbox_stand_in(&h, utter_daemon::sandbox::EXPECTED));
    let d = launch(o).await;
    let loads = |n: usize| {
        let home = h.home.clone();
        async move {
            let until = Instant::now() + Duration::from_secs(8);
            while log_count(&home, r#""event":"model_loaded""#) < n {
                assert!(Instant::now() < until, "never loaded {n} times");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    loads(1).await;
    assert_eq!(
        log_count(&h.home, r#""event":"sandbox_checked","result":"passed""#),
        1,
        "checked before the first worker"
    );
    std::fs::write(
        h.home.config_file(),
        format!("{WARM}worker_sandbox = false\n"),
    )
    .expect("cfg");
    loads(2).await;
    std::fs::write(h.home.config_file(), WARM).expect("cfg");
    loads(3).await;
    assert_eq!(
        log_count(&h.home, r#""event":"sandbox_checked","result":"passed""#),
        2,
        "checked again when turned back on"
    );
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

async fn launch_with_app(opts: DaemonOptions) -> (Running, utter_daemon::daemon::AppLink) {
    let (handle, ctl, link) = utter_daemon::daemon::control_with_app();
    let sock = opts.home.socket();
    let task = tokio::spawn(run(opts, ctl));
    wait_until("socket", || sock.exists()).await;
    (Running { handle, task }, link)
}

async fn app_ready(link: &utter_daemon::daemon::AppLink) {
    wait_until("ready", || {
        link.status
            .borrow()
            .as_ref()
            .is_some_and(|s| s.phase == DaemonPhase::Ready)
    })
    .await;
}

async fn dictate(
    link: &utter_daemon::daemon::AppLink,
    samples: &[i16],
) -> Result<utter_daemon::dictation::Dictated, utter_daemon::dictation::DictationError> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    link.dictation
        .send(utter_daemon::dictation::DictationMsg::Transcribe {
            audio: Arc::from(wav(samples)),
            live: None,
            reply,
        })
        .await
        .expect("daemon takes dictations");
    answer.await.expect("answered")
}

fn kept_entries(home: &UtterHome) -> Vec<serde_json::Value> {
    let Ok(dir) = std::fs::read_dir(home.history_dir()) else {
        return vec![];
    };
    dir.filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_is_transcribed_and_kept_as_utters_own() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let done = dictate(&link, &[0; 16_000]).await.expect("dictated");
    assert_eq!(done.text, "fake transcript of 1000 ms");
    wait_until("saved", || !kept_entries(&h.home).is_empty()).await;
    let kept = kept_entries(&h.home);
    assert_eq!(kept[0]["source"], "dictation");
    assert_eq!(kept[0]["client"], "utter");
    assert_eq!(kept[0]["id"], done.id.as_str());
    assert_eq!(
        log_count(&h.home, r#""client":"utter""#),
        1,
        "logged like a request"
    );
    wait_until("has_last", || {
        link.status.borrow().as_ref().is_some_and(|s| s.has_last)
    })
    .await;
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_with_nothing_heard_is_empty_and_not_kept() {
    // Command 9 answers text marked incomplete; an empty transcript needs the worker
    // to answer nothing: command 10 with zero seconds of audio answers "".
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let mut quiet = vec![0i16; 800];
    quiet[0] = 0x7FAE;
    quiet[1] = 10;
    let result = dictate(&link, &quiet).await;
    assert!(
        matches!(result, Err(utter_daemon::dictation::DictationError::Empty)),
        "{result:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(kept_entries(&h.home).is_empty());
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_longer_than_five_minutes_is_refused() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let result = dictate(&link, &vec![0; 16 * 300_001]).await;
    assert!(
        matches!(
            result,
            Err(utter_daemon::dictation::DictationError::TooLong)
        ),
        "{result:?}"
    );
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_without_a_model_says_so() {
    let h = new_home("keep_recordings = 3\n", false);
    let (d, link) = launch_with_app(options(&h.home)).await;
    let result = dictate(&link, &[0; 16_000]).await;
    assert!(
        matches!(
            result,
            Err(utter_daemon::dictation::DictationError::NoModel)
        ),
        "{result:?}"
    );
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_during_a_dictation_drops_it_and_exits_cleanly_and_fast() {
    let h = new_home(GOOD, true);
    let mut o = options(&h.home);
    o.shutdown_grace = Duration::from_secs(10);
    let (d, link) = launch_with_app(o).await;
    app_ready(&link).await;
    // Command 3: the worker sleeps 3 s.
    let mut slow = vec![0i16; 1600];
    slow[0] = 0x7FAE;
    slow[1] = 3;
    slow[2] = 300;
    let link = Arc::new(link);
    let pending = tokio::spawn({
        let link = link.clone();
        async move { dictate(&link, &slow).await }
    });
    wait_until("busy", || {
        link.status
            .borrow()
            .as_ref()
            .is_some_and(|s| matches!(s.phase, DaemonPhase::Busy))
    })
    .await;
    let asked = Instant::now();
    let h_now = health(&h.home).await;
    assert!(
        asked.elapsed() < Duration::from_millis(100),
        "health stays fast during a dictation: {:?}",
        asked.elapsed()
    );
    assert_eq!(h_now["busy"], true);
    let started = Instant::now();
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the dropped dictation is not waited for: {:?}",
        started.elapsed()
    );
    assert!(matches!(
        pending.await.expect("join"),
        Err(utter_daemon::dictation::DictationError::ShuttingDown)
    ));
    assert!(
        kept_entries(&h.home).is_empty(),
        "nothing kept after a stop"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_sees_whether_the_model_is_loaded() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let loaded =
        |link: &utter_daemon::daemon::AppLink| link.status.borrow().as_ref().map(|s| s.loaded);
    wait_until("first status", || loaded(&link).is_some()).await;
    assert_eq!(loaded(&link), Some(false));
    link.dictation
        .send(utter_daemon::dictation::DictationMsg::Warm)
        .await
        .expect("warm");
    wait_until("loaded", || loaded(&link) == Some(true)).await;
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_follows_the_dictation_settings() {
    let h = new_home(
        "model = \"ok\"\nkeep_recordings = 3\ndictation = false\ndictation_key = \"fn\"\ndictation_mode = \"tap\"\ndictation_live = \"preview\"\ndictation_control_undoes = true\nsounds = false\ndictation_output = \"clipboard\"\ndictation_indicator = false\nindicator_in_screen_capture = true\nindicator_message_seconds = 9\n",
        true,
    );
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let s = link.status.borrow().clone().expect("status");
    assert!(!s.dictation.on);
    assert_eq!(s.dictation.key, utter_core::config::DictationKey::Fn);
    assert_eq!(s.dictation.mode, utter_core::config::DictationMode::Tap);
    assert_eq!(s.dictation.live, utter_core::config::DictationLive::Preview);
    assert!(s.dictation.control_undoes);
    assert!(!s.dictation.sounds);
    assert_eq!(s.dictation.output, utter_core::config::Output::Clipboard);
    assert!(!s.dictation.indicator);
    assert!(s.dictation.capturable);
    assert_eq!(s.dictation.message_for, std::time::Duration::from_secs(9));
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_just_before_quit_is_still_kept() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    dictate(&link, &[0; 16_000]).await.expect("dictated");
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
    assert_eq!(
        kept_entries(&h.home).len(),
        1,
        "queued save flushed before exit"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_whose_worker_crashes_fails() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let mut crash = vec![0i16; 1600];
    crash[0] = 0x7FAE;
    crash[1] = 1;
    let result = dictate(&link, &crash).await;
    assert!(
        matches!(
            result,
            Err(utter_daemon::dictation::DictationError::Failed(_))
        ),
        "{result:?}"
    );
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
    assert_eq!(log_count(&h.home, r#""event":"dictation_failed""#), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_sees_warming_and_the_sandbox() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let s = link.status.borrow().clone().expect("status");
    assert!(!s.warming);
    assert!(!s.sandbox_on, "the tests run the worker without a sandbox");
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[test]
fn only_one_dictation_waits_behind_the_running_one() {
    let (_h, _c, link) = utter_daemon::daemon::control_with_app();
    let warm = || utter_daemon::dictation::DictationMsg::Warm;
    assert!(link.dictation.try_send(warm()).is_ok());
    assert!(
        link.dictation.try_send(warm()).is_err(),
        "the queue holds one"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_load_is_logged_with_whether_it_was_sandboxed() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    dictate(&link, &[0; 16_000]).await.expect("dictated");
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
    assert_eq!(
        log_count(&h.home, r#""event":"model_loaded""#),
        log_count(&h.home, r#""sandboxed":false"#)
    );
    assert!(log_count(&h.home, r#""event":"model_loaded""#) >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_apps_wait_and_the_line_size_come_from_settings() {
    let h = new_home(
        "model = \"ok\"\nmax_queued = 1\nclients.cli.wait_seconds = 45\n",
        true,
    );
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    let (status, body) = http(
        &h.home.socket(),
        &format!(
            "GET /v1/status HTTP/1.1\r\nHost: u\r\nAuthorization: Bearer {}\r\n\r\n",
            h.token
        ),
        b"",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["wait_ms"], 45_000);
    assert_eq!(body["queued"], 0);
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_answers_waiting_requests_at_once_and_lets_the_job_finish() {
    let h = new_home(GOOD, true);
    let other = ClientStore::new(&h.home)
        .add(&"other".parse().expect("name"))
        .expect("add")
        .as_str()
        .to_owned();
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    // utter rereads the clients folder every 2 s.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let job = tokio::spawn({
        let home = h.home.clone();
        let token = h.token.clone();
        async move { transcribe(&home, &token, &command_wav(3, 100)).await }
    });
    wait_until_busy(&h.home).await;
    let waiting = tokio::spawn({
        let home = h.home.clone();
        async move { transcribe(&home, &other, &wav(&[0; 1600])).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    d.handle.shutdown();
    let (status, body) = waiting.await.expect("join");
    assert_eq!(status, 503, "{body}");
    assert!(started.elapsed() < Duration::from_millis(500), "at once");
    let (status, body) = job.await.expect("join");
    assert_eq!(status, 200, "the running job keeps its grace: {body}");
    d.task.await.expect("join").expect("clean exit");
}

async fn wait_until_busy(home: &UtterHome) {
    let until = Instant::now() + Duration::from_secs(8);
    while health(home).await["busy"] != true {
        assert!(Instant::now() < until, "never busy");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_during_a_warm_up_does_not_wait_for_it() {
    let h = new_home("model = \"slow\"\nidle_unload_minutes = 0\n", false);
    place(&h.home, "slow-load-3000.gguf");
    let d = launch(options(&h.home)).await;
    wait_state(&h.home, "ready").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        health(&h.home).await["models"][0]["loaded"],
        false,
        "still loading"
    );
    let started = Instant::now();
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "only app requests get the grace: {:?}",
        started.elapsed()
    );
}

/// Speaks one second in 100 ms pieces with live words on, then lets go.
async fn speak_live(
    link: &utter_daemon::daemon::AppLink,
    pieces: &[Vec<i16>],
    paste: bool,
) -> (
    String,
    Result<utter_daemon::dictation::Dictated, utter_daemon::dictation::DictationError>,
) {
    use utter_daemon::dictation::{DictationMsg, live_words};
    let (mut feed, words, start) = live_words();
    link.live.send(start).await.expect("sent");
    for p in pieces {
        assert!(feed.send(p.clone()), "kept up");
    }
    // The text catches up, or never comes because the live job ended.
    let mut texts = words.texts.clone();
    let fed: usize = pieces.iter().map(Vec::len).sum();
    let want = format!("{fed} samples");
    let seen = tokio::time::timeout(Duration::from_secs(5), texts.wait_for(|t| t.0 == want))
        .await
        .expect("text or end")
        .map(|t| t.0.clone())
        .unwrap_or_default();
    let (reply, answer) = tokio::sync::oneshot::channel();
    let live = words.end(paste);
    link.dictation
        .send(DictationMsg::Transcribe {
            audio: Arc::from(wav(&pieces.concat())),
            live: Some(live),
            reply,
        })
        .await
        .expect("sent");
    (seen, answer.await.expect("answered"))
}

const STREAMING: &str = "model = \"streaming\"\nkeep_recordings = 3\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_words_are_shown_and_the_full_pass_or_the_live_words_are_typed() {
    let h = new_home(STREAMING, true);
    place(&h.home, "streaming.gguf");
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let second = vec![vec![0i16; 1600]; 10];
    let (seen, done) = speak_live(&link, &second, false).await;
    assert_eq!(seen, "16000 samples");
    assert_eq!(done.expect("text").text, "fake transcript of 1000 ms");
    let (_, done) = speak_live(&link, &second, true).await;
    assert_eq!(done.expect("text").text, "16000 samples");
    wait_until("both kept", || kept_entries(&h.home).len() == 2).await;
    assert!(
        kept_entries(&h.home)
            .iter()
            .any(|e| e["raw"] == "16000 samples"),
        "history keeps what was typed"
    );
    let log = std::fs::read_to_string(h.home.logs_dir().join("utter.log")).expect("log");
    assert!(!log.contains("samples"), "live words are never logged");
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dictation_survives_its_live_words_failing() {
    for (config, first) in [
        // The worker crashes on the first piece.
        (STREAMING, {
            let mut s = vec![0i16; 1600];
            s[0] = 0x7FAE;
            s[1] = 1;
            s
        }),
        // The model cannot transcribe live.
        (GOOD, vec![0i16; 1600]),
    ] {
        let h = new_home(config, true);
        place(&h.home, "streaming.gguf");
        let (d, link) = launch_with_app(options(&h.home)).await;
        app_ready(&link).await;
        let (mut feed, words, start) = utter_daemon::dictation::live_words();
        link.live.send(start).await.expect("sent");
        feed.send(first);
        // The live job is over, so the feed closes: nothing more is queued.
        wait_until("feed closed", || !feed.send(vec![0; 1600])).await;
        let (reply, answer) = tokio::sync::oneshot::channel();
        link.dictation
            .send(utter_daemon::dictation::DictationMsg::Transcribe {
                audio: Arc::from(wav(&[0; 16_000])),
                live: Some(words.end(true)),
                reply,
            })
            .await
            .expect("sent");
        assert_eq!(
            answer.await.expect("answered").expect("full pass").text,
            "fake transcript of 1000 ms"
        );
        assert_eq!(log_count(&h.home, r#""event":"live_failed""#), 1);
        d.handle.shutdown();
        d.task.await.expect("join").expect("clean exit");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn utter_cancel_after_the_key_is_let_go_cancels_the_dictation() {
    use utter_daemon::dictation::{DictationError, DictationMsg, live_words};
    let h = new_home(STREAMING, true);
    place(&h.home, "streaming.gguf");
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    // `before`: cancelled while still speaking, so the recording is transcribed after.
    for before in [false, true] {
        let (mut feed, words, start) = live_words();
        link.live.send(start).await.expect("sent");
        feed.send(vec![0; 1600]);
        let mut texts = words.texts.clone();
        texts.changed().await.expect("running");
        let mut busy = vec![0i16; 1600];
        busy[..3].copy_from_slice(&[0x7FAE, 3, 100]);
        feed.send(busy);
        if before {
            d.handle.stop_job();
            wait_until("feed closed", || !feed.send(vec![0; 1600])).await;
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        let msg = DictationMsg::Transcribe {
            audio: Arc::from(wav(&[0; 16_000])),
            live: Some(words.end(true)),
            reply,
        };
        link.dictation.send(msg).await.expect("sent");
        if !before {
            tokio::time::sleep(Duration::from_millis(200)).await;
            d.handle.stop_job();
        }
        let answer = answer.await.expect("answered");
        if before {
            assert_eq!(answer.expect("text").text, "fake transcript of 1000 ms");
        } else {
            let stopped = DictationError::Failed(utter_daemon::supervisor::FailCause::Stopped);
            assert_eq!(answer.expect_err("cancelled"), stopped);
        }
    }
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_words_that_cannot_run_do_not_keep_other_apps_waiting() {
    let h = new_home(GOOD, true);
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let (mut feed, words, start) = utter_daemon::dictation::live_words();
    link.live.send(start).await.expect("sent");
    wait_until("feed closed", || !feed.send(vec![0; 1600])).await;
    // Still recording, and an app's request does not wait for the end of it.
    let (status, body) = tokio::time::timeout(
        Duration::from_secs(5),
        transcribe(&h.home, &h.token, &wav(&[0; 16_000])),
    )
    .await
    .expect("not held up");
    assert_eq!(status, 200, "{body}");
    drop(words);
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_does_not_wait_for_a_recording_that_a_reload_waits_for() {
    let h = new_home(STREAMING, true);
    place(&h.home, "streaming.gguf");
    let (d, link) = launch_with_app(options(&h.home)).await;
    app_ready(&link).await;
    let (mut feed, words, start) = utter_daemon::dictation::live_words();
    link.live.send(start).await.expect("sent");
    feed.send(vec![0; 1600]);
    let mut texts = words.texts.clone();
    texts.changed().await.expect("running");
    d.handle.reload();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    d.handle.shutdown();
    tokio::time::timeout(Duration::from_secs(5), d.task)
        .await
        .expect("stops while recording")
        .expect("join")
        .expect("clean exit");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_while_live_words_run_is_fast() {
    let h = new_home(STREAMING, true);
    place(&h.home, "streaming.gguf");
    let mut o = options(&h.home);
    o.shutdown_grace = Duration::from_secs(10);
    let (d, link) = launch_with_app(o).await;
    app_ready(&link).await;
    let (mut feed, words, start) = utter_daemon::dictation::live_words();
    link.live.send(start).await.expect("sent");
    feed.send(vec![0; 1600]);
    let mut texts = words.texts.clone();
    texts.changed().await.expect("running");
    let started = Instant::now();
    d.handle.shutdown();
    d.task.await.expect("join").expect("clean exit");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_feed_that_falls_behind_closes_and_its_words_are_not_used() {
    let (mut feed, words, _start) = utter_daemon::dictation::live_words();
    let mut sent = 0;
    while feed.send(vec![0; 1600]) {
        sent += 1;
        assert!(sent < 10_000, "bounded");
    }
    assert!(!feed.send(vec![0; 1600]), "stays closed");
    let _ = words.end(true);
}
