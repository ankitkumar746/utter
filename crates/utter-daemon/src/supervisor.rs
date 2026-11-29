//! Runs transcription jobs in a worker process, one at a time.
//!
//! One task, the owner, holds the worker's `Child` and does everything that touches it.
//! Callers talk to the owner through messages and read its state from a snapshot that is
//! replaced, never locked. Cancel, timeout and the hard memory limit end the worker
//! (the engine's own cancel is not honoured). A worker that exits, mid-job or idle,
//! counts as a crash; three within a minute put the supervisor in `error` for a cool-down,
//! and three more before a job succeeds keep it there until [`Supervisor::reset`].

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io;
use std::ops::Range;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use utter_core::ids::TranscriptionId;
use utter_core::proto::{
    FromWorker, LoadSpec, PROTO_VERSION, ToWorker, check_header_len, encode_header, parse_header,
};
use utter_core::types::{ErrorCode, JobOptions, ModelId, Transcript};

use crate::health::{ErrorReason, HealthSnapshot, State};

/// How to start a worker process.
#[derive(Debug, Clone)]
pub struct WorkerSpawn {
    /// The program (the `utter` binary, or the fake worker in tests).
    pub program: PathBuf,
    /// Its arguments (for `utter`: the hidden `worker` subcommand).
    pub args: Vec<OsString>,
}

/// Settings for a [`Supervisor`].
#[derive(Debug)]
pub struct SupervisorConfig {
    /// How to start a worker.
    pub spawn: WorkerSpawn,
    /// The model to load, or `None` when no model is chosen (state `error`).
    pub model: Option<LoadSpec>,
    /// Longest a worker may take to start and load the model.
    pub load_limit: Duration,
    /// The window in which crashes are counted.
    pub crash_window: Duration,
    /// Crashes within the window that stop the supervisor.
    pub crash_limit: u32,
    /// How long the first crash loop (and the memory limit) keeps it stopped.
    pub crash_cooldown: Duration,
    /// Where state changes are reported, for the log and notifications.
    pub events: Option<mpsc::UnboundedSender<Event>>,
}

/// One transcription.
#[derive(Debug, Clone)]
pub struct Job {
    /// The transcription's ID.
    pub id: TranscriptionId,
    /// The uploaded bytes, shared so the daemon can keep them for history.
    pub audio: Arc<[u8]>,
    /// Where the PCM samples (16-bit little-endian, 16 kHz mono) are within `audio`.
    pub pcm: Range<usize>,
    /// Options for the engine.
    pub opts: JobOptions,
    /// Longest the transcription may take, from when the audio starts being sent.
    pub limit: Duration,
    /// How long it is expected to take, for `Retry-After`.
    pub estimate: Option<Duration>,
}

/// A finished transcription.
#[derive(Debug, Clone)]
pub struct JobResult {
    /// The engine's output.
    pub transcript: Transcript,
    /// The model that produced it.
    pub model: ModelId,
    /// Time the engine spent.
    pub compute_ms: u64,
    /// Time spent loading the model first, if it had to be loaded.
    pub load_ms: Option<u64>,
}

/// Why a job failed inside utter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailCause {
    /// The worker died.
    Crashed,
    /// The worker did not finish loading within the load limit.
    LoadTimeout,
    /// The worker sent something unexpected.
    Protocol,
    /// The engine reported a failure.
    Engine,
}

/// Why a job was not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotReadyWhy {
    /// The model is being loaded ahead of requests.
    Loading,
    /// The supervisor is in `error`.
    Error(ErrorReason),
}

/// Why [`Supervisor::transcribe`] did not return text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    /// Another job is running.
    #[error("busy; retry in {retry_after_s} s")]
    Busy {
        /// When to try again.
        retry_after_s: u32,
    },
    /// Not ready to transcribe.
    #[error("not ready")]
    NotReady(NotReadyWhy),
    /// The job ran past its limit; the worker was ended.
    #[error("the job took too long")]
    Timeout,
    /// The audio cannot be transcribed.
    #[error("the audio cannot be transcribed")]
    BadAudio,
    /// The options do not fit in a request to the worker.
    #[error("the options are too large")]
    BadOptions,
    /// utter failed while working on it.
    #[error("transcription failed")]
    Failed(FailCause),
}

