//! Supervisor tests against real child processes running the fake worker.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;
use utter_core::ids::new_id;
use utter_core::proto::{LoadSpec, samples_to_bytes};
use utter_core::types::JobOptions;
use utter_daemon::health::{ErrorReason, State};
use utter_daemon::supervisor::{
    Event, ExitCause, FailCause, Job, JobError, NotReadyWhy, Supervisor, SupervisorConfig,
    WorkerSpawn,
};

const MAGIC: i16 = 0x7FAE;

fn spec(file: &str, id: &str) -> LoadSpec {
    LoadSpec {
        model_id: id.parse().expect("id"),
        model_path: format!("/models/{file}").into(),
        vad_path: None,
    }
}

fn config(model: Option<LoadSpec>) -> (SupervisorConfig, UnboundedReceiver<Event>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (
        SupervisorConfig {
            spawn: WorkerSpawn {
                program: env!("CARGO_BIN_EXE_utter-fake-worker").into(),
                args: vec![],
            },
            model,
            load_limit: Duration::from_secs(5),
            crash_window: Duration::from_secs(60),
            crash_limit: 3,
            crash_cooldown: Duration::from_millis(500),
            events: Some(tx),
        },
        rx,
    )
}

fn start(file: &str) -> (Supervisor, UnboundedReceiver<Event>) {
    let (cfg, rx) = config(Some(spec(file, "m-1")));
    (Supervisor::new(cfg), rx)
}

fn job(samples: &[i16]) -> Job {
    let bytes = samples_to_bytes(samples);
    let len = bytes.len();
    Job {
        id: new_id(),
        audio: Arc::from(bytes),
        pcm: 0..len,
        opts: JobOptions::default(),
        limit: Duration::from_secs(5),
        estimate: None,
    }
}

fn plain() -> Job {
    job(&[0; 16_000])
}

fn command(cmd: i16, arg: i16) -> Job {
    let mut s = vec![0i16; 1600];
    s[0] = MAGIC;
    s[1] = cmd;
    s[2] = arg;
    job(&s)
}

async fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < until, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

