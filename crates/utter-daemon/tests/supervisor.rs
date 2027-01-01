//! Supervisor tests against real child processes running the fake worker.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;
use utter_core::ids::new_id;
use utter_core::proto::{LoadSpec, samples_to_bytes};
use utter_core::types::JobOptions;
use utter_daemon::health::{ErrorReason, SandboxCheck, State};
use utter_daemon::supervisor::{
    Event, ExitCause, FailCause, Job, JobError, LiveEnded, LiveError, LiveJob, LiveText,
    NotReadyWhy, Supervisor, SupervisorConfig, WorkerSpawn,
};

const MAGIC: i16 = 0x7FAE;

fn spec(file: &str, id: &str) -> LoadSpec {
    LoadSpec {
        model_id: id.parse().expect("id"),
        model_path: format!("/models/{file}").into(),
        vad_path: None,
        model_check: None,
        vad_check: None,
        on_cpu: false,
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
            spawn_lock: None,
            changed: None,
            sandbox: None,
            presence: None,
            live_step_limit: utter_daemon::supervisor::LIVE_STEP_LIMIT,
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
async fn warm_keeps_ready_and_a_waiting_request_runs_after_it() {
    let (s, _) = start("slow-load-800.gguf");
    let s = Arc::new(s);
    let warm = tokio::spawn({
        let s = s.clone();
        async move { s.warm().await }
    });
    wait_for("warming", || s.snapshot().warming).await;
    let snap = s.snapshot();
    assert_eq!(snap.state, State::Ready, "a warm-up is not `loading`");
    assert!(!snap.busy, "a warm-up is not busy");
    assert!(
        matches!(s.transcribe(plain()).await, Err(JobError::Busy { .. })),
        "a request that will not wait is told busy"
    );
    let ticket = s
        .queue()
        .reserve(utter_daemon::queue::Who::App("app".parse().expect("name")))
        .expect("ticket");
    let permit = ticket
        .turn(
            Duration::from_secs(1),
            tokio::time::Instant::now() + Duration::from_secs(10),
        )
        .await
        .expect("waited for the warm-up");
    let done = s.run_with(plain(), permit).await.expect("job");
    assert!(done.load_ms.is_none(), "the warm-up did the load");
    warm.await.expect("join").expect("warm");
    assert!(!s.snapshot().warming);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_whose_wait_ends_behind_a_warm_up_is_told_busy() {
    let (s, _) = start("slow-load-800.gguf");
    let s = Arc::new(s);
    let warm = tokio::spawn({
        let s = s.clone();
        async move { s.warm().await }
    });
    wait_for("warming", || s.snapshot().warming).await;
    let ticket = s
        .queue()
        .reserve(utter_daemon::queue::Who::App("app".parse().expect("name")))
        .expect("ticket");
    let missed = ticket
        .turn(
            Duration::from_secs(1),
            tokio::time::Instant::now() + Duration::from_millis(100),
        )
        .await
        .expect_err("a load counts against the wait (user)");
    let e = s.missed(missed);
    assert!(
        matches!(e, JobError::Busy { retry_after_s } if retry_after_s >= 2),
        "Retry-After covers the load, not just 1 s: {e:?}"
    );
    warm.await.expect("join").expect("warm");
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
        Err(JobError::Failed(FailCause::Killed))
    ));
    s.transcribe(plain()).await.expect("next job");
}

/// A SIGKILL utter did not send (macOS ending the worker for memory) is not a crash:
/// three in a row start no cool-down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outside_kills_are_not_crashes() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    for _ in 0..3 {
        let job = tokio::spawn({
            let s = s.clone();
            async move { s.transcribe(command(3, 300)).await }
        });
        wait_for("worker running a job", || {
            s.snapshot().busy && s.snapshot().loaded
        })
        .await;
        kill_9(s.snapshot().worker_pid.expect("pid"));
        assert!(matches!(
            job.await.expect("join"),
            Err(JobError::Failed(FailCause::Killed))
        ));
    }
    for _ in 0..3 {
        s.transcribe(plain()).await.expect("load");
        kill_9(s.snapshot().worker_pid.expect("pid"));
        wait_for("not loaded", || s.snapshot().worker_pid.is_none()).await;
    }
    assert_eq!(s.snapshot().state, State::Ready);
    s.transcribe(plain()).await.expect("no cool-down");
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
    s.transcribe(plain())
        .await
        .expect("next job straight after the timeout");
    assert!(!pid_alive(pid), "the hung worker was ended");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_hanging_up_stops_its_job_and_keeps_the_model() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    s.transcribe(plain()).await.expect("load");
    let pid = s.snapshot().worker_pid;
    let task = tokio::spawn({
        let s = s.clone();
        // 20 seconds of work.
        async move { s.transcribe(command(3, 2000)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    task.abort();
    let hung_up = Instant::now();
    wait_for("gate free", || !s.snapshot().busy).await;
    assert!(hung_up.elapsed() < Duration::from_secs(2));
    assert_eq!(s.snapshot().worker_pid, pid, "the same worker");
    let next = s.transcribe(plain()).await.expect("next job");
    assert!(next.load_ms.is_none(), "the model stayed loaded");
    assert!(next.transcript.raw.contains("transcript"), "{next:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_that_does_not_stop_after_a_hang_up_is_ended() {
    let (s, mut events) = start("ok.gguf");
    let s = Arc::new(s);
    s.transcribe(plain()).await.expect("load");
    let pid = s.snapshot().worker_pid.expect("pid");
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(2, 0)).await }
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
    assert!(started.elapsed() < Duration::from_millis(500));
    task.await.expect("join").expect("job");
}

#[test]
fn worker_exits_when_parent_dies() {
    use std::io::{BufRead, Read};
    use std::process::{Command, Stdio};
    let worker = env!("CARGO_BIN_EXE_utter-fake-worker");
    // The shell starts the worker in the background. Its stdin is the shell's stdin,
    // which this test keeps open, so the worker never sees end-of-input; its stdout is
    // the shell's stdout, where this test reads the hello. The pid goes to stderr.
    let mut shell = Command::new("sh")
        .args(["-c", "\"$0\" <&0 2>/dev/null & echo $! >&2; wait", worker])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("sh");
    let keep_stdin_open = shell.stdin.take();
    let mut pid_line = String::new();
    std::io::BufReader::new(shell.stderr.take().expect("stderr"))
        .read_line(&mut pid_line)
        .expect("pid");
    let pid: u32 = pid_line.trim().parse().expect("pid number");
    let mut hello = [0u8; 4];
    shell
        .stdout
        .take()
        .expect("stdout")
        .read_exact(&mut hello)
        .expect("worker is up and sent its hello");
    shell.kill().expect("kill parent");
    let _ = shell.wait();
    let until = Instant::now() + Duration::from_secs(6);
    while pid_alive(pid) {
        assert!(Instant::now() < until, "worker outlived its parent");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(keep_stdin_open);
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
    s.end_worker(pid);
    assert!(matches!(
        task.await.expect("join"),
        Err(JobError::Failed(FailCause::MemoryLimit))
    ));
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::MemoryLimit));
    assert!(!pid_alive(pid));
    wait_for("cooldown over", || s.snapshot().state == State::Ready).await;
    s.transcribe(plain()).await.expect("works again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn back_to_back_jobs_never_busy() {
    let (s, _) = start("ok.gguf");
    for i in 0..2000 {
        match s.transcribe(job(&[0; 16])).await {
            Ok(_) => {}
            Err(e) => panic!("job {i}: {e:?}"),
        }
        assert!(!s.snapshot().busy, "job {i}: busy after its own reply");
    }
}

#[test]
fn job_debug_never_shows_audio() {
    let j = job(&[0x1234; 8]);
    let shown = format!("{j:?}");
    assert!(shown.contains("16 bytes"), "{shown}");
    assert!(!shown.contains("52, 18"), "{shown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_worker_interrupts_a_load() {
    let (s, _) = start("hang-load.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(plain()).await }
    });
    wait_for("worker started", || s.snapshot().worker_pid.is_some()).await;
    let started = Instant::now();
    s.end_worker(s.snapshot().worker_pid.expect("pid"));
    assert!(task.await.expect("join").is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::MemoryLimit));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_worker_with_a_stale_pid_is_ignored() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("load");
    let pid = s.snapshot().worker_pid.expect("pid");
    s.end_worker(pid + 100_000);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(s.snapshot().worker_pid, Some(pid));
    assert_eq!(s.snapshot().state, State::Ready);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abort_during_a_hung_load_is_quick() {
    let (s, _) = start("hang-load.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(plain()).await }
    });
    wait_for("worker started", || s.snapshot().worker_pid.is_some()).await;
    let pid = s.snapshot().worker_pid.expect("pid");
    let started = Instant::now();
    s.abort().await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(task.await.expect("join").is_err());
    assert!(!pid_alive(pid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_printing_while_constructed_is_harmless() {
    let (mut cfg, _) = config(Some(spec("ok.gguf", "m-1")));
    cfg.spawn.args = vec!["--print-on-start".into()];
    let s = Supervisor::new(cfg);
    s.transcribe(plain()).await.expect("job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn garbage_first_frame_is_a_crash_not_an_update() {
    let (mut cfg, _) = config(Some(spec("ok.gguf", "m-1")));
    cfg.spawn.args = vec!["--garbage-hello".into()];
    let s = Supervisor::new(cfg);
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::Failed(FailCause::Protocol))
    ));
    assert_eq!(s.snapshot().state, State::Ready);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_crash_loop_needs_no_window() {
    let (mut cfg, _) = config(Some(spec("ok.gguf", "m-1")));
    cfg.crash_window = Duration::from_millis(400);
    cfg.crash_cooldown = Duration::from_millis(200);
    let s = Supervisor::new(cfg);
    for _ in 0..3 {
        let _ = s.transcribe(command(1, 0)).await;
    }
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::CrashLoop));
    wait_for("cooldown over", || s.snapshot().state == State::Ready).await;
    for _ in 0..3 {
        let _ = s.transcribe(command(1, 0)).await;
        tokio::time::sleep(Duration::from_millis(250)).await; // further apart than the window
    }
    assert_eq!(
        s.snapshot().state,
        State::Error(ErrorReason::CrashLoopStuck)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_failure_is_reported() {
    let (mut cfg, mut events) = config(Some(spec("ok.gguf", "m-1")));
    cfg.spawn.program = "/nonexistent/utter-worker".into();
    let s = Supervisor::new(cfg);
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::Failed(FailCause::LoadCrashed))
    ));
    let mut saw = false;
    while let Ok(e) = events.try_recv() {
        saw |= matches!(e, Event::SpawnFailed { .. });
    }
    assert!(saw);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_options_refused_before_any_load() {
    let (s, _) = start("slow-load-2000.gguf");
    let mut j = plain();
    j.opts.hints = vec!["\u{1}".repeat(64); 1000];
    let started = Instant::now();
    assert!(matches!(s.transcribe(j).await, Err(JobError::BadOptions)));
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(s.snapshot().worker_pid.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn huge_limit_does_not_panic() {
    let (s, _) = start("ok.gguf");
    let mut j = plain();
    j.limit = Duration::MAX;
    j.estimate = Some(Duration::MAX);
    s.transcribe(j).await.expect("job");
    s.transcribe(plain()).await.expect("supervisor still alive");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_during_load_then_next_works() {
    let (s, _) = start("crash-load.gguf");
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::Failed(FailCause::LoadCrashed))
    ));
    s.set_model(Some(spec("ok.gguf", "m-1")));
    s.transcribe(plain()).await.expect("job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_model_none_is_no_model_error() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("job");
    s.set_model(None);
    wait_for("no model", || {
        s.snapshot().state == State::Error(ErrorReason::NoModel)
    })
    .await;
    assert!(s.snapshot().worker_pid.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_ends_worker() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("job");
    let pid = s.snapshot().worker_pid.expect("pid");
    s.shutdown().await;
    assert!(!pid_alive(pid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_retry_after_uses_the_estimate() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let mut slow = command(3, 300);
    slow.estimate = Some(Duration::from_secs(10));
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(slow).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    assert!(
        matches!(s.transcribe(plain()).await, Err(JobError::Busy { retry_after_s }) if (9..=10).contains(&retry_after_s))
    );
    task.await.expect("join").expect("job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_spawn_waits_for_the_spawn_lock() {
    let lock = Arc::new(std::sync::Mutex::new(()));
    let (mut cfg, _) = config(Some(spec("ok.gguf", "m-1")));
    cfg.spawn_lock = Some(lock.clone());
    let s = Arc::new(Supervisor::new(cfg));
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _held = lock.lock().expect("lock");
        let _ = locked_tx.send(());
        std::thread::sleep(Duration::from_millis(400));
    });
    locked_rx.recv().expect("holder has the lock");
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(plain()).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        s.snapshot().worker_pid.is_none(),
        "no worker while an accept holds the lock"
    );
    task.await
        .expect("join")
        .expect("job runs once the lock is free");
    holder.join().expect("holder");
}

/// Runs the fake's "start a helper process" command and returns the helper's pid.
async fn start_helper(s: &Supervisor) -> u32 {
    let done = s.transcribe(command(7, 0)).await.expect("helper job");
    done.transcript
        .raw
        .strip_prefix("helper ")
        .and_then(|p| p.parse().ok())
        .expect("helper pid")
}

async fn assert_gone(pid: u32) {
    wait_for("helper process ended", || !pid_alive(pid)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_environment_is_only_the_allow_list() {
    let (s, _) = start("ok.gguf");
    let done = s.transcribe(command(8, 0)).await.expect("env job");
    let names: Vec<&str> = done
        .transcript
        .raw
        .split(',')
        .filter(|n| !n.is_empty())
        .collect();
    // macOS's CoreFoundation adds __CF_USER_TEXT_ENCODING to a process by itself (a
    // text-encoding hint, not something the daemon passed on).
    let allowed = [
        "HOME",
        "TMPDIR",
        "LANG",
        "GGML_NO_BACKTRACE",
        "__CF_USER_TEXT_ENCODING",
    ];
    assert!(
        names.iter().all(|n| allowed.contains(n)),
        "unexpected variables reached the worker: {names:?}"
    );
    assert!(names.contains(&"GGML_NO_BACKTRACE"), "{names:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_process_dies_with_worker_on_timeout() {
    let (s, _) = start("ok.gguf");
    let helper = start_helper(&s).await;
    let mut hang = command(2, 0);
    hang.limit = Duration::from_millis(300);
    assert!(matches!(s.transcribe(hang).await, Err(JobError::Timeout)));
    assert_gone(helper).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_process_dies_with_worker_on_idle_death() {
    let (s, _) = start("ok.gguf");
    let helper = start_helper(&s).await;
    kill_9(s.snapshot().worker_pid.expect("pid"));
    assert_gone(helper).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_process_dies_with_worker_on_crash() {
    let (s, _) = start("ok.gguf");
    let helper = start_helper(&s).await;
    let _ = s.transcribe(command(1, 0)).await;
    assert_gone(helper).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_process_dies_with_worker_on_unload() {
    let (s, _) = start("ok.gguf");
    let helper = start_helper(&s).await;
    s.request_unload();
    assert_gone(helper).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_process_dies_with_worker_on_end_worker() {
    let (s, _) = start("ok.gguf");
    let helper = start_helper(&s).await;
    let pid = s.snapshot().worker_pid.expect("pid");
    s.end_worker(pid);
    assert_gone(helper).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_process_dies_with_worker_on_shutdown() {
    let (s, _) = start("ok.gguf");
    let helper = start_helper(&s).await;
    s.shutdown().await;
    assert_gone(helper).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_process_dies_with_worker_on_cancel() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let helper = start_helper(&s).await;
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(2, 0)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    task.abort();
    assert_gone(helper).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_from_another_build_is_updated_error() {
    let (mut cfg, _) = config(Some(spec("ok.gguf", "m-1")));
    cfg.spawn.args = vec!["--hello-build".into(), "someone-else".into()];
    let s = Supervisor::new(cfg);
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::NotReady(NotReadyWhy::Error(ErrorReason::Updated)))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_model_is_unloaded_after_the_idle_time() {
    let (s, _) = start("ok.gguf");
    s.set_idle_unload(Some(Duration::from_millis(300)), 100);
    s.transcribe(plain()).await.expect("job");
    assert!(s.snapshot().loaded);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(s.snapshot().loaded, "not before the idle time");
    wait_for("unloaded", || {
        !s.snapshot().loaded && s.snapshot().worker_pid.is_none()
    })
    .await;
    assert_eq!(
        s.snapshot().state,
        State::Ready,
        "still ready while unloaded"
    );
    s.transcribe(plain()).await.expect("loads again on demand");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_job_restarts_the_idle_time() {
    let (s, _) = start("ok.gguf");
    s.set_idle_unload(Some(Duration::from_millis(400)), 100);
    for _ in 0..4 {
        s.transcribe(plain()).await.expect("job");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            s.snapshot().loaded,
            "a job within the idle time keeps it loaded"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_without_a_job_is_still_unloaded_when_idle() {
    let (s, _) = start("ok.gguf");
    s.set_idle_unload(Some(Duration::from_millis(300)), 100);
    s.warm().await.expect("warm");
    assert!(s.snapshot().loaded);
    wait_for("unloaded", || !s.snapshot().loaded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_idle_time_keeps_the_model_loaded() {
    let (s, _) = start("ok.gguf");
    s.set_idle_unload(Some(Duration::from_millis(200)), 100);
    s.set_idle_unload(None, 100);
    s.transcribe(plain()).await.expect("job");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(s.snapshot().loaded);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_load_leaves_only_a_load_failure() {
    let (s, _) = start("x-fail-load.gguf");
    let _ = s.transcribe(plain()).await;
    assert_eq!(
        s.snapshot().state,
        State::Error(ErrorReason::ModelLoadFailed)
    );
    s.retry_load().await;
    assert_eq!(s.snapshot().state, State::Ready);

    let (cfg, _rx) = config(None);
    let s = Supervisor::new(cfg);
    s.retry_load().await;
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::NoModel));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn self_test_runs_its_jobs_while_loading_and_refuses_others() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.self_test(vec![command(3, 30), plain()]).await }
    });
    wait_for("loading", || s.snapshot().state == State::Loading).await;
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::NotReady(NotReadyWhy::Loading))
    ));
    let results = task.await.expect("join").expect("self-test");
    let results = results.expect("nothing stopped it");
    assert_eq!(results.len(), 2);
    assert_eq!(results[1].transcript.raw, "fake transcript of 1000 ms");
    assert!(results[0].compute_ms >= 300, "{}", results[0].compute_ms);
    assert_eq!(s.snapshot().state, State::Ready);
    assert!(s.snapshot().loaded);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn self_test_failure_is_reported_and_failed_self_test_is_an_error() {
    let (s, _) = start("ok.gguf");
    assert!(matches!(
        s.self_test(vec![command(1, 0)]).await,
        Err(JobError::Failed(FailCause::Crashed))
    ));
    assert_eq!(s.snapshot().state, State::Ready);
    s.fail_self_test().await;
    assert_eq!(
        s.snapshot().state,
        State::Error(ErrorReason::SelfTestFailed)
    );
    s.retry_load().await;
    assert_eq!(s.snapshot().state, State::Ready, "utter reload tries again");
}

/// The job's time is measured by utter around the whole exchange.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_time_is_measured_by_the_daemon() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("load");
    let t0 = std::time::Instant::now();
    let done = s.transcribe(command(3, 30)).await.expect("job");
    let wall = t0.elapsed().as_millis() as u64;
    assert!(done.compute_ms >= 300, "{}", done.compute_ms);
    assert!(done.compute_ms <= wall, "{} > {wall}", done.compute_ms);
}

// ---------- stopping the job from the command line (`utter cancel`) ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_mid_job_fails_it_unloads_and_counts_nothing() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    for round in 0..4 {
        let task = tokio::spawn({
            let s = s.clone();
            async move { s.transcribe(command(3, 300)).await }
        });
        wait_for("busy and loaded", || {
            s.snapshot().busy && s.snapshot().loaded
        })
        .await;
        let pid = s.snapshot().worker_pid.expect("pid");
        s.stop_job();
        assert!(
            matches!(
                task.await.expect("join"),
                Err(JobError::Failed(FailCause::Stopped))
            ),
            "round {round}"
        );
        assert!(!pid_alive(pid), "the worker is ended");
        assert!(!s.snapshot().loaded, "the model is unloaded");
        assert_eq!(
            s.snapshot().state,
            State::Ready,
            "not a crash, round {round}"
        );
    }
    s.transcribe(plain())
        .await
        .expect("the next job loads again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_while_idle_unloads_the_model() {
    let (s, _) = start("ok.gguf");
    s.transcribe(plain()).await.expect("job");
    let pid = s.snapshot().worker_pid.expect("pid");
    s.stop_job();
    wait_for("unloaded", || !s.snapshot().loaded).await;
    assert!(!pid_alive(pid));
    assert_eq!(s.snapshot().state, State::Ready);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_during_a_load_ends_it() {
    let (s, _) = start("slow-load-1500.gguf");
    let s = Arc::new(s);
    let task = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(plain()).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    s.stop_job();
    assert!(matches!(
        task.await.expect("join"),
        Err(JobError::Failed(FailCause::Stopped))
    ));
    assert!(!s.snapshot().loaded);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_switch_waiting_for_the_job_applies_after_a_stop() {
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
    s.set_model(Some(spec("ok.gguf", "m-2")));
    s.stop_job();
    assert!(task.await.expect("join").is_err());
    assert_eq!(
        s.transcribe(plain()).await.expect("job").model.as_str(),
        "m-2"
    );
}

// --- The worker sandbox (Stage B M3). A stand-in for sandbox-exec runs the program
// after its `-p <profile> -D ...` arguments, so these tests need no real sandbox.

struct Sandboxed {
    _dir: tempfile::TempDir,
    models: std::path::PathBuf,
    args_file: std::path::PathBuf,
    /// What the stand-in answers for the sandbox probe.
    answer: std::path::PathBuf,
    /// One line per probe run.
    probes: std::path::PathBuf,
}

/// A home for sandboxed runs: a models folder with the fake model files, and a
/// stand-in `sandbox-exec` (`exit` = what it does instead of running the worker).
fn sandboxed(exit: Option<u8>) -> (Sandboxed, utter_daemon::sandbox::Setup) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let root = std::fs::canonicalize(dir.path()).expect("real");
    let models = root.join("models");
    std::fs::create_dir(&models).expect("models");
    for f in [
        "ok.gguf",
        "cpu-backend.gguf",
        "no-backend.gguf",
        "crash-load.gguf",
    ] {
        std::fs::write(models.join(f), b"fake").expect("model");
    }
    // The self-check's folders: the home is the models folder's parent.
    std::fs::create_dir(root.join("state")).expect("state");
    let args_file = root.join("wrapper-args");
    let answer = root.join("probe-answer");
    std::fs::write(&answer, utter_daemon::sandbox::EXPECTED).expect("answer");
    let probes = root.join("probe-runs");
    let wrapper = root.join("sandbox-exec");
    // The probe gets the prepared answer (and is counted); a worker runs, or `exit`.
    let probe = format!(
        "case \"$*\" in *--sandbox-probe) cat > /dev/null; echo run >> '{}'; cat '{}'; exit 0;; esac\n",
        probes.display(),
        answer.display()
    );
    let body = match exit {
        Some(code) => format!("#!/bin/sh\n{probe}exit {code}\n"),
        None => format!(
            "#!/bin/sh\n{probe}[ \"$1\" = -p ] || exit 64\nshift 2\nwhile [ \"$1\" = -D ]; do echo \"$2\" >> '{}'; shift 2; done\nexec \"$@\"\n",
            args_file.display()
        ),
    };
    std::fs::write(&wrapper, body).expect("wrapper");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let setup = utter_daemon::sandbox::Setup {
        exe: env!("CARGO_BIN_EXE_utter-fake-worker").into(),
        models: models.clone(),
        cache_root: Some(root.clone()),
        sandbox_exec: wrapper,
    };
    (
        Sandboxed {
            _dir: dir,
            models,
            args_file,
            answer,
            probes,
        },
        setup,
    )
}

fn start_sandboxed(
    file: &str,
    exit: Option<u8>,
) -> (Supervisor, UnboundedReceiver<Event>, Sandboxed) {
    let (home, setup) = sandboxed(exit);
    let mut spec = spec(file, "m-1");
    spec.model_path = home.models.join(file);
    let (mut cfg, rx) = config(Some(spec));
    cfg.sandbox = Some(setup);
    (Supervisor::new(cfg), rx, home)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_worker_runs_through_sandbox_exec_with_real_paths() {
    let (s, _, home) = start_sandboxed("ok.gguf", None);
    let r = s.transcribe(plain()).await.expect("job");
    assert_eq!(r.transcript.raw, "fake transcript of 1000 ms");
    let defined = std::fs::read_to_string(&home.args_file).expect("the wrapper ran");
    assert!(
        defined.contains(&format!("MODELS={}", home.models.display())),
        "{defined}"
    );
    assert!(defined.contains("CACHE_ROOT="), "{defined}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandbox_that_cannot_start_is_a_sandbox_error_not_a_crash_loop() {
    let (s, _, _home) = start_sandboxed("ok.gguf", Some(71));
    for _ in 0..3 {
        assert!(s.transcribe(plain()).await.is_err());
    }
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::Sandbox));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_sandbox_exec_is_a_sandbox_error_at_once() {
    let (home, mut setup) = sandboxed(None);
    setup.sandbox_exec = home.models.join("no-such-sandbox-exec");
    let mut spec = spec("ok.gguf", "m-1");
    spec.model_path = home.models.join("ok.gguf");
    let (mut cfg, _rx) = config(Some(spec));
    cfg.sandbox = Some(setup);
    let s = Supervisor::new(cfg);
    assert!(s.transcribe(plain()).await.is_err());
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::Sandbox));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cpu_inside_the_sandbox_is_an_error_and_frees_the_worker() {
    let (s, _, _home) = start_sandboxed("cpu-backend.gguf", None);
    assert!(s.transcribe(plain()).await.is_err());
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::SandboxCpu));
    wait_for("worker ended", || s.snapshot().worker_pid.is_none()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_made_for_the_cpu_runs_inside_the_sandbox() {
    let (home, setup) = sandboxed(None);
    let (mut cfg, _rx) = config(Some(LoadSpec {
        model_path: home.models.join("cpu-backend.gguf"),
        on_cpu: true,
        ..spec("unused", "m-1")
    }));
    cfg.sandbox = Some(setup);
    let s = Supervisor::new(cfg);
    s.transcribe(plain()).await.expect("job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cpu_without_the_sandbox_is_allowed() {
    let (s, _, _home) = start_sandboxed("cpu-backend.gguf", None);
    s.change_sandbox(false).await;
    s.transcribe(plain()).await.expect("job runs unsandboxed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_the_sandbox_off_clears_its_error_and_back_on_restarts_the_worker() {
    let (s, _, home) = start_sandboxed("ok.gguf", Some(71));
    let _ = s.transcribe(plain()).await;
    let _ = s.transcribe(plain()).await;
    let _ = s.transcribe(plain()).await;
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::Sandbox));
    s.change_sandbox(false).await;
    s.transcribe(plain())
        .await
        .expect("runs without the sandbox");
    let unsandboxed = s.snapshot().worker_pid.expect("worker");
    s.change_sandbox(true).await;
    wait_for("the unsandboxed worker ended", || !pid_alive(unsandboxed)).await;
    drop(home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_outside_the_models_folder_is_a_sandbox_error() {
    let (home, setup) = sandboxed(None);
    let outside = home.models.parent().expect("root").join("elsewhere.gguf");
    std::fs::write(&outside, b"fake").expect("model");
    let mut spec = spec("ok.gguf", "m-1");
    spec.model_path = outside;
    let (mut cfg, _rx) = config(Some(spec));
    cfg.sandbox = Some(setup);
    let s = Supervisor::new(cfg);
    assert!(s.transcribe(plain()).await.is_err());
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::Sandbox));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_reached_through_a_link_is_loaded_by_its_real_path() {
    let (home, setup) = sandboxed(None);
    let link = home.models.parent().expect("root").join("models-link");
    std::os::unix::fs::symlink(&home.models, &link).expect("link");
    let mut spec = spec("ok.gguf", "m-1");
    spec.model_path = link.join("ok.gguf");
    let (mut cfg, _rx) = config(Some(spec));
    cfg.sandbox = Some(setup);
    let s = Supervisor::new(cfg);
    s.transcribe(plain())
        .await
        .expect("the real path is inside the models folder");
}

fn probe_runs(home: &Sandboxed) -> usize {
    std::fs::read_to_string(&home.probes).map_or(0, |s| s.lines().count())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sandbox_is_checked_once_before_the_first_worker_starts() {
    let (s, _rx, home) = start_sandboxed("ok.gguf", None);
    assert_eq!(s.snapshot().sandbox_check, SandboxCheck::NotRun);
    s.transcribe(plain()).await.expect("job");
    assert_eq!(probe_runs(&home), 1);
    assert_eq!(s.snapshot().sandbox_check, SandboxCheck::Passed);
    s.request_unload();
    s.transcribe(plain()).await.expect("job after an unload");
    assert_eq!(probe_runs(&home), 1, "not again for the next worker");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leaking_sandbox_never_starts_a_worker_until_the_setting_changes() {
    let (s, _rx, home) = start_sandboxed("ok.gguf", None);
    std::fs::write(&home.answer, "canary\tallowed\n").expect("answer");
    assert!(s.transcribe(plain()).await.is_err());
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::Sandbox));
    assert_eq!(s.snapshot().sandbox_check, SandboxCheck::Leaked);
    assert!(!home.args_file.exists(), "no worker ever started");
    s.retry_load().await;
    assert_eq!(
        s.snapshot().state,
        State::Error(ErrorReason::Sandbox),
        "a reload does not clear a leak"
    );
    s.change_sandbox(false).await;
    std::fs::write(&home.answer, utter_daemon::sandbox::EXPECTED).expect("answer");
    s.change_sandbox(true).await;
    s.transcribe(plain())
        .await
        .expect("checked again, and passed");
    assert_eq!(probe_runs(&home), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_that_could_not_run_fails_the_job_and_is_tried_again() {
    let (s, _rx, home) = start_sandboxed("ok.gguf", None);
    std::fs::write(&home.answer, "").expect("no answer");
    assert!(s.transcribe(plain()).await.is_err());
    assert_eq!(s.snapshot().state, State::Ready, "once is not an error");
    std::fs::write(&home.answer, utter_daemon::sandbox::EXPECTED).expect("answer");
    s.transcribe(plain()).await.expect("tried again");
    assert_eq!(probe_runs(&home), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_worker_that_dies_before_its_hello_is_a_sandbox_error_at_once() {
    let (s, _rx, _home) = start_sandboxed("ok.gguf", Some(71));
    assert!(s.transcribe(plain()).await.is_err());
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::Sandbox));
    s.retry_load().await;
    assert_eq!(
        s.snapshot().state,
        State::Ready,
        "not a leak: a reload tries again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_backend_inside_the_sandbox_is_the_cpu_error() {
    let (s, _rx, _home) = start_sandboxed("no-backend.gguf", None);
    assert!(s.transcribe(plain()).await.is_err());
    assert_eq!(s.snapshot().state, State::Error(ErrorReason::SandboxCpu));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crashed_sandboxed_worker_leaves_nothing_in_its_cache() {
    let (s, _rx, home) = start_sandboxed("crash-load.gguf", None);
    let cache = home
        .models
        .parent()
        .expect("root")
        .join("local.utter.worker");
    std::fs::create_dir_all(&cache).expect("cache");
    std::fs::write(cache.join("planted"), "x").expect("planted");
    assert!(s.transcribe(plain()).await.is_err());
    assert!(cache.is_dir());
    assert!(!cache.join("planted").exists(), "wiped after the crash");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_job_runs_after_the_busy_one_instead_of_getting_busy() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let first = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 50)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    let waited = s.transcribe_waiting(plain(), Duration::from_secs(10)).await;
    assert!(waited.is_ok(), "{waited:?}");
    first.await.expect("join").expect("first job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_job_gives_up_as_busy_after_its_wait() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let first = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 100)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    let started = Instant::now();
    let waited = s
        .transcribe_waiting(plain(), Duration::from_millis(300))
        .await;
    assert!(matches!(waited, Err(JobError::Busy { .. })), "{waited:?}");
    assert!(started.elapsed() < Duration::from_millis(900));
    first.await.expect("join").expect("first job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_job_does_not_wait_out_an_error() {
    let (s, _) = start("ok.gguf");
    s.change_model(None).await;
    let started = Instant::now();
    let waited = s.transcribe_waiting(plain(), Duration::from_secs(10)).await;
    assert!(matches!(waited, Err(JobError::NotReady(_))), "{waited:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_api_job_is_still_refused_while_a_waiting_job_holds_the_turn() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let first = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 60)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    let waiting = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe_waiting(plain(), Duration::from_secs(10)).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::Busy { .. })
    ));
    first.await.expect("join").expect("first");
    waiting.await.expect("join").expect("the waiting job ran");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dictation_goes_ahead_of_an_app_that_was_waiting_first() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let first = tokio::spawn({
        let s = s.clone();
        async move { s.transcribe(command(3, 60)).await }
    });
    wait_for("busy", || s.snapshot().busy).await;
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let app = tokio::spawn({
        let (s, order) = (s.clone(), order.clone());
        async move {
            let ticket = s
                .queue()
                .reserve(utter_daemon::queue::Who::App("app".parse().expect("name")))
                .expect("ticket");
            let permit = ticket
                .turn(
                    Duration::from_secs(1),
                    tokio::time::Instant::now() + Duration::from_secs(10),
                )
                .await
                .expect("turn");
            order.lock().expect("lock").push("app");
            s.run_with(plain(), permit).await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let dictation = tokio::spawn({
        let (s, order) = (s.clone(), order.clone());
        async move {
            let permit = s
                .dictation_turn(Duration::from_secs(1), Duration::from_secs(10))
                .await
                .expect("turn");
            order.lock().expect("lock").push("dictation");
            s.run_with(plain(), permit).await
        }
    });
    first.await.expect("join").expect("first");
    dictation.await.expect("join").expect("dictation ran");
    app.await.expect("join").expect("app ran");
    assert_eq!(*order.lock().expect("lock"), vec!["dictation", "app"]);
}

// ---- Activity-aware idle unload (spec 2026-12-16) ----

fn start_present(present: Option<Arc<std::sync::atomic::AtomicBool>>) -> Supervisor {
    let (mut cfg, _rx) = config(Some(spec("ok.gguf", "m-1")));
    cfg.presence = present.map(|flag| -> utter_daemon::supervisor::PresenceProbe {
        utter_daemon::supervisor::PresenceProbe(Arc::new(move || {
            flag.load(std::sync::atomic::Ordering::SeqCst)
        }))
    });
    Supervisor::new(cfg)
}

fn flag(at_mac: bool) -> Arc<std::sync::atomic::AtomicBool> {
    Arc::new(std::sync::atomic::AtomicBool::new(at_mac))
}

async fn unloaded_within(s: &Supervisor, ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if !s.snapshot().loaded && s.snapshot().worker_pid.is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_unload_waits_longer_while_user_at_mac() {
    let s = start_present(Some(flag(true)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 200);
    s.transcribe(plain()).await.expect("job");
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(
        s.snapshot().loaded,
        "kept past the idle time while at the Mac"
    );
    assert!(
        unloaded_within(&s, 400).await,
        "unloaded at twice the idle time"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_unload_on_time_when_user_away() {
    let s = start_present(Some(flag(false)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 200);
    s.transcribe(plain()).await.expect("job");
    assert!(
        unloaded_within(&s, 450).await,
        "away: unloaded at the idle time"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extension_happens_only_once() {
    let s = start_present(Some(flag(true)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 150);
    s.transcribe(plain()).await.expect("job");
    assert!(
        unloaded_within(&s, 650).await,
        "unloaded at 1.5 times the idle time although still at the Mac"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn percent_100_means_no_extension() {
    let s = start_present(Some(flag(true)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 100);
    s.transcribe(plain()).await.expect("job");
    assert!(unloaded_within(&s, 450).await, "100 % adds no time");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_probe_unloads_on_time() {
    let s = start_present(None);
    s.set_idle_unload(Some(Duration::from_millis(300)), 200);
    s.transcribe(plain()).await.expect("job");
    assert!(unloaded_within(&s, 450).await, "no probe: as before");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_during_extension_restarts_idle_time() {
    let s = start_present(Some(flag(true)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 200);
    s.transcribe(plain()).await.expect("job");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(s.snapshot().loaded, "in the extension");
    s.transcribe(plain()).await.expect("second job");
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(
        s.snapshot().loaded,
        "a job in the extension starts a new full cycle (with its own extension)"
    );
    assert!(unloaded_within(&s, 400).await, "then unloads");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressure_unload_ignores_extension() {
    let s = start_present(Some(flag(true)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 400);
    s.transcribe(plain()).await.expect("job");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(s.snapshot().loaded, "in the extension");
    s.request_unload();
    assert!(
        unloaded_within(&s, 200).await,
        "an unload request wins at once"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_idle_settings_during_extension_still_unloads() {
    let s = start_present(Some(flag(true)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 400);
    s.transcribe(plain()).await.expect("job");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(s.snapshot().loaded, "in the extension");
    s.set_idle_unload(Some(Duration::from_millis(100)), 100);
    assert!(unloaded_within(&s, 300).await, "new settings apply");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_unload_at_moves_when_extended() {
    let s = start_present(Some(flag(true)));
    s.set_idle_unload(Some(Duration::from_millis(300)), 200);
    s.transcribe(plain()).await.expect("job");
    // The snapshot with the new idle time is published just after the reply.
    let mut before = None;
    for _ in 0..50 {
        before = s.snapshot().unload_at;
        if before.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let before = before.expect("deadline before");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let after = s.snapshot().unload_at.expect("deadline in the extension");
    assert!(
        after >= before + Duration::from_millis(250),
        "extended deadline is later"
    );
}

// ---- live jobs

/// The caller's side of a live job.
struct Live {
    pieces: tokio::sync::mpsc::Sender<Vec<i16>>,
    finish: Option<tokio::sync::oneshot::Sender<()>>,
    texts: tokio::sync::watch::Receiver<LiveText>,
    ended: tokio::task::JoinHandle<LiveEnded>,
}

impl Live {
    async fn begin(s: &Arc<Supervisor>) -> Live {
        let (pieces, pieces_rx) = tokio::sync::mpsc::channel(300);
        let (finish, finish_rx) = tokio::sync::oneshot::channel();
        let (texts_tx, texts) = tokio::sync::watch::channel(LiveText::default());
        let permit = s
            .dictation_turn(Duration::ZERO, Duration::from_secs(5))
            .await
            .expect("slot");
        let job = LiveJob {
            id: new_id(),
            opts: JobOptions::default(),
            pieces: pieces_rx,
            finish: finish_rx,
            texts: texts_tx,
        };
        let s = s.clone();
        Live {
            pieces,
            finish: Some(finish),
            texts,
            ended: tokio::spawn(async move { s.live(job, permit).await }),
        }
    }
    async fn feed(&self, samples: &[i16]) {
        self.pieces.send(samples.to_vec()).await.expect("fed");
    }
    async fn text_is(&mut self, want: &str) {
        tokio::time::timeout(Duration::from_secs(5), self.texts.wait_for(|t| t.0 == want))
            .await
            .unwrap_or_else(|_| panic!("no live text {want:?}"))
            .expect("text");
    }
    async fn finish(mut self) -> LiveEnded {
        self.finish.take().expect("once").send(()).expect("running");
        self.ended.await.expect("join")
    }
    async fn cancel(mut self) -> LiveEnded {
        drop(self.finish.take());
        self.ended.await.expect("join")
    }
}

fn live_command(cmd: i16) -> Vec<i16> {
    let mut s = vec![0i16; 1600];
    s[0] = MAGIC;
    s[1] = cmd;
    s
}

fn start_live() -> Arc<Supervisor> {
    let (mut cfg, _rx) = config(Some(spec("streaming.gguf", "m-1")));
    cfg.live_step_limit = Duration::from_millis(500);
    Arc::new(Supervisor::new(cfg))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_job_shows_text_while_fed_and_finishes_with_everything() {
    let s = start_live();
    let mut live = Live::begin(&s).await;
    live.feed(&[0; 1600]).await;
    live.text_is("1600 samples").await;
    live.feed(&[0; 1600]).await;
    live.text_is("3200 samples").await;
    assert!(s.snapshot().busy);
    for _ in 0..50 {
        live.feed(&[0; 1600]).await;
    }
    let ended = live.finish().await;
    let done = ended.result.expect("ok").expect("finished");
    assert_eq!(
        done.transcript.raw, "83200 samples",
        "all pieces sent before"
    );
    // The slot is handed on, so no app gets in before the full pass.
    assert!(matches!(
        s.transcribe(plain()).await,
        Err(JobError::Busy { .. })
    ));
    let permit = ended.permit.expect("slot kept");
    s.run_with(plain(), permit).await.expect("full pass");
    s.transcribe(plain()).await.expect("slot free again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_live_job_keeps_the_worker() {
    let s = start_live();
    let mut live = Live::begin(&s).await;
    live.feed(&[0; 1600]).await;
    live.text_is("1600 samples").await;
    let pid = s.snapshot().worker_pid;
    let ended = live.cancel().await;
    assert!(matches!(ended.result, Ok(None)));
    let done = s
        .run_with(plain(), ended.permit.expect("slot"))
        .await
        .expect("full pass");
    assert!(done.load_ms.is_none(), "model still loaded");
    assert_eq!(s.snapshot().worker_pid, pid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_job_whose_caller_goes_away_is_cancelled_and_frees_the_slot() {
    let s = start_live();
    let mut live = Live::begin(&s).await;
    live.feed(&[0; 1600]).await;
    live.text_is("1600 samples").await;
    live.ended.abort();
    wait_for("slot free", || !s.snapshot().busy && !s.queue().active()).await;
    let done = s.transcribe(plain()).await.expect("next job");
    assert!(done.load_ms.is_none(), "model still loaded");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_job_that_fails_crashes_or_hangs_leaves_the_full_pass_working() {
    for (cmd, want) in [
        (4, LiveError::Job(JobError::BadAudio)),
        (1, LiveError::Job(JobError::Failed(FailCause::Crashed))),
        (2, LiveError::Job(JobError::Timeout)),
    ] {
        let s = start_live();
        let live = Live::begin(&s).await;
        live.feed(&live_command(cmd)).await;
        if cmd != 2 {
            // It ends by itself, while the recording goes on.
            wait_for("ended", || live.ended.is_finished()).await;
            assert!(live.pieces.send(vec![0; 1600]).await.is_err(), "closed");
            let ended = live.ended.await.expect("join");
            assert_eq!(ended.result.expect_err("failed"), want);
            s.run_with(plain(), ended.permit.expect("slot"))
                .await
                .expect("full pass");
        } else {
            // A cancel skips what is still queued: wait until the worker has the command.
            wait_for("taken", || live.pieces.capacity() == 300).await;
            let ended = live.cancel().await;
            assert_eq!(ended.result.expect_err("failed"), want);
            s.run_with(plain(), ended.permit.expect("slot"))
                .await
                .expect("full pass");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_that_cannot_stream_gives_no_live_text() {
    let (s, _) = start("ok.gguf");
    let s = Arc::new(s);
    let live = Live::begin(&s).await;
    let ended = live.ended.await.expect("join");
    assert_eq!(ended.result.expect_err("refused"), LiveError::NoStreaming);
    s.run_with(plain(), ended.permit.expect("slot"))
        .await
        .expect("full pass");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn utter_cancel_ends_a_live_job() {
    let s = start_live();
    let mut live = Live::begin(&s).await;
    live.feed(&[0; 1600]).await;
    live.text_is("1600 samples").await;
    s.stop_job();
    let ended = live.ended.await.expect("join");
    assert_eq!(
        ended.result.expect_err("stopped"),
        LiveError::Job(JobError::Failed(FailCause::Stopped))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_crashes_rest_live_words_but_never_stop_the_full_pass() {
    let s = start_live();
    // One ordinary crash, so that two counted live ones would make a crash loop (3).
    s.transcribe(command(1, 0)).await.expect_err("crash");
    let mut errors = Vec::new();
    for _ in 0..5 {
        let live = Live::begin(&s).await;
        let _ = live.pieces.send(live_command(1)).await;
        let ended = live.ended.await.expect("join");
        errors.push(ended.result.expect_err("no live words"));
        s.run_with(plain(), ended.permit.expect("slot"))
            .await
            .expect("full pass");
    }
    let crashed = LiveError::Job(JobError::Failed(FailCause::Crashed));
    let resting = LiveError::Resting;
    assert_eq!(errors, [crashed, crashed, resting, resting, resting]);
    assert!(matches!(s.snapshot().state, State::Ready));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_slow_to_take_the_last_pieces_has_one_limit_for_all_of_them() {
    let s = start_live();
    let live = Live::begin(&s).await;
    // Each piece fills the pipe, and takes less than the limit for one step.
    let mut slow = vec![0i16; 40_000];
    slow[..3].copy_from_slice(&[MAGIC, 3, 30]);
    for _ in 0..12 {
        live.feed(&slow).await;
    }
    let started = std::time::Instant::now();
    let ended = live.finish().await;
    assert_eq!(
        ended.result.expect_err("too slow"),
        LiveError::Job(JobError::Timeout)
    );
    let took = started.elapsed();
    assert!(took < Duration::from_millis(2_500), "{took:?}");
}

#[test]
fn live_text_debug_shows_only_its_length() {
    let shown = format!("{:?}", LiveText("my secret".into()));
    assert!(!shown.contains("secret") && shown.contains('9'), "{shown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_workers_graphics_memory_and_the_models_size_reach_the_memory_guard() {
    let dir = tempfile::tempdir().expect("tempdir");
    let model = dir.path().join("gpu-200.gguf");
    std::fs::write(&model, vec![0u8; 12_345]).expect("model file");
    let (cfg, _) = config(Some(LoadSpec {
        model_path: model,
        ..spec("unused", "m-1")
    }));
    let s = Supervisor::new(cfg);
    assert_eq!(s.memory().graphics(), 0);
    s.transcribe(plain()).await.expect("job");
    wait_for("the report after the job", || {
        s.memory().graphics() == 200 << 20
    })
    .await;
    assert_eq!(s.memory().model(), 12_345);
    s.request_unload();
    wait_for("nothing once the worker is gone", || {
        s.memory().graphics() == 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn choosing_another_model_reads_its_size_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, second) = (dir.path().join("a.gguf"), dir.path().join("b.gguf"));
    std::fs::write(&first, vec![0u8; 1_000]).expect("first");
    std::fs::write(&second, vec![0u8; 3_000]).expect("second");
    let (cfg, _) = config(Some(LoadSpec {
        model_path: first,
        ..spec("unused", "m-1")
    }));
    let s = Supervisor::new(cfg);
    assert_eq!(s.memory().model(), 1_000);
    s.set_model(Some(LoadSpec {
        model_path: second,
        ..spec("unused", "m-2")
    }));
    wait_for("the new model's size", || s.memory().model() == 3_000).await;
}