/// Why a worker process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCause {
    /// It died during a job or a load.
    Crashed,
    /// It died while idle.
    DiedIdle,
    /// Ended because a job ran past its limit.
    Timeout,
    /// Ended because the caller gave up.
    Cancelled,
    /// Ended on purpose to free its memory, switch model or shut down.
    Unloaded,
    /// Ended because loading took too long.
    LoadTimeout,
    /// Ended after it failed to load the model.
    LoadFailed,
    /// Ended because it sent something unexpected.
    Protocol,
    /// Ended because it went over the hard memory limit.
    MemoryLimit,
}

/// How a process ended, as far as the system says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitInfo {
    /// The exit code, if it exited.
    pub code: Option<i32>,
    /// The signal, if one ended it.
    pub signal: Option<i32>,
}

/// State changes, for the log and notifications. Numbers and enums only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A worker process started.
    WorkerStarted {
        /// Its process ID.
        pid: Option<u32>,
    },
    /// The model was loaded.
    Loaded {
        /// How long the load took.
        load_ms: u64,
    },
    /// A job finished.
    JobDone {
        /// Engine time.
        compute_ms: u64,
        /// Length of the audio.
        audio_ms: u64,
    },
    /// A worker process ended.
    WorkerExited {
        /// Why.
        cause: ExitCause,
        /// How, if known.
        status: Option<ExitInfo>,
    },
    /// The supervisor entered `error`.
    EnteredError(ErrorReason),
    /// The supervisor left `error`.
    LeftError,
}

/// Runs jobs in a worker process. Create it inside a tokio runtime.
#[derive(Debug)]
pub struct Supervisor {
    requests: mpsc::UnboundedSender<Request>,
    urgent: mpsc::UnboundedSender<ErrorReason>,
    gate: Arc<Semaphore>,
    snapshot: Arc<ArcSwap<HealthSnapshot>>,
}

type Reply<T> = oneshot::Sender<Result<T, JobError>>;