fn kill_9(pid: u32) {
    let ok = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .expect("kill");
    assert!(ok.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_round_trips_through_child() {
    let (s, _) = start("ok.gguf");
    let r = s.transcribe(plain()).await.expect("job");
    assert_eq!(r.transcript.raw, "fake transcript of 1000 ms");
    assert_eq!(r.model.as_str(), "m-1");
    assert!(r.load_ms.is_some());
    let r2 = s.transcribe(plain()).await.expect("second job");
    assert!(r2.load_ms.is_none(), "model stays loaded");
    let snap = s.snapshot();
    assert_eq!(snap.state, State::Ready);
    assert!(snap.loaded && !snap.busy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_job_while_busy_is_busy() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let first = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 50)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    assert!(
        matches!(s.transcribe(plain()).await, Err(JobError::Busy { retry_after_s }) if retry_after_s >= 1)
    );
    first.await.expect("join").expect("first job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_demand_load_is_ready_busy_not_loading() {
    let (s, _) = start("slow-load-800.gguf");
    let s = Arc::new(s);
    let first = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(plain()).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    let snap = s.snapshot();
    assert_eq!(snap.state, State::Ready);
    assert!(!snap.loaded);
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::Busy { .. })
    ));
    first.await.expect("join").expect("first job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_shows_loading_and_jobs_get_not_ready() {
    let (s, _) = start("slow-load-800.gguf");
    let s = Arc::new(s);
    let warm = tokio::spawn({
        let s = s.clone();
        async move { s.warm().await }
    });
    wait_for("loading", || s.snapshot().state == State::Loading).await;
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::NotReady(NotReadyWhy::Loading))
    ));
    warm.await.expect("join").expect("warm");
    assert!(s.snapshot().loaded);
    assert!(s.transcribe(plain()).await.expect("job").load_ms.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_mid_job_then_next_job_works() {
    let (s, _) = start("ok.gguf");
    assert!(matches!(
        s.transcribe(command(1, 0)).await,
        Err(JobError::Failed(FailCause::Crashed))
    ));
    assert!(
        s.transcribe(plain())
            .await
            .expect("next job")
            .load_ms
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_9_mid_job_then_next_job_works() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let first = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 300)).await }
    });
    wait_for("worker running a job", || {
        s.snapshot().busy && s.snapshot().loaded
    })
    .await;
    kill_9(s.snapshot().worker_pid.expect("pid"));
    assert!(matches!(
        first.await.expect("join"),
        Err(JobError::Failed(FailCause::Crashed))
    ));
    s.transcribe(plain()).await.expect("next job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hang_hits_limit_then_next_job_works() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("load");
    let pid = s.snapshot().worker_pid.expect("pid");
    let mut hang = command(2, 0);
    hang.limit = Duration::from_millis(300);
    let started = Instant::now();
    assert!(matches!(s.transcribe(hang).await, Err(JobError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(2));
    // The answer comes at once; the gate stays closed until the hung worker is reaped.
    wait_for("gate free", || !s.snapshot().busy).await;
    s.transcribe(plain()).await.expect("next job");
    assert!(!pid_alive(pid), "the hung worker was ended");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_future_kills_worker_and_frees_gate() {
    let (s, mut events) = start("ok.gguf");
    let s = Arc::new(s);
    s.transcribe(plain()).await.expect("load");
    let pid = s.snapshot().worker_pid.expect("pid");
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 500)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    task.abort();
    wait_for("gate free", || !s.snapshot().busy).await;
    assert!(!pid_alive(pid));
    let mut saw_cancel = false;
    while let Ok(e) = events.try_recv() {
        saw_cancel |= matches!(
            e,
            Event::WorkerExited {
                cause: ExitCause::Cancelled,
                ..
            }
        );
    }
    assert!(saw_cancel);
    s.transcribe(plain()).await.expect("next job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_load_keeps_the_load() {
    let (s, _) = start("slow-load-600.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(plain()).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    task.abort();
    wait_for("load finished", || {
        s.snapshot().loaded && !s.snapshot().busy
    })
    .await;
    assert!(
        s.transcribe(plain()).await.expect("job").load_ms.is_none(),
        "the load was kept"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_crashes_then_recovers_after_cooldown() {
    let (s, _) = start("ok.gguf");
    for _ in 0..3 {
        assert!(matches!(
            s.transcribe(command(1, 0)).await,
            Err(JobError::Failed(FailCause::Crashed))
        ));
    }
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::CrashLoop));
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::NotReady(NotReadyWhy::Error(
            ErrorReason::CrashLoop
        )))
    ));
    wait_for("cooldown over", || s.snapshot().state == State::Ready).await;
    s.transcribe(plain()).await.expect("works again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_crash_loop_stays_until_reset() {
    let (s, _) = start("ok.gguf");
    for round in 0..2 {
        for _ in 0..3 {
            let _ = s.transcribe(command(1, 0)).await;
        }
        if round == 0 {
            wait_for("cooldown over", || s.snapshot().state == State::Ready).await;
        }
    }
    assert_eq!(
        s.snapshot().state,
        State::Error(ErrorReason::CrashLoopStuck)
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        s.snapshot().state,
        State::Error(ErrorReason::CrashLoopStuck),
        "no auto-recovery the second time"
    );
    s.reset().await;
    s.transcribe(plain()).await.expect("works after reset");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn load_failure_enters_error_until_set_model() {
    let (s, _) = start("x-fail-load.gguf");
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::NotReady(NotReadyWhy::Error(
            ErrorReason::ModelLoadFailed
        )))
    ));
    assert_eq!(
        s.snapshot().state,
        State::Error(ErrorReason::ModelLoadFailed)
    );
    s.set_model(Some(spec("ok.gguf", "m-2")));
    wait_for("ready", || s.snapshot().state == State::Ready).await;
    assert_eq!(
        s.transcribe(plain()).await.expect("job").model.as_str(),
        "m-2"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn load_hang_counts_as_crash() {
    let (mut cfg, mut events) = config(Some(spec("hang-load.gguf", "m-1")));
    cfg.load_limit = Duration::from_millis(400);
    let s = Supervisor::new(cfg);
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::Failed(FailCause::LoadTimeout))
    ));
    assert_eq!(s.snapshot().state, State::Ready);
    assert!(s.snapshot().worker_pid.is_none());
    let mut saw = false;
    while let Ok(e) = events.try_recv() {
        saw |= matches!(
            e,
            Event::WorkerExited {
                cause: ExitCause::LoadTimeout,
                ..
            }
        );
    }
    assert!(saw);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_model_is_error() {
    let (cfg, _) = config(None);
    let s = Supervisor::new(cfg);
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::NoModel));
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::NotReady(NotReadyWhy::Error(ErrorReason::NoModel)))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_worker_death_is_noticed() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("load");
    kill_9(s.snapshot().worker_pid.expect("pid"));
    wait_for("not loaded", || {
        !s.snapshot().loaded && s.snapshot().worker_pid.is_none()
    })
    .await;
    assert!(s.transcribe(plain()).await.expect("job").load_ms.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_unload_while_busy_waits_for_job() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 40)).await }
    });
    wait_for("busy and loaded", || {
        s.snapshot().busy && s.snapshot().loaded
    })
    .await;
    s.request_unload();
    task.await
        .expect("join")
        .expect("job finished despite the unload request");
    wait_for("unloaded", || {
        !s.snapshot().loaded && s.snapshot().worker_pid.is_none()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_model_applies_after_current_job() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 40)).await }
    });
    wait_for("busy and loaded", || {
        s.snapshot().busy && s.snapshot().loaded
    })
    .await;
    s.set_model(Some(spec("ok.gguf", "m-2")));
    assert_eq!(
        task.await.expect("join").expect("job").model.as_str(),
        "m-1"
    );
    wait_for("idle", || !s.snapshot().busy).await;
    assert_eq!(
        s.transcribe(plain()).await.expect("job").model.as_str(),
        "m-2"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protocol_mismatch_is_updated_error() {
    let (mut cfg, _) = config(Some(spec("ok.gguf", "m-1")));
    cfg.spawn.args = vec!["--hello-proto".into(), "99".into()];
    let s = Supervisor::new(cfg);
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::NotReady(NotReadyWhy::Error(ErrorReason::Updated)))
    ));
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::Updated));
    assert!(ErrorReason::Updated.detail().contains("utter restart"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_stdout_print_does_not_corrupt_frames() {
    let (s, _) = start("ok.gguf");
    s.transcribe(command(5, 0))
        .await
        .expect("job despite stdout noise");
    s.transcribe(plain()).await.expect("and the next");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_audio_from_engine_keeps_worker() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("load");
    let pid = s.snapshot().worker_pid;
    assert!(matches!(
        s.transcribe(command(4, 0)).await,
        Err(JobError::BadAudio)
    ));
    assert_eq!(s.snapshot().worker_pid, pid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn odd_pcm_range_is_bad_audio() {
    let (s, _) = start("ok.gguf");
    let mut j = plain();
    j.pcm = 0..3;
    assert!(matches!(s.transcribe(j).await, Err(JobError::BadAudio)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_never_blocks_during_job() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 30)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    let started = Instant::now();
    for _ in 0..10_000 {
        let _ = s.snapshot();
    }
    assert!(started.elapsed() < Duration::from_millis(100));
    task.await.expect("join").expect("job");
}

#[test]
fn worker_exits_when_parent_dies() {
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    let worker = env!("CARGO_BIN_EXE_utter-fake-worker");
    let mut shell = Command::new("sh")
        .args(["-c", "\"$0\" <&0 >/dev/null & echo $!; wait", worker])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("sh");
    let mut line = String::new();
    std::io::BufReader::new(shell.stdout.take().expect("stdout"))
        .read_line(&mut line)
        .expect("pid");
    let pid: u32 = line.trim().parse().expect("pid number");
    assert!(pid_alive(pid));
    shell.kill().expect("kill parent");
    let _ = shell.wait();
    let until = Instant::now() + Duration::from_secs(6);
    while pid_alive(pid) {
        assert!(Instant::now() < until, "worker outlived its parent");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_worker_mid_job_fails_job_and_cools_down() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 300)).await }
    });
    wait_for("busy and loaded", || {
        s.snapshot().busy && s.snapshot().loaded
    })
    .await;
    let pid = s.snapshot().worker_pid.expect("pid");
    s.end_worker(ErrorReason::MemoryLimit);
    assert!(matches!(
        task.await.expect("join"),
        Err(JobError::Failed(FailCause::Crashed))
    ));
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::MemoryLimit));
    assert!(!pid_alive(pid));
    wait_for("cooldown over", || s.snapshot().state == State::Ready).await;
    s.transcribe(plain()).await.expect("works again");
}