enum Request {
    Job {
        job: Job,
        permit: OwnedSemaphorePermit,
        reply: Reply<JobResult>,
    },
    Warm {
        permit: OwnedSemaphorePermit,
        reply: Reply<()>,
    },
    Unload,
    SetModel(Option<LoadSpec>),
    Reset(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

impl Supervisor {
    /// Starts the supervisor. No worker runs until a job or [`Supervisor::warm`] needs one.
    pub fn new(cfg: SupervisorConfig) -> Supervisor {
        let (requests, requests_rx) = mpsc::unbounded_channel();
        let (urgent, urgent_rx) = mpsc::unbounded_channel();
        let error = cfg.model.is_none().then_some(ErrorReason::NoModel);
        let snapshot = Arc::new(ArcSwap::from_pointee(HealthSnapshot {
            state: error.map_or(State::Ready, State::Error),
            loaded: false,
            busy: false,
            model: cfg.model.as_ref().map(|m| m.model_id.clone()),
            worker_pid: None,
            busy_until: None,
        }));
        let owner = Owner {
            spawn: cfg.spawn,
            model: cfg.model,
            load_limit: cfg.load_limit,
            crash_window: cfg.crash_window,
            crash_limit: cfg.crash_limit,
            crash_cooldown: cfg.crash_cooldown,
            events: cfg.events,
            requests: requests_rx,
            urgent: urgent_rx,
            snapshot: snapshot.clone(),
            worker: None,
            error,
            crashes: VecDeque::new(),
            looped_once: false,
            cooldown_until: None,
            busy: false,
            busy_until: None,
            loading: false,
        };
        tokio::spawn(owner.run());
        Supervisor {
            requests,
            urgent,
            gate: Arc::new(Semaphore::new(1)),
            snapshot,
        }
    }

    /// Transcribes one job. Returns at once with `Busy` or `NotReady` if it cannot start.
    /// Dropping the returned future (a client hanging up) ends the job and the worker,
    /// unless the model is still loading, in which case the load is kept.
    pub async fn transcribe(&self, job: Job) -> Result<JobResult, JobError> {
        let pcm = &job.pcm;
        if pcm.start > pcm.end || pcm.end > job.audio.len() || !pcm.len().is_multiple_of(2) {
            return Err(JobError::BadAudio);
        }
        let permit = self.admit()?;
        let (reply, answer) = oneshot::channel();
        self.send(Request::Job { job, permit, reply })?;
        answer
            .await
            .unwrap_or(Err(JobError::Failed(FailCause::Crashed)))
    }

    /// Loads the model with no job (unload off, the self-test). State `loading` meanwhile,
    /// and jobs get `NotReady`.
    pub async fn warm(&self) -> Result<(), JobError> {
        let permit = self.admit()?;
        let (reply, answer) = oneshot::channel();
        self.send(Request::Warm { permit, reply })?;
        answer
            .await
            .unwrap_or(Err(JobError::Failed(FailCause::Crashed)))
    }

    /// Ends the worker to free its memory: now if idle, or right after the current job.
    pub fn request_unload(&self) {
        let _ = self.requests.send(Request::Unload);
    }

    /// Ends the worker at once, even mid-job (the hard memory limit). The job fails and
    /// the supervisor stays in `error` for the cool-down.
    pub fn end_worker(&self, reason: ErrorReason) {
        let _ = self.urgent.send(reason);
    }

    /// Switches model, after the current job if one is running.
    pub fn set_model(&self, model: Option<LoadSpec>) {
        let _ = self.requests.send(Request::SetModel(model));
    }

    /// Leaves any `error` state and forgets past crashes.
    pub async fn reset(&self) {
        let (ack, done) = oneshot::channel();
        if self.requests.send(Request::Reset(ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// Ends the worker and stops the supervisor, after the current job.
    pub async fn shutdown(&self) {
        let (ack, done) = oneshot::channel();
        if self.requests.send(Request::Shutdown(ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// The current state. Never waits.
    pub fn snapshot(&self) -> Arc<HealthSnapshot> {
        self.snapshot.load_full()
    }

    fn admit(&self) -> Result<OwnedSemaphorePermit, JobError> {
        let refuse = |snap: &HealthSnapshot| match snap.state {
            State::Error(reason) => Some(JobError::NotReady(NotReadyWhy::Error(reason))),
            State::Loading => Some(JobError::NotReady(NotReadyWhy::Loading)),
            State::Ready => None,
        };
        if let Some(e) = refuse(&self.snapshot.load()) {
            return Err(e);
        }
        self.gate.clone().try_acquire_owned().map_err(|_| {
            let snap = self.snapshot.load();
            refuse(&snap).unwrap_or(JobError::Busy {
                retry_after_s: retry_after(&snap),
            })
        })
    }

    fn send(&self, request: Request) -> Result<(), JobError> {
        self.requests
            .send(request)
            .map_err(|_| JobError::Failed(FailCause::Crashed))
    }
}

/// Seconds until the running job is expected to finish, rounded up, at least 1.
fn retry_after(snap: &HealthSnapshot) -> u32 {
    snap.busy_until.map_or(1, |until| {
        let left = until.saturating_duration_since(std::time::Instant::now());
        let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        u32::try_from(secs).unwrap_or(u32::MAX).max(1)
    })
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    frames: mpsc::Receiver<Result<FromWorker, ()>>,
    pid: Option<u32>,
    greeted: bool,
    loaded: Option<ModelId>,
}

struct Owner {
    spawn: WorkerSpawn,
    model: Option<LoadSpec>,
    load_limit: Duration,
    crash_window: Duration,
    crash_limit: u32,
    crash_cooldown: Duration,
    events: Option<mpsc::UnboundedSender<Event>>,
    requests: mpsc::UnboundedReceiver<Request>,
    urgent: mpsc::UnboundedReceiver<ErrorReason>,
    snapshot: Arc<ArcSwap<HealthSnapshot>>,
    worker: Option<Worker>,
    error: Option<ErrorReason>,
    crashes: VecDeque<Instant>,
    looped_once: bool,
    cooldown_until: Option<Instant>,
    busy: bool,
    busy_until: Option<std::time::Instant>,
    loading: bool,
}

enum Wake {
    Request(Option<Request>),
    Urgent(Option<ErrorReason>),
    Exited(io::Result<ExitStatus>),
    CooldownOver,
}

enum Outcome {
    Done {
        transcript: Transcript,
        compute_ms: u64,
    },
    EngineFailed(ErrorCode),
    BadOptions,
    Timeout,
    Cancelled,
    Crashed,
    Protocol,
    Interrupted(ErrorReason),
}

enum LoadStep {
    Loaded(u64),
    TimedOut,
    Died,
    WrongVersion,
    Refused,
    Unexpected,
}

impl Owner {
    async fn run(mut self) {
        loop {
            self.publish();
            let wake = tokio::select! {
                r = self.requests.recv() => Wake::Request(r),
                u = self.urgent.recv() => Wake::Urgent(u),
                s = wait_exit(&mut self.worker) => Wake::Exited(s),
                () = sleep_until_opt(self.cooldown_until) => Wake::CooldownOver,
            };
            match wake {
                Wake::Request(Some(request)) => {
                    if !self.handle(request).await {
                        return;
                    }
                }
                Wake::Request(None) | Wake::Urgent(None) => {
                    self.stop_worker().await;
                    return;
                }
                Wake::Urgent(Some(reason)) => {
                    self.kill_worker(ExitCause::MemoryLimit).await;
                    self.enter_error_for_cooldown(reason);
                }
                Wake::Exited(status) => {
                    self.worker = None;
                    self.event(Event::WorkerExited {
                        cause: ExitCause::DiedIdle,
                        status: status.ok().map(exit_info),
                    });
                    self.count_crash();
                }
                Wake::CooldownOver => {
                    self.cooldown_until = None;
                    if matches!(
                        self.error,
                        Some(ErrorReason::CrashLoop | ErrorReason::MemoryLimit)
                    ) {
                        self.leave_error();
                    }
                }
            }
        }
    }

    /// Handles one request; `false` means stop.
    async fn handle(&mut self, request: Request) -> bool {
        match request {
            Request::Job { job, permit, reply } => {
                self.run_job(&job, reply).await;
                drop(permit);
            }
            Request::Warm { permit, reply } => {
                let result = self.warm().await;
                let _ = reply.send(result);
                drop(permit);
            }
            Request::Unload => self.stop_worker().await,
            Request::SetModel(model) => {
                self.stop_worker().await;
                self.model = model;
                match self.model {
                    None => self.enter_error(ErrorReason::NoModel),
                    Some(_) => {
                        if matches!(
                            self.error,
                            Some(ErrorReason::NoModel | ErrorReason::ModelLoadFailed)
                        ) {
                            self.leave_error();
                        }
                    }
                }
            }
            Request::Reset(ack) => {
                self.crashes.clear();
                self.looped_once = false;
                self.cooldown_until = None;
                if self.model.is_none() {
                    self.enter_error(ErrorReason::NoModel);
                } else {
                    self.leave_error();
                }
                let _ = ack.send(());
            }
            Request::Shutdown(ack) => {
                self.stop_worker().await;
                let _ = ack.send(());
                return false;
            }
        }
        true
    }

    async fn run_job(&mut self, job: &Job, reply: Reply<JobResult>) {
        if let Some(reason) = self.error {
            let _ = reply.send(Err(JobError::NotReady(NotReadyWhy::Error(reason))));
            return;
        }
        self.busy = true;
        self.busy_until = job.estimate.map(|e| std::time::Instant::now() + e);
        self.publish();
        self.serve(job, reply).await;
        self.busy = false;
        self.busy_until = None;
    }

    async fn serve(&mut self, job: &Job, mut reply: Reply<JobResult>) {
        let mut load_ms = None;
        if !self.is_loaded() {
            match self.start_and_load().await {
                Ok(ms) => load_ms = Some(ms),
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
            }
            if reply.is_closed() {
                // The caller gave up during the load. Keep the loaded model.
                return;
            }
        }
        let Some(model) = self.worker.as_ref().and_then(|w| w.loaded.clone()) else {
            let _ = reply.send(Err(JobError::Failed(FailCause::Crashed)));
            return;
        };
        let result = match self.exchange(job, &mut reply).await {
            Outcome::Done {
                transcript,
                compute_ms,
            } => {
                self.looped_once = false;
                self.event(Event::JobDone {
                    compute_ms,
                    audio_ms: job.pcm.len() as u64 / 32,
                });
                Ok(JobResult {
                    transcript,
                    model,
                    compute_ms,
                    load_ms,
                })
            }
            Outcome::EngineFailed(ErrorCode::BadAudio) => Err(JobError::BadAudio),
            Outcome::EngineFailed(_) => Err(JobError::Failed(FailCause::Engine)),
            Outcome::BadOptions => Err(JobError::BadOptions),
            Outcome::Timeout => {
                let _ = reply.send(Err(JobError::Timeout));
                self.kill_worker(ExitCause::Timeout).await;
                return;
            }
            Outcome::Cancelled => {
                self.kill_worker(ExitCause::Cancelled).await;
                return;
            }
            Outcome::Crashed => {
                self.reap_worker(ExitCause::Crashed).await;
                self.count_crash();
                Err(JobError::Failed(FailCause::Crashed))
            }
            Outcome::Protocol => {
                self.kill_worker(ExitCause::Protocol).await;
                self.count_crash();
                Err(JobError::Failed(FailCause::Protocol))
            }
            Outcome::Interrupted(reason) => {
                self.kill_worker(ExitCause::MemoryLimit).await;
                self.enter_error_for_cooldown(reason);
                Err(JobError::Failed(FailCause::Crashed))
            }
        };
        let _ = reply.send(result);
    }

    /// Sends the job and waits for its answer, the deadline, the caller hanging up or an
    /// urgent stop. An answer that arrives together with the deadline wins.
    async fn exchange(&mut self, job: &Job, reply: &mut Reply<JobResult>) -> Outcome {
        let Some(w) = self.worker.as_mut() else {
            return Outcome::Crashed;
        };
        let Ok(header) = encode_header(&ToWorker::Transcribe {
            job_id: job.id.clone(),
            opts: job.opts.clone(),
            payload_len: job.pcm.len() as u64,
        }) else {
            return Outcome::BadOptions;
        };
        let payload = &job.audio[job.pcm.clone()];
        let deadline = Instant::now() + job.limit;
        let stdin = &mut w.stdin;
        let write = async {
            stdin.write_all(&header).await?;
            stdin.write_all(payload).await?;
            stdin.flush().await
        };
        let wrote = tokio::select! {
            biased;
            r = write => r.is_ok(),
            () = sleep_until(deadline) => return Outcome::Timeout,
            () = reply.closed() => return Outcome::Cancelled,
            Some(reason) = self.urgent.recv() => return Outcome::Interrupted(reason),
        };
        if !wrote {
            return Outcome::Crashed;
        }
        let frame = tokio::select! {
            biased;
            f = w.frames.recv() => f,
            () = sleep_until(deadline) => return Outcome::Timeout,
            () = reply.closed() => return Outcome::Cancelled,
            Some(reason) = self.urgent.recv() => return Outcome::Interrupted(reason),
        };
        match frame {
            None => Outcome::Crashed,
            Some(Ok(FromWorker::Done {
                job_id,
                transcript,
                compute_ms,
            })) if job_id == job.id => Outcome::Done {
                transcript,
                compute_ms,
            },
            Some(Ok(FromWorker::Failed {
                job_id: Some(id),
                code,
                ..
            })) if id == job.id => Outcome::EngineFailed(code),
            Some(_) => Outcome::Protocol,
        }
    }

    async fn warm(&mut self) -> Result<(), JobError> {
        if let Some(reason) = self.error {
            return Err(JobError::NotReady(NotReadyWhy::Error(reason)));
        }
        if self.is_loaded() {
            return Ok(());
        }
        self.loading = true;
        self.publish();
        let result = self.start_and_load().await.map(|_| ());
        self.loading = false;
        self.publish();
        result
    }

    /// Starts a worker if none runs, then loads the model. Returns the load time.
    async fn start_and_load(&mut self) -> Result<u64, JobError> {
        let Some(spec) = self.model.clone() else {
            self.enter_error(ErrorReason::NoModel);
            return Err(JobError::NotReady(NotReadyWhy::Error(ErrorReason::NoModel)));
        };
        if self.worker.is_none() {
            self.start_worker()?;
        }
        match self.load_step(&spec).await {
            LoadStep::Loaded(load_ms) => {
                if let Some(w) = self.worker.as_mut() {
                    w.loaded = Some(spec.model_id.clone());
                }
                self.event(Event::Loaded { load_ms });
                self.publish();
                Ok(load_ms)
            }
            LoadStep::TimedOut => {
                self.kill_worker(ExitCause::LoadTimeout).await;
                self.count_crash();
                Err(JobError::Failed(FailCause::LoadTimeout))
            }
            LoadStep::Died => {
                self.reap_worker(ExitCause::Crashed).await;
                self.count_crash();
                Err(JobError::Failed(FailCause::Crashed))
            }
            LoadStep::WrongVersion => {
                self.kill_worker(ExitCause::Protocol).await;
                self.enter_error(ErrorReason::Updated);
                Err(JobError::NotReady(NotReadyWhy::Error(ErrorReason::Updated)))
            }
            LoadStep::Refused => {
                self.kill_worker(ExitCause::LoadFailed).await;
                self.enter_error(ErrorReason::ModelLoadFailed);
                Err(JobError::NotReady(NotReadyWhy::Error(
                    ErrorReason::ModelLoadFailed,
                )))
            }
            LoadStep::Unexpected => {
                self.kill_worker(ExitCause::Protocol).await;
                self.count_crash();
                Err(JobError::Failed(FailCause::Protocol))
            }
        }
    }

    fn start_worker(&mut self) -> Result<(), JobError> {
        let mut command = Command::new(&self.spawn.program);
        command
            .args(&self.spawn.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let spawned = command.spawn().ok().and_then(|mut child| {
            let stdin = child.stdin.take()?;
            let stdout = child.stdout.take()?;
            Some((child, stdin, stdout))
        });
        let Some((child, stdin, stdout)) = spawned else {
            self.count_crash();
            return Err(JobError::Failed(FailCause::Crashed));
        };
        let (frames_tx, frames) = mpsc::channel(4);
        tokio::spawn(read_frames(stdout, frames_tx));
        let pid = child.id();
        self.worker = Some(Worker {
            child,
            stdin,
            frames,
            pid,
            greeted: false,
            loaded: None,
        });
        self.event(Event::WorkerStarted { pid });
        self.publish();
        Ok(())
    }

    /// The worker's side of starting: its hello, then the load, all within the load limit.
    async fn load_step(&mut self, spec: &LoadSpec) -> LoadStep {
        let Some(w) = self.worker.as_mut() else {
            return LoadStep::Died;
        };
        let deadline = Instant::now() + self.load_limit;
        if !w.greeted {
            match timeout_at(deadline, w.frames.recv()).await {
                Err(_) => return LoadStep::TimedOut,
                Ok(None) => return LoadStep::Died,
                Ok(Some(Ok(FromWorker::Hello { proto }))) if proto == PROTO_VERSION => {
                    w.greeted = true;
                }
                Ok(Some(_)) => return LoadStep::WrongVersion,
            }
        }
        let Ok(header) = encode_header(&ToWorker::Load(spec.clone())) else {
            return LoadStep::Unexpected;
        };
        let write = async {
            w.stdin.write_all(&header).await?;
            w.stdin.flush().await
        };
        match timeout_at(deadline, write).await {
            Err(_) => return LoadStep::TimedOut,
            Ok(Err(_)) => return LoadStep::Died,
            Ok(Ok(())) => {}
        }
        match timeout_at(deadline, w.frames.recv()).await {
            Err(_) => LoadStep::TimedOut,
            Ok(None) => LoadStep::Died,
            Ok(Some(Ok(FromWorker::Loaded { load_ms, .. }))) => LoadStep::Loaded(load_ms),
            Ok(Some(Ok(FromWorker::Failed { job_id: None, .. }))) => LoadStep::Refused,
            Ok(Some(_)) => LoadStep::Unexpected,
        }
    }

    fn is_loaded(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.loaded.is_some())
    }

    /// Ends the worker at once and reaps it.
    async fn kill_worker(&mut self, cause: ExitCause) {
        if let Some(mut w) = self.worker.take() {
            let _ = w.child.start_kill();
            let status = w.child.wait().await.ok().map(exit_info);
            self.event(Event::WorkerExited { cause, status });
            self.publish();
        }
    }

    /// Reaps a worker that is exiting by itself, ending it if it does not within 500 ms.
    async fn reap_worker(&mut self, cause: ExitCause) {
        if let Some(mut w) = self.worker.take() {
            let status = match timeout(Duration::from_millis(500), w.child.wait()).await {
                Ok(Ok(status)) => Some(status),
                _ => {
                    let _ = w.child.start_kill();
                    w.child.wait().await.ok()
                }
            };
            self.event(Event::WorkerExited {
                cause,
                status: status.map(exit_info),
            });
            self.publish();
        }
    }

    /// Asks the worker to exit (closes its input), ending it after 250 ms.
    async fn stop_worker(&mut self) {
        if let Some(w) = self.worker.take() {
            let Worker {
                mut child, stdin, ..
            } = w;
            drop(stdin);
            let status = match timeout(Duration::from_millis(250), child.wait()).await {
                Ok(Ok(status)) => Some(status),
                _ => {
                    let _ = child.start_kill();
                    child.wait().await.ok()
                }
            };
            self.event(Event::WorkerExited {
                cause: ExitCause::Unloaded,
                status: status.map(exit_info),
            });
            self.publish();
        }
    }

    fn count_crash(&mut self) {
        let now = Instant::now();
        self.crashes.push_back(now);
        while self
            .crashes
            .front()
            .is_some_and(|t| now.duration_since(*t) > self.crash_window)
        {
            self.crashes.pop_front();
        }
        if self.crashes.len() >= self.crash_limit as usize {
            self.crashes.clear();
            if self.looped_once {
                self.enter_error(ErrorReason::CrashLoopStuck);
            } else {
                self.looped_once = true;
                self.enter_error_for_cooldown(ErrorReason::CrashLoop);
            }
        }
    }

    fn enter_error_for_cooldown(&mut self, reason: ErrorReason) {
        self.cooldown_until = Some(Instant::now() + self.crash_cooldown);
        self.enter_error(reason);
    }

    fn enter_error(&mut self, reason: ErrorReason) {
        if self.error != Some(reason) {
            self.error = Some(reason);
            self.event(Event::EnteredError(reason));
        }
        self.publish();
    }

    fn leave_error(&mut self) {
        if self.error.take().is_some() {
            self.event(Event::LeftError);
        }
        self.cooldown_until = None;
        self.publish();
    }

    fn event(&self, event: Event) {
        if let Some(events) = &self.events {
            let _ = events.send(event);
        }
    }

    fn publish(&self) {
        let state = match self.error {
            Some(reason) => State::Error(reason),
            None if self.loading => State::Loading,
            None => State::Ready,
        };
        self.snapshot.store(Arc::new(HealthSnapshot {
            state,
            loaded: self.is_loaded(),
            busy: self.busy,
            model: self.model.as_ref().map(|m| m.model_id.clone()),
            worker_pid: self.worker.as_ref().and_then(|w| w.pid),
            busy_until: self.busy_until,
        }));
    }
}

/// Reads frames from the worker's stdout into a channel, so the owner can wait on them
/// in `select!` safely. Ends at the end of the stream; a bad frame is passed on as
/// `Err` and ends it too.
async fn read_frames(mut out: ChildStdout, frames: mpsc::Sender<Result<FromWorker, ()>>) {
    loop {
        let mut len = [0u8; 4];
        if out.read_exact(&mut len).await.is_err() {
            return;
        }
        let frame = match check_header_len(u32::from_le_bytes(len)) {
            Ok(n) => {
                let mut json = vec![0u8; n];
                if out.read_exact(&mut json).await.is_err() {
                    return;
                }
                parse_header::<FromWorker>(&json).map_err(|_| ())
            }
            Err(_) => Err(()),
        };
        let bad = frame.is_err();
        if frames.send(frame).await.is_err() || bad {
            return;
        }
    }
}

async fn wait_exit(worker: &mut Option<Worker>) -> io::Result<ExitStatus> {
    match worker {
        Some(w) => w.child.wait().await,
        None => std::future::pending().await,
    }
}

async fn sleep_until_opt(until: Option<Instant>) {
    match until {
        Some(t) => sleep_until(t).await,
        None => std::future::pending().await,
    }
}

fn exit_info(status: ExitStatus) -> ExitInfo {
    ExitInfo {
        code: status.code(),
        signal: status.signal(),
    }
}
