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
use std::fmt;
use std::future::Future;
use std::io;
use std::ops::Range;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch};

use crate::queue::{Missed, Permit, Queue, Who};
use tokio::time::{Instant, sleep_until, timeout};
use utter_core::ids::TranscriptionId;
use utter_core::proto::{
    FromWorker, LoadSpec, MAX_PAYLOAD_BYTES, PROTO_VERSION, ToWorker, check_header_len,
    encode_header, parse_header, samples_to_bytes,
};
use utter_core::types::{EngineInfo, ErrorCode, JobOptions, ModelId, Transcript};

use crate::health::{ErrorReason, HealthSnapshot, SandboxCheck, State};
use crate::sandbox::CheckError;

/// How to start a worker process.
#[derive(Debug, Clone)]
pub struct WorkerSpawn {
    /// The program (the `utter` binary, or the fake worker in tests).
    pub program: PathBuf,
    /// Its arguments (for `utter`: the hidden `worker` subcommand).
    pub args: Vec<OsString>,
}

/// Environment variables passed on to the worker, when the daemon has them. Everything
/// else is cleared.
const WORKER_ENV: [&str; 3] = ["HOME", "TMPDIR", "LANG"];

/// Ends every process in the worker's process group (the worker and anything it
/// started). The group's ID is the worker's pid. A group that is already gone is fine.
fn kill_group(pid: Option<u32>) {
    let Some(pid) = pid
        .and_then(|p| i32::try_from(p).ok())
        .and_then(rustix::process::Pid::from_raw)
    else {
        return;
    };
    let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
}

/// Answers "is the person at the Mac right now?" (screen unlocked, input in the last
/// two minutes). Must be quick: it is called on the supervisor's task.
#[derive(Clone)]
pub struct PresenceProbe(pub Arc<dyn Fn() -> bool + Send + Sync>);

impl fmt::Debug for PresenceProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PresenceProbe")
    }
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
    /// Held while a worker is started. The server holds it during each accept, so a
    /// worker never inherits a client connection whose close-on-exec flag is not yet set.
    pub spawn_lock: Option<Arc<std::sync::Mutex<()>>>,
    /// Woken whenever the health snapshot changes (the menu bar's status feed).
    pub changed: Option<Arc<tokio::sync::Notify>>,
    /// How to start the worker inside its sandbox; `None` never sandboxes it (tests with
    /// the fake worker). With a setup, the sandbox is on until [`Supervisor::set_sandbox`].
    pub sandbox: Option<crate::sandbox::Setup>,
    /// Whether the person is at the Mac, for the longer idle unload; `None`: never
    /// extended.
    pub presence: Option<PresenceProbe>,
    /// Longest a live job may take to accept one piece of audio, to finish, or to stop;
    /// then its worker is ended.
    pub live_step_limit: Duration,
}

/// The usual [`SupervisorConfig::live_step_limit`].
pub const LIVE_STEP_LIMIT: Duration = Duration::from_secs(10);
/// After this many live jobs in a row that ended the worker, live jobs rest for
/// [`LIVE_REST`].
const LIVE_STRIKES: u32 = 2;
const LIVE_REST: Duration = Duration::from_secs(600);
/// How long one piece of live audio lasts: at the end of a recording the worker must get
/// through what is still queued at least this fast.
const LIVE_PIECE: Duration = Duration::from_millis(100);

/// One live (streaming) transcription, fed while the person speaks.
#[derive(Debug)]
pub struct LiveJob {
    /// The transcription's ID.
    pub id: TranscriptionId,
    /// Options for the engine (the language only).
    pub opts: JobOptions,
    /// 16 kHz mono samples, as they are recorded.
    pub pieces: mpsc::Receiver<Vec<i16>>,
    /// Sent when the recording is complete: the pieces sent before it are still used.
    /// Dropped: the job is cancelled.
    pub finish: oneshot::Receiver<()>,
    /// Where the text so far goes.
    pub texts: watch::Sender<LiveText>,
}

/// A live job's text so far, for display only. Its `Debug` shows only its length.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LiveText(pub String);

impl fmt::Debug for LiveText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LiveText([{} chars])", self.0.chars().count())
    }
}

/// Why a live job gave no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LiveError {
    /// The model cannot transcribe live.
    #[error("the model cannot transcribe live")]
    NoStreaming,
    /// Live jobs crashed the worker lately, so none runs for a while.
    #[error("live words are paused after crashes")]
    Resting,
    /// As for any job.
    #[error(transparent)]
    Job(#[from] JobError),
}

/// How a live job ended.
#[derive(Debug)]
pub struct LiveEnded {
    /// The job slot, for the full pass that follows, so no other job gets in between.
    /// `None` only when utter is stopping.
    pub permit: Option<Permit>,
    /// The text; `None` when it was cancelled.
    pub result: Result<Option<JobResult>, LiveError>,
}

/// One transcription. Its `Debug` shows the audio's size, never the audio.
#[derive(Clone)]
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

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("audio", &format_args!("[{} bytes]", self.audio.len()))
            .field("pcm", &self.pcm)
            .field("opts", &self.opts)
            .field("limit", &self.limit)
            .field("estimate", &self.estimate)
            .finish()
    }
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
    /// The worker died while working on the job.
    Crashed,
    /// The worker died, or could not be started, before the job began (while loading).
    LoadCrashed,
    /// The worker went over the memory limit while working on the job and was ended.
    MemoryLimit,
    /// The worker was killed during the job by something other than utter (usually
    /// macOS freeing memory). Not the recording's fault and not a crash.
    Killed,
    /// The job was ended from outside: shutdown, a memory kill during the load, or the
    /// supervisor stopping.
    Aborted,
    /// The worker did not finish loading within the load limit.
    LoadTimeout,
    /// The worker sent something unexpected.
    Protocol,
    /// The engine reported a failure.
    Engine,
    /// The job was stopped from the command line (`utter cancel`). Not the recording's
    /// fault and not a crash.
    Stopped,
}

/// Why a job was not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotReadyWhy {
    /// The model is being loaded ahead of requests.
    Loading,
    /// The supervisor is in `error`.
    Error(ErrorReason),
    /// The request was waiting and was turned away: `utter cancel`, or utter is stopping.
    TurnedAway,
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
    /// Ended from the command line (`utter cancel`), with any job it was doing.
    Stopped,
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
        /// Whether the worker ran in its sandbox.
        sandboxed: bool,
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
    /// The idle unload was put off once because the person is at the Mac.
    UnloadExtended {
        /// Time from now until the new unload deadline.
        after_ms: u64,
    },
    /// The supervisor entered `error`.
    EnteredError(ErrorReason),
    /// The supervisor left `error`.
    LeftError,
    /// The worker program could not be started.
    SpawnFailed {
        /// What the system said, as a kind.
        kind: io::ErrorKind,
    },
    /// The sandbox self-check ran: `passed`, `leaked` or `could_not_run`.
    SandboxChecked {
        /// The result.
        result: &'static str,
        /// The first try that leaked, if any.
        first: Option<&'static str>,
    },
}

/// Runs jobs in a worker process. Create it inside a tokio runtime.
#[derive(Debug)]
pub struct Supervisor {
    requests: mpsc::UnboundedSender<Request>,
    urgent: mpsc::UnboundedSender<Urgent>,
    /// The single job slot and the requests waiting for it.
    queue: Queue,
    snapshot: Arc<ArcSwap<HealthSnapshot>>,
    memory: Arc<WorkerMemory>,
}

/// What the memory guard needs to know about the worker beyond its footprint.
#[derive(Debug, Default)]
pub struct WorkerMemory {
    /// The current worker's own slot for the graphics memory it last reported, in
    /// bytes (0 before a report or after it ended). Each worker's frame reader writes
    /// only its own slot, so an old worker's late frame never counts for a new one.
    graphics: std::sync::Mutex<Arc<AtomicU64>>,
    /// The size of the model file in force, in bytes.
    model: AtomicU64,
}

impl WorkerMemory {
    /// The graphics memory the current worker last reported, in bytes.
    pub fn graphics(&self) -> u64 {
        self.current().load(Ordering::SeqCst)
    }

    /// A fresh slot for a new worker, which becomes the current one.
    fn new_worker(&self) -> Arc<AtomicU64> {
        let slot = Arc::new(AtomicU64::new(0));
        *self
            .graphics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = slot.clone();
        slot
    }

    fn current(&self) -> Arc<AtomicU64> {
        self.graphics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The size of the model it loads or has loaded, in bytes (0 if none or unknown).
    pub fn model(&self) -> u64 {
        self.model.load(Ordering::SeqCst)
    }
}

type Reply<T> = oneshot::Sender<Result<T, JobError>>;

/// Messages acted on at once, even during a job or a load.
enum Urgent {
    /// End this worker (the hard memory limit), if it is still the running one.
    EndWorker(u32),
    /// End the worker and stop the supervisor now.
    Abort(oneshot::Sender<()>),
    /// End the running job, load or self-test and the worker (`utter cancel`).
    Stop,
}

enum Request {
    Job {
        job: Job,
        permit: Permit,
        reply: Reply<JobResult>,
    },
    Warm {
        permit: Permit,
        reply: Reply<()>,
    },
    Live {
        job: LiveJob,
        permit: Permit,
        reply: oneshot::Sender<LiveEnded>,
    },
    Unload,
    SetIdle(Option<Duration>, u32),
    SetModel(Option<LoadSpec>, Option<oneshot::Sender<()>>),
    SetSandbox(bool, oneshot::Sender<()>),
    Reset(oneshot::Sender<()>),
    RetryLoad(oneshot::Sender<()>),
    SelfTest {
        jobs: Vec<Job>,
        permit: Permit,
        reply: Reply<Option<Vec<JobResult>>>,
    },
    FailSelfTest(oneshot::Sender<()>),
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
            info: None,
            unload_at: None,
            warming: false,
            sandbox_on: cfg.sandbox.is_some(),
            sandbox_check: SandboxCheck::NotRun,
        }));
        let sandbox_on = cfg.sandbox.is_some();
        let memory = Arc::new(WorkerMemory::default());
        if let Some(m) = &cfg.model {
            memory
                .model
                .store(file_size(&m.model_path), Ordering::SeqCst);
        }
        let owner = Owner {
            memory: memory.clone(),
            sandbox: cfg.sandbox,
            sandbox_on,
            loaded_in_sandbox: false,
            sandbox_check: SandboxCheck::NotRun,
            spawn: cfg.spawn,
            model: cfg.model,
            load_limit: cfg.load_limit,
            live_step_limit: cfg.live_step_limit,
            crash_window: cfg.crash_window,
            crash_limit: cfg.crash_limit,
            crash_cooldown: cfg.crash_cooldown,
            events: cfg.events,
            changed: cfg.changed,
            spawn_lock: cfg.spawn_lock,
            requests: requests_rx,
            urgent: urgent_rx,
            snapshot: snapshot.clone(),
            worker: None,
            abort_ack: None,
            error,
            crashes: VecDeque::new(),
            looped_once: false,
            live_strikes: 0,
            live_rest_until: None,
            cooldown_until: None,
            busy: false,
            busy_until: None,
            loading: false,
            warming: false,
            info: None,
            idle_after: None,
            idle_active_percent: 100,
            idle_extended: false,
            presence: cfg.presence,
            idle_since: None,
        };
        tokio::spawn(owner.run());
        Supervisor {
            requests,
            urgent,
            queue: Queue::new(10),
            snapshot,
            memory,
        }
    }

    /// The worker's graphics memory and its model's size, for the memory guard.
    pub fn memory(&self) -> &WorkerMemory {
        &self.memory
    }

    /// The job slot and the line of requests waiting for it.
    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// Transcribes one job if the slot is free and nobody waits; otherwise `Busy` at once.
    /// Dropping the returned future (a client hanging up) stops the job; the worker and its
    /// model are kept, unless the worker does not stop in time.
    pub async fn transcribe(&self, job: Job) -> Result<JobResult, JobError> {
        check_job(&job)?;
        let permit = self.admit()?;
        self.run_job(job, permit).await
    }

    /// Runs `job` in the slot its request waited for. The state is checked again first:
    /// it may have changed while the request waited.
    pub async fn run_with(&self, job: Job, permit: Permit) -> Result<JobResult, JobError> {
        check_job(&job)?;
        if let Some(e) = refuse(&self.snapshot.load()) {
            return Err(e);
        }
        self.run_job(job, permit).await
    }

    /// utter's own dictation: goes ahead of waiting apps and waits for its turn for up to
    /// `wait`; then `Busy`.
    pub async fn transcribe_waiting(
        &self,
        job: Job,
        wait: Duration,
    ) -> Result<JobResult, JobError> {
        check_job(&job)?;
        let permit = self
            .dictation_turn(job.estimate.unwrap_or_default(), wait)
            .await?;
        self.run_with(job, permit).await
    }

    /// The slot for utter's own dictation: ahead of waiting apps, for up to `wait`.
    pub async fn dictation_turn(
        &self,
        estimate: Duration,
        wait: Duration,
    ) -> Result<Permit, JobError> {
        let ticket = self
            .queue
            .reserve(Who::Dictation)
            .map_err(|_| JobError::NotReady(NotReadyWhy::TurnedAway))?;
        ticket
            .turn(estimate, tokio::time::Instant::now() + wait)
            .await
            .map_err(|missed| self.missed(missed))
    }

    /// The error for a request that did not get its turn.
    pub fn missed(&self, missed: Missed) -> JobError {
        match missed {
            Missed::Closed => JobError::NotReady(NotReadyWhy::TurnedAway),
            Missed::TimedOut { ahead } => {
                let ahead = ahead.as_secs() + u64::from(ahead.subsec_nanos() > 0);
                JobError::Busy {
                    retry_after_s: retry_after(&self.snapshot.load())
                        .saturating_add(u32::try_from(ahead).unwrap_or(u32::MAX)),
                }
            }
        }
    }

    async fn run_job(&self, job: Job, permit: Permit) -> Result<JobResult, JobError> {
        let (reply, answer) = oneshot::channel();
        self.send(Request::Job { job, permit, reply })?;
        answer
            .await
            .unwrap_or(Err(JobError::Failed(FailCause::Aborted)))
    }

    /// Runs a live job in `permit`'s slot, which comes back with the answer. Dropping the
    /// returned future cancels it; the worker and its model are kept.
    pub async fn live(&self, job: LiveJob, permit: Permit) -> LiveEnded {
        let aborted = || LiveEnded {
            permit: None,
            result: Err(JobError::Failed(FailCause::Aborted).into()),
        };
        let (reply, answer) = oneshot::channel();
        if self.send(Request::Live { job, permit, reply }).is_err() {
            return aborted();
        }
        answer.await.unwrap_or_else(|_| aborted())
    }

    /// Loads the model with no job (unload off, the self-test). State `loading` meanwhile,
    /// and jobs get `NotReady`.
    pub async fn warm(&self) -> Result<(), JobError> {
        let permit = self.admit()?;
        let (reply, answer) = oneshot::channel();
        self.send(Request::Warm { permit, reply })?;
        answer
            .await
            .unwrap_or(Err(JobError::Failed(FailCause::Aborted)))
    }

    /// Ends the worker to free its memory: now if idle, or right after the current job.
    pub fn request_unload(&self) {
        let _ = self.requests.send(Request::Unload);
    }

    /// Unloads the model once it has been idle (no job, load or warm-up) this long;
    /// `None` keeps it loaded. Takes effect from the next idle moment.
    /// While the person is at the Mac (the presence probe), the first deadline is put off
    /// once, to `active_percent` % of `after` (100: never).
    pub fn set_idle_unload(&self, after: Option<Duration>, active_percent: u32) {
        let _ = self.requests.send(Request::SetIdle(after, active_percent));
    }

    /// Ends the worker with process ID `pid` at once, even mid-job or mid-load (the hard
    /// memory limit). Ignored if that worker is no longer the running one. The job fails
    /// and the supervisor stays in `error` (`MemoryLimit`) for the cool-down.
    pub fn end_worker(&self, pid: u32) {
        let _ = self.urgent.send(Urgent::EndWorker(pid));
    }

    /// Ends the running job (or load, or self-test) and the worker at once, freeing the
    /// model's memory; the job fails with [`FailCause::Stopped`]. Idle, it unloads the
    /// model. Not a crash, and the supervisor carries on (`utter cancel`).
    pub fn stop_job(&self) {
        // Cancel stops everything: the requests waiting are turned away too (user).
        self.queue.turn_away_all();
        let _ = self.urgent.send(Urgent::Stop);
    }

    /// Ends the worker and stops the supervisor at once, even mid-job or mid-load. A job
    /// in progress fails.
    pub async fn abort(&self) {
        let (ack, done) = oneshot::channel();
        if self.urgent.send(Urgent::Abort(ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// Turns the worker sandbox on or off (the `worker_sandbox` setting). A change ends
    /// the running worker, after the current job, so the next one starts the new way, and
    /// clears a sandbox error. Without a sandbox setup it does nothing.
    pub fn set_sandbox(&self, on: bool) {
        let (ack, _) = oneshot::channel();
        let _ = self.requests.send(Request::SetSandbox(on, ack));
    }

    /// Like [`Supervisor::set_sandbox`], returning once the change has taken effect.
    pub async fn change_sandbox(&self, on: bool) {
        let (ack, done) = oneshot::channel();
        if self.requests.send(Request::SetSandbox(on, ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// Switches model, after the current job if one is running.
    pub fn set_model(&self, model: Option<LoadSpec>) {
        let _ = self.requests.send(Request::SetModel(model, None));
    }

    /// Like [`Supervisor::set_model`], returning once the change has taken effect (so a
    /// following [`Supervisor::warm`] sees the new model).
    pub async fn change_model(&self, model: Option<LoadSpec>) {
        let (ack, done) = oneshot::channel();
        if self
            .requests
            .send(Request::SetModel(model, Some(ack)))
            .is_ok()
        {
            let _ = done.await;
        }
    }

    /// Runs the self-test's jobs one after another with the model loaded first, while
    /// health says `loading` and other jobs are refused with `NotReady(Loading)`. `None`:
    /// stopped because a dictation wants the model. That stays loaded, except on a Mac so busy
    /// that the worker does not stop in time ([`HANG_UP_WAIT`]).
    pub async fn self_test(&self, jobs: Vec<Job>) -> Result<Option<Vec<JobResult>>, JobError> {
        let permit = self.admit()?;
        let (reply, answer) = oneshot::channel();
        self.send(Request::SelfTest {
            jobs,
            permit,
            reply,
        })?;
        answer
            .await
            .unwrap_or(Err(JobError::Failed(FailCause::Aborted)))
    }

    /// Enters `error` because the model gave wrong text in the self-test. Left by a model
    /// change or [`Supervisor::retry_load`].
    pub async fn fail_self_test(&self) {
        let (ack, done) = oneshot::channel();
        if self.requests.send(Request::FailSelfTest(ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// Leaves a model-load failure, so the next job or warm-up tries the load again
    /// (`utter reload`). Other errors, and a loaded model, are left as they are.
    pub async fn retry_load(&self) {
        let (ack, done) = oneshot::channel();
        if self.requests.send(Request::RetryLoad(ack)).is_ok() {
            let _ = done.await;
        }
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

    /// The slot now (free, nobody waiting), or why not.
    fn admit(&self) -> Result<Permit, JobError> {
        if let Some(e) = refuse(&self.snapshot.load()) {
            return Err(e);
        }
        self.queue.try_take().ok_or_else(|| {
            let snap = self.snapshot.load();
            refuse(&snap).unwrap_or(JobError::Busy {
                retry_after_s: retry_after(&snap),
            })
        })
    }

    fn send(&self, request: Request) -> Result<(), JobError> {
        self.requests
            .send(request)
            .map_err(|_| JobError::Failed(FailCause::Aborted))
    }
}

/// Why a job cannot start in this state, if it cannot.
/// A job the worker can take: its audio range and options fit the protocol.
fn check_job(job: &Job) -> Result<(), JobError> {
    let pcm = &job.pcm;
    if pcm.start > pcm.end
        || pcm.end > job.audio.len()
        || !pcm.len().is_multiple_of(2)
        || pcm.len() as u64 > MAX_PAYLOAD_BYTES
    {
        return Err(JobError::BadAudio);
    }
    let fits = encode_header(&ToWorker::Transcribe {
        job_id: job.id.clone(),
        opts: job.opts.clone(),
        payload_len: pcm.len() as u64,
    })
    .is_ok();
    if fits {
        Ok(())
    } else {
        Err(JobError::BadOptions)
    }
}

fn refuse(snap: &HealthSnapshot) -> Option<JobError> {
    match snap.state {
        State::Error(reason) => Some(JobError::NotReady(NotReadyWhy::Error(reason))),
        State::Loading => Some(JobError::NotReady(NotReadyWhy::Loading)),
        State::Ready => None,
    }
}

/// Seconds until the running job is expected to end, rounded up, at least 1.
pub fn retry_after(snap: &HealthSnapshot) -> u32 {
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
    memory: Arc<WorkerMemory>,
    sandbox: Option<crate::sandbox::Setup>,
    /// The `worker_sandbox` setting (only with a setup).
    sandbox_on: bool,
    /// A model has loaded inside the sandbox since it was turned on: later crashes are
    /// the worker's, not the sandbox's.
    loaded_in_sandbox: bool,
    /// The self-check's result; a leak stays until the setting changes.
    sandbox_check: SandboxCheck,
    spawn: WorkerSpawn,
    model: Option<LoadSpec>,
    load_limit: Duration,
    live_step_limit: Duration,
    crash_window: Duration,
    crash_limit: u32,
    crash_cooldown: Duration,
    events: Option<mpsc::UnboundedSender<Event>>,
    changed: Option<Arc<tokio::sync::Notify>>,
    spawn_lock: Option<Arc<std::sync::Mutex<()>>>,
    info: Option<EngineInfo>,
    /// Unload after this much idle time; `None` = never.
    idle_after: Option<Duration>,
    /// While at the Mac, the idle time as a percent of `idle_after` (100: no extension).
    idle_active_percent: u32,
    /// Whether this idle period's deadline was already put off.
    idle_extended: bool,
    presence: Option<PresenceProbe>,
    /// When the worker last finished something.
    idle_since: Option<Instant>,
    requests: mpsc::UnboundedReceiver<Request>,
    urgent: mpsc::UnboundedReceiver<Urgent>,
    snapshot: Arc<ArcSwap<HealthSnapshot>>,
    worker: Option<Worker>,
    abort_ack: Option<oneshot::Sender<()>>,
    error: Option<ErrorReason>,
    crashes: VecDeque<Instant>,
    looped_once: bool,
    /// Live jobs in a row that ended the worker. They never count as crashes: live words
    /// must not be able to stop dictation itself.
    live_strikes: u32,
    live_rest_until: Option<Instant>,
    cooldown_until: Option<Instant>,
    busy: bool,
    busy_until: Option<std::time::Instant>,
    loading: bool,
    warming: bool,
}

enum Wake {
    Request(Option<Request>),
    Urgent(Option<Urgent>),
    Exited(io::Result<ExitStatus>),
    CooldownOver,
    IdleOver,
}

enum Outcome {
    Done {
        transcript: Transcript,
        compute_ms: u64,
    },
    /// The caller hung up and the worker is still at the job.
    Cancelled,
    /// The caller hung up and the worker is done with the job.
    Dropped,
    Failed(Failed),
}

/// Why the worker gave no answer to use.
enum Failed {
    Engine(ErrorCode),
    BadOptions,
    Timeout,
    Crashed,
    Protocol,
    Urgent(Urgent),
}

/// The answer a live job waits for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LiveAnswer {
    /// Still being fed.
    None,
    /// `LiveFinish` was sent.
    Done,
    /// `LiveCancel` was sent.
    Cancelled,
}

/// The worker's pipes during one live job. A frame is always written whole (or the
/// worker is ended), and its replies are read while writing, so neither side can block
/// the other.
struct LivePipe<'a> {
    pid: Option<u32>,
    stdin: &'a mut ChildStdin,
    frames: &'a mut mpsc::Receiver<Result<FromWorker, ()>>,
    urgent: &'a mut mpsc::UnboundedReceiver<Urgent>,
    step: Duration,
    /// Set once the recording is over: the worker's last word must come by then.
    limit: Option<Instant>,
    id: &'a TranscriptionId,
    texts: &'a watch::Sender<LiveText>,
    answer: LiveAnswer,
    /// The worker's last word, when it came while a frame was being written.
    ended: Option<Outcome>,
}

impl LivePipe<'_> {
    async fn feed_all(
        &mut self,
        opts: &JobOptions,
        pieces: &mut mpsc::Receiver<Vec<i16>>,
        finish: &mut oneshot::Receiver<()>,
        reply: &mut oneshot::Sender<LiveEnded>,
    ) -> Result<Outcome, Failed> {
        let begin = ToWorker::LiveBegin {
            job_id: self.id.clone(),
            opts: opts.clone(),
        };
        self.write(&begin, &[]).await?;
        let mut more = true;
        let finished = loop {
            if let Some(ended) = self.ended.take() {
                return Ok(ended);
            }
            tokio::select! {
                biased;
                ended = self.reply() => return ended,
                () = reply.closed() => break false,
                f = &mut *finish => break f.is_ok(),
                piece = pieces.recv(), if more => match piece {
                    Some(samples) => self.write_audio(&samples).await?,
                    None => more = false,
                },
            }
        };
        let queued = u32::try_from(pieces.len()).unwrap_or(u32::MAX);
        let to_feed = if finished {
            LIVE_PIECE.saturating_mul(queued)
        } else {
            Duration::ZERO
        };
        let limit = deadline_after(self.step.saturating_add(to_feed));
        self.limit = Some(limit);
        let last = if finished {
            while let Ok(samples) = pieces.try_recv() {
                self.write_audio(&samples).await?;
                if let Some(ended) = self.ended.take() {
                    return Ok(ended);
                }
            }
            self.answer = LiveAnswer::Done;
            ToWorker::LiveFinish {
                job_id: self.id.clone(),
            }
        } else {
            self.answer = LiveAnswer::Cancelled;
            ToWorker::LiveCancel {
                job_id: self.id.clone(),
            }
        };
        let asked = Instant::now();
        self.write(&last, &[]).await?;
        let ended = match self.ended.take() {
            Some(ended) => ended,
            None => tokio::select! {
                biased;
                ended = self.reply() => ended?,
                () = sleep_until(limit) => return Err(Failed::Timeout),
            },
        };
        Ok(match ended {
            // utter's own measure, never the worker's claim.
            Outcome::Done { transcript, .. } => Outcome::Done {
                transcript,
                compute_ms: u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX),
            },
            other => other,
        })
    }

    async fn write_audio(&mut self, samples: &[i16]) -> Result<(), Failed> {
        let payload = samples_to_bytes(samples);
        let feed = ToWorker::LiveFeed {
            job_id: self.id.clone(),
            payload_len: payload.len() as u64,
        };
        self.write(&feed, &payload).await
    }

    /// Writes one frame, reading replies meanwhile. An error means the worker must end.
    async fn write(&mut self, frame: &ToWorker, payload: &[u8]) -> Result<(), Failed> {
        let header = encode_header(frame).map_err(|_| Failed::BadOptions)?;
        let deadline = deadline_after(self.step);
        let deadline = self.limit.map_or(deadline, |limit| limit.min(deadline));
        let LivePipe {
            pid,
            stdin,
            frames,
            urgent,
            id,
            texts,
            answer,
            ended,
            ..
        } = self;
        let write = async {
            stdin.write_all(&header).await?;
            stdin.write_all(payload).await?;
            stdin.flush().await
        };
        tokio::pin!(write);
        loop {
            let over = ended.is_some();
            let reply = async {
                if over {
                    Err(Failed::Urgent(urgent_stop(urgent, *pid).await))
                } else {
                    live_reply(frames, urgent, *pid, id, texts, *answer).await
                }
            };
            tokio::select! {
                biased;
                r = &mut write => return r.map_err(|_| Failed::Crashed),
                r = reply => {
                    *ended = Some(r?);
                }
                () = sleep_until(deadline) => return Err(Failed::Timeout),
            }
        }
    }

    /// The worker's last word on this job; its text so far is passed on meanwhile.
    async fn reply(&mut self) -> Result<Outcome, Failed> {
        live_reply(
            self.frames,
            self.urgent,
            self.pid,
            self.id,
            self.texts,
            self.answer,
        )
        .await
    }
}

/// The next urgent message meant for worker `pid`.
async fn urgent_stop(urgent: &mut mpsc::UnboundedReceiver<Urgent>, pid: Option<u32>) -> Urgent {
    loop {
        match urgent.recv().await {
            Some(Urgent::EndWorker(p)) if Some(p) != pid => {}
            Some(u) => return u,
            None => std::future::pending().await,
        }
    }
}

/// Reads frames until one ends live job `id`. Safe to drop and call again: each wait
/// is for one whole message.
async fn live_reply(
    frames: &mut mpsc::Receiver<Result<FromWorker, ()>>,
    urgent: &mut mpsc::UnboundedReceiver<Urgent>,
    pid: Option<u32>,
    id: &TranscriptionId,
    texts: &watch::Sender<LiveText>,
    answer: LiveAnswer,
) -> Result<Outcome, Failed> {
    loop {
        let frame = tokio::select! {
            biased;
            Some(u) = urgent.recv() => match u {
                Urgent::EndWorker(p) if Some(p) != pid => continue,
                u => return Err(Failed::Urgent(u)),
            },
            frame = frames.recv() => frame,
        };
        return match frame {
            None => Err(Failed::Crashed),
            Some(Ok(FromWorker::LiveText { job_id, text })) if job_id == *id => {
                texts.send_replace(LiveText(text.as_str().to_owned()));
                continue;
            }
            Some(Ok(FromWorker::Done {
                job_id,
                transcript,
                compute_ms,
            })) if job_id == *id && answer == LiveAnswer::Done => Ok(Outcome::Done {
                transcript,
                compute_ms,
            }),
            Some(Ok(FromWorker::LiveCancelled { job_id }))
                if job_id == *id && answer == LiveAnswer::Cancelled =>
            {
                Ok(Outcome::Cancelled)
            }
            // The worker lives on and ignores this job's later frames.
            Some(Ok(FromWorker::Failed {
                job_id: Some(job_id),
                code,
                ..
            })) if job_id == *id => Ok(Outcome::Failed(Failed::Engine(code))),
            Some(_) => Err(Failed::Protocol),
        };
    }
}

enum LoadStep {
    Loaded(u64, EngineInfo),
    TimedOut,
    Died,
    WrongVersion,
    Refused,
    Unexpected,
    Urgent(Urgent),
}

/// What a wait inside a job or a load ended with.
enum Waited<T> {
    Got(T),
    TimedOut,
    Urgent(Urgent),
}

/// How long the worker may take to stop a job whose client hung up: it works through a
/// piece of up to 30 seconds of audio first. Then it is ended.
const HANG_UP_WAIT: Duration = Duration::from_secs(3);

/// Waits for `fut`, the deadline, or an urgent message, in that order of priority. An
/// urgent stop for a worker other than `pid` (a stale request) is ignored.
async fn wait_or_urgent<F: Future>(
    fut: F,
    deadline: Instant,
    urgent: &mut mpsc::UnboundedReceiver<Urgent>,
    pid: Option<u32>,
) -> Waited<F::Output> {
    tokio::pin!(fut);
    loop {
        tokio::select! {
            biased;
            v = &mut fut => return Waited::Got(v),
            () = sleep_until(deadline) => return Waited::TimedOut,
            Some(u) = urgent.recv() => match u {
                Urgent::EndWorker(p) if Some(p) != pid => continue,
                u => return Waited::Urgent(u),
            },
        }
    }
}

/// `now + d`, or a time far in the future if that would overflow.
fn deadline_after(d: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(d)
        .unwrap_or_else(|| now + Duration::from_secs(10 * 365 * 86_400))
}

impl Owner {
    async fn run(mut self) {
        loop {
            self.publish();
            let idle_deadline = self.idle_deadline();
            let wake = tokio::select! {
                // Urgent first: a stop that arrived during the last request is handled
                // before the next job starts, never inside it.
                biased;
                u = self.urgent.recv() => Wake::Urgent(u),
                r = self.requests.recv() => Wake::Request(r),
                s = wait_exit(&mut self.worker) => Wake::Exited(s),
                () = sleep_until_opt(self.cooldown_until) => Wake::CooldownOver,
                () = sleep_until_opt(idle_deadline) => Wake::IdleOver,
            };
            match wake {
                Wake::Request(Some(request)) => {
                    if !self.handle(request).await {
                        return;
                    }
                    // Whatever the request was, the idle time counts from now.
                    self.idle_since = Some(Instant::now());
                    self.idle_extended = false;
                }
                Wake::IdleOver => {
                    if self.extend_idle() {
                        continue;
                    }
                    self.idle_since = None;
                    self.idle_extended = false;
                    self.stop_worker().await;
                }
                Wake::Request(None) | Wake::Urgent(None) => {
                    self.stop_worker().await;
                    return;
                }
                Wake::Urgent(Some(urgent)) => self.on_urgent(urgent).await,
                Wake::Exited(status) => self.died_idle(status.ok()),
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
            if let Some(ack) = self.abort_ack.take() {
                self.kill_worker(ExitCause::Unloaded).await;
                let _ = ack.send(());
                return;
            }
        }
    }

    /// Acts on an urgent message that arrived while idle, or was passed up from a job or
    /// a load. An abort is finished by the run loop.
    async fn on_urgent(&mut self, urgent: Urgent) {
        match urgent {
            Urgent::EndWorker(pid) => {
                if self.worker.as_ref().and_then(|w| w.pid) == Some(pid) {
                    self.kill_worker(ExitCause::MemoryLimit).await;
                    self.enter_error_for_cooldown(ErrorReason::MemoryLimit);
                }
            }
            Urgent::Abort(ack) => self.abort_ack = Some(ack),
            Urgent::Stop => self.kill_worker(ExitCause::Stopped).await,
        }
    }

    /// Handles one request; `false` means stop.
    async fn handle(&mut self, request: Request) -> bool {
        match request {
            Request::Job {
                job,
                permit,
                mut reply,
            } => {
                let result = self.run_job(&job, &mut reply).await;
                // Publish and free the gate before answering, so a caller that sends
                // its next job straight away never sees its own job as busy.
                self.publish();
                drop(permit);
                if let Some(result) = result {
                    let _ = reply.send(result);
                }
            }
            Request::Live {
                mut job,
                permit,
                mut reply,
            } => {
                let result = self.run_live(&mut job, &mut reply).await;
                // No more audio is taken, and the state is current, before the answer.
                drop(job);
                self.publish();
                let _ = reply.send(LiveEnded {
                    permit: Some(permit),
                    result,
                });
            }
            Request::Warm { permit, reply } => {
                let result = self.warm().await;
                self.publish();
                drop(permit);
                let _ = reply.send(result);
            }
            Request::Unload => self.stop_worker().await,
            Request::SetIdle(after, percent) => {
                self.idle_after = after;
                self.idle_active_percent = percent;
            }
            Request::SetSandbox(on, ack) => {
                let on = on && self.sandbox.is_some();
                if on != self.sandbox_on {
                    self.stop_worker().await;
                    self.sandbox_on = on;
                    self.loaded_in_sandbox = false;
                    // Turned back on: checked again before a worker starts in it.
                    self.sandbox_check = SandboxCheck::NotRun;
                    self.crashes.clear();
                    self.looped_once = false;
                    if matches!(
                        self.error,
                        Some(
                            ErrorReason::Sandbox
                                | ErrorReason::SandboxCpu
                                | ErrorReason::CrashLoop
                                | ErrorReason::CrashLoopStuck
                        )
                    ) {
                        self.leave_error();
                    }
                }
                let _ = ack.send(());
            }
            Request::SetModel(model, ack) => {
                self.stop_worker().await;
                // A failed self-test belongs to the model file: another silence detector
                // does not clear it (the caller does, with `retry_load`, when the file
                // itself changed).
                let same_model = matches!((&self.model, &model), (Some(a), Some(b))
                    if a.model_id == b.model_id && a.model_path == b.model_path);
                self.model = model;
                let size = self.model.as_ref().map_or(0, |m| file_size(&m.model_path));
                self.memory.model.store(size, Ordering::SeqCst);
                self.info = None;
                (self.live_strikes, self.live_rest_until) = (0, None);
                match self.model {
                    None => self.enter_error(ErrorReason::NoModel),
                    Some(_) => {
                        let leave = match self.error {
                            Some(ErrorReason::NoModel | ErrorReason::ModelLoadFailed) => true,
                            Some(ErrorReason::SelfTestFailed) => !same_model,
                            _ => false,
                        };
                        if leave {
                            self.leave_error();
                        }
                    }
                }
                if let Some(ack) = ack {
                    let _ = ack.send(());
                }
            }
            Request::SelfTest {
                jobs,
                permit,
                reply,
            } => {
                let result = self.self_test(&jobs, &permit).await;
                self.publish();
                drop(permit);
                let _ = reply.send(result);
            }
            Request::FailSelfTest(ack) => {
                self.enter_error(ErrorReason::SelfTestFailed);
                let _ = ack.send(());
            }
            Request::RetryLoad(ack) => {
                let sandbox = matches!(
                    self.error,
                    Some(ErrorReason::Sandbox | ErrorReason::SandboxCpu)
                ) && self.sandbox_check != SandboxCheck::Leaked;
                if sandbox {
                    self.crashes.clear();
                }
                if sandbox
                    || matches!(
                        self.error,
                        Some(ErrorReason::ModelLoadFailed | ErrorReason::SelfTestFailed)
                    )
                {
                    self.leave_error();
                }
                let _ = ack.send(());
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

    /// Runs one job. Returns its answer, or `None` when the caller has gone.
    async fn run_job(
        &mut self,
        job: &Job,
        reply: &mut Reply<JobResult>,
    ) -> Option<Result<JobResult, JobError>> {
        if let Some(reason) = self.error {
            return Some(Err(JobError::NotReady(NotReadyWhy::Error(reason))));
        }
        self.busy = true;
        self.busy_until = job
            .estimate
            .and_then(|e| std::time::Instant::now().checked_add(e));
        self.publish();
        let result = self.serve(job, reply).await;
        self.busy = false;
        self.busy_until = None;
        result
    }

    async fn serve(
        &mut self,
        job: &Job,
        reply: &mut Reply<JobResult>,
    ) -> Option<Result<JobResult, JobError>> {
        self.notice_quiet_death().await;
        let mut load_ms = None;
        if !self.is_loaded() {
            match self.start_and_load().await {
                Ok(ms) => load_ms = Some(ms),
                Err(e) => return Some(Err(e)),
            }
        }
        if reply.is_closed() {
            // The caller gave up (perhaps during the load). Keep the worker and model.
            return None;
        }
        let Some(model) = self.worker.as_ref().and_then(|w| w.loaded.clone()) else {
            return Some(Err(JobError::Failed(FailCause::LoadCrashed)));
        };
        Some(match self.exchange(job, reply).await {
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
            Outcome::Cancelled => {
                self.kill_worker(ExitCause::Cancelled).await;
                return None;
            }
            Outcome::Dropped => return None,
            Outcome::Failed(failed) => Err(self.settle(failed, false).await),
        })
    }

    fn note_crash(&mut self, live: bool) {
        if live {
            self.wipe_cache();
        } else {
            self.count_crash();
        }
    }

    /// Ends the worker where a job's failure calls for it; the error for the caller.
    /// `live`: a crash is then not counted towards a crash loop.
    async fn settle(&mut self, failed: Failed, live: bool) -> JobError {
        match failed {
            Failed::Engine(ErrorCode::BadAudio) => JobError::BadAudio,
            Failed::Engine(_) => JobError::Failed(FailCause::Engine),
            Failed::BadOptions => JobError::BadOptions,
            Failed::Timeout => {
                self.kill_worker(ExitCause::Timeout).await;
                JobError::Timeout
            }
            Failed::Crashed => {
                let status = self.reap_worker(ExitCause::Crashed).await;
                if status.is_some_and(killed_from_outside) {
                    JobError::Failed(FailCause::Killed)
                } else {
                    self.note_crash(live);
                    JobError::Failed(FailCause::Crashed)
                }
            }
            Failed::Protocol => {
                self.kill_worker(ExitCause::Protocol).await;
                self.note_crash(live);
                JobError::Failed(FailCause::Protocol)
            }
            Failed::Urgent(urgent) => {
                let cause = match urgent {
                    Urgent::EndWorker(_) => FailCause::MemoryLimit,
                    Urgent::Abort(_) => FailCause::Aborted,
                    Urgent::Stop => FailCause::Stopped,
                };
                self.on_urgent(urgent).await;
                self.kill_worker(ExitCause::Unloaded).await;
                JobError::Failed(cause)
            }
        }
    }

    /// Runs one live job; `None` when it was cancelled.
    async fn run_live(
        &mut self,
        job: &mut LiveJob,
        reply: &mut oneshot::Sender<LiveEnded>,
    ) -> Result<Option<JobResult>, LiveError> {
        if let Some(reason) = self.error {
            return Err(JobError::NotReady(NotReadyWhy::Error(reason)).into());
        }
        self.busy = true;
        self.publish();
        let result = self.serve_live(job, reply).await;
        self.busy = false;
        result
    }

    async fn serve_live(
        &mut self,
        job: &mut LiveJob,
        reply: &mut oneshot::Sender<LiveEnded>,
    ) -> Result<Option<JobResult>, LiveError> {
        self.notice_quiet_death().await;
        let mut load_ms = None;
        if !self.is_loaded() {
            load_ms = Some(self.start_and_load().await?);
        }
        if !self.info.as_ref().is_some_and(|i| i.supports_streaming) {
            return Err(LiveError::NoStreaming);
        }
        // After the load, which the full pass needs anyway.
        if self.live_rest_until.is_some_and(|t| Instant::now() < t) {
            return Err(LiveError::Resting);
        }
        let Some(model) = self.worker.as_ref().and_then(|w| w.loaded.clone()) else {
            return Err(JobError::Failed(FailCause::LoadCrashed).into());
        };
        match self.exchange_live(job, reply).await {
            Outcome::Done {
                transcript,
                compute_ms,
            } => {
                self.looped_once = false;
                self.live_strikes = 0;
                Ok(Some(JobResult {
                    transcript,
                    model,
                    compute_ms,
                    load_ms,
                }))
            }
            // The worker said so itself: it and its model are kept.
            Outcome::Cancelled | Outcome::Dropped => {
                self.live_strikes = 0;
                Ok(None)
            }
            Outcome::Failed(failed) => {
                let error = self.settle(failed, true).await;
                if matches!(
                    error,
                    JobError::Timeout | JobError::Failed(FailCause::Crashed | FailCause::Protocol)
                ) {
                    self.live_strikes += 1;
                    if self.live_strikes >= LIVE_STRIKES {
                        // After the rest, one more failure is enough for the next.
                        self.live_strikes = LIVE_STRIKES - 1;
                        self.live_rest_until = Some(deadline_after(LIVE_REST));
                    }
                }
                Err(error.into())
            }
        }
    }

    /// Feeds the worker as pieces arrive and passes its text on, until the job is
    /// finished or cancelled and the worker has answered.
    async fn exchange_live(
        &mut self,
        job: &mut LiveJob,
        reply: &mut oneshot::Sender<LiveEnded>,
    ) -> Outcome {
        let Some(w) = self.worker.as_mut() else {
            return Outcome::Failed(Failed::Crashed);
        };
        let mut pipe = LivePipe {
            pid: w.pid,
            stdin: &mut w.stdin,
            frames: &mut w.frames,
            urgent: &mut self.urgent,
            step: self.live_step_limit,
            limit: None,
            id: &job.id,
            texts: &job.texts,
            answer: LiveAnswer::None,
            ended: None,
        };
        match pipe
            .feed_all(&job.opts, &mut job.pieces, &mut job.finish, reply)
            .await
        {
            Ok(outcome) => outcome,
            Err(failed) => Outcome::Failed(failed),
        }
    }

    /// A worker that died a moment ago may not have been noticed by the idle loop yet;
    /// treat it as an idle death so this job starts a new one instead of failing.
    async fn notice_quiet_death(&mut self) {
        let exited = self
            .worker
            .as_mut()
            .and_then(|w| w.child.try_wait().ok().flatten());
        if let Some(status) = exited {
            self.died_idle(Some(status));
        }
    }

    /// The idle worker has exited and been reaped: ends anything it left in its process
    /// group and counts a crash, unless something outside utter killed it.
    fn died_idle(&mut self, status: Option<ExitStatus>) {
        if let Some(w) = self.worker.take() {
            kill_group(w.pid);
        }
        self.event(Event::WorkerExited {
            cause: ExitCause::DiedIdle,
            status: status.map(exit_info),
        });
        if !status.is_some_and(killed_from_outside) {
            self.count_crash();
        }
    }

    /// Sends the job and waits for its answer, the deadline, the caller hanging up or an
    /// urgent stop. An answer that arrives together with the deadline wins.
    async fn exchange(&mut self, job: &Job, reply: &mut Reply<JobResult>) -> Outcome {
        let Some(w) = self.worker.as_mut() else {
            return Outcome::Failed(Failed::Crashed);
        };
        let Ok(header) = encode_header(&ToWorker::Transcribe {
            job_id: job.id.clone(),
            opts: job.opts.clone(),
            payload_len: job.pcm.len() as u64,
        }) else {
            return Outcome::Failed(Failed::BadOptions);
        };
        let payload = &job.audio[job.pcm.clone()];
        let deadline = deadline_after(job.limit);
        // The job's time is utter's own measure (sending, transcribing, answering), never
        // the worker's claim, so a misbehaving worker cannot shorten later time limits.
        let started = Instant::now();
        let pid = w.pid;
        let stdin = &mut w.stdin;
        let write = async {
            let sent: io::Result<()> = async {
                stdin.write_all(&header).await?;
                stdin.write_all(payload).await?;
                stdin.flush().await
            }
            .await;
            sent
        };
        let sending = async {
            tokio::select! {
                biased;
                r = write => Some(r.is_ok()),
                () = reply.closed() => None,
            }
        };
        match wait_or_urgent(sending, deadline, &mut self.urgent, pid).await {
            Waited::Got(Some(true)) => {}
            Waited::Got(Some(false)) => return Outcome::Failed(Failed::Crashed),
            Waited::Got(None) => return Outcome::Cancelled,
            Waited::TimedOut => return Outcome::Failed(Failed::Timeout),
            Waited::Urgent(u) => return Outcome::Failed(Failed::Urgent(u)),
        }
        let frames = &mut w.frames;
        let answer = async {
            tokio::select! {
                biased;
                f = frames.recv() => Some(f),
                () = reply.closed() => None,
            }
        };
        let frame = match wait_or_urgent(answer, deadline, &mut self.urgent, pid).await {
            Waited::Got(Some(f)) => f,
            Waited::Got(None) => {
                // Asked to stop, the worker keeps its model for the next job.
                let Ok(cancel) = encode_header(&ToWorker::Cancel {
                    job_id: job.id.clone(),
                }) else {
                    return Outcome::Cancelled;
                };
                let stopping = async {
                    w.stdin.write_all(&cancel).await.ok()?;
                    w.stdin.flush().await.ok()?;
                    w.frames.recv().await
                };
                let deadline = deadline.min(deadline_after(HANG_UP_WAIT));
                return match wait_or_urgent(stopping, deadline, &mut self.urgent, pid).await {
                    Waited::Got(Some(Ok(
                        FromWorker::Done { job_id, .. }
                        | FromWorker::Failed {
                            job_id: Some(job_id),
                            ..
                        },
                    ))) if job_id == job.id => Outcome::Dropped,
                    Waited::Urgent(u) => Outcome::Failed(Failed::Urgent(u)),
                    Waited::Got(_) | Waited::TimedOut => Outcome::Cancelled,
                };
            }
            Waited::TimedOut => return Outcome::Failed(Failed::Timeout),
            Waited::Urgent(u) => return Outcome::Failed(Failed::Urgent(u)),
        };
        match frame {
            None => Outcome::Failed(Failed::Crashed),
            Some(Ok(FromWorker::Done {
                job_id, transcript, ..
            })) if job_id == job.id => Outcome::Done {
                transcript,
                compute_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            },
            Some(Ok(FromWorker::Failed {
                job_id: Some(id),
                code,
                ..
            })) if id == job.id => Outcome::Failed(Failed::Engine(code)),
            Some(_) => Outcome::Failed(Failed::Protocol),
        }
    }

    async fn warm(&mut self) -> Result<(), JobError> {
        if let Some(reason) = self.error {
            return Err(JobError::NotReady(NotReadyWhy::Error(reason)));
        }
        if self.is_loaded() {
            return Ok(());
        }
        // Still `ready`: a request that arrives waits in line for this load, and is
        // told when it should be done if its wait runs out (`Retry-After`).
        self.warming = true;
        self.busy_until = Some(std::time::Instant::now() + crate::limit::DEFAULT_LOAD_ESTIMATE);
        self.publish();
        let result = self.start_and_load().await.map(|_| ());
        self.warming = false;
        self.busy_until = None;
        self.publish();
        result
    }

    /// The self-test: each job in turn, state `loading` throughout. `None` if it gave way.
    async fn self_test(
        &mut self,
        jobs: &[Job],
        permit: &Permit,
    ) -> Result<Option<Vec<JobResult>>, JobError> {
        if let Some(reason) = self.error {
            return Err(JobError::NotReady(NotReadyWhy::Error(reason)));
        }
        self.loading = true;
        self.publish();
        let mut results = Vec::with_capacity(jobs.len());
        let mut outcome = Ok(true);
        for job in jobs {
            // Nobody waits on this reply; dropping its receiver stops the job.
            let (mut reply, keep) = oneshot::channel();
            let give_way = async {
                permit.wanted().await;
                drop(keep);
                std::future::pending::<std::convert::Infallible>().await
            };
            let served = tokio::select! {
                served = self.serve(job, &mut reply) => served,
                never = give_way => match never {},
            };
            match served {
                Some(Ok(result)) => results.push(result),
                Some(Err(e)) => {
                    outcome = Err(e);
                    break;
                }
                None => {
                    outcome = Ok(false);
                    break;
                }
            }
        }
        self.loading = false;
        self.publish();
        outcome.map(|finished| finished.then_some(results))
    }

    /// Starts a worker if none runs, then loads the model. Returns the load time.
    async fn start_and_load(&mut self) -> Result<u64, JobError> {
        let Some(spec) = self.model.clone() else {
            self.enter_error(ErrorReason::NoModel);
            return Err(JobError::NotReady(NotReadyWhy::Error(ErrorReason::NoModel)));
        };
        let sandboxed = self.sandbox_on;
        let spec = if sandboxed {
            self.prepare_sandbox().await?;
            self.sandboxed_spec(spec)?
        } else {
            spec
        };
        if self.worker.is_none() {
            self.start_worker()?;
        }
        let place = if spec.on_cpu {
            utter_core::types::Backend::Cpu
        } else {
            utter_core::types::Backend::Gpu
        };
        match self.load_step(&spec).await {
            LoadStep::Loaded(_, info) if sandboxed && info.backend != Some(place) => {
                // A profile broken by a macOS update shows as the CPU: never run slowly
                // in silence, and do not keep the model in memory.
                self.kill_worker(ExitCause::Protocol).await;
                self.enter_error(ErrorReason::SandboxCpu);
                Err(JobError::NotReady(NotReadyWhy::Error(
                    ErrorReason::SandboxCpu,
                )))
            }
            LoadStep::Loaded(load_ms, info) => {
                if sandboxed {
                    self.loaded_in_sandbox = true;
                }
                if let Some(w) = self.worker.as_mut() {
                    w.loaded = Some(spec.model_id.clone());
                }
                self.info = Some(info);
                self.event(Event::Loaded {
                    load_ms,
                    sandboxed: self.sandbox_on,
                });
                self.publish();
                Ok(load_ms)
            }
            LoadStep::TimedOut => {
                self.kill_worker(ExitCause::LoadTimeout).await;
                self.count_crash();
                Err(JobError::Failed(FailCause::LoadTimeout))
            }
            LoadStep::Died => {
                let greeted = self.worker.as_ref().is_some_and(|w| w.greeted);
                self.reap_worker(ExitCause::Crashed).await;
                if sandboxed && !greeted {
                    // Ended before it said hello: sandbox-exec could not apply the profile
                    // or start the worker. Not a crash of the model.
                    self.wipe_cache();
                    return Err(self.sandbox_failed());
                }
                self.count_crash();
                Err(JobError::Failed(FailCause::LoadCrashed))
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
            LoadStep::Urgent(urgent) => {
                let cause = match urgent {
                    Urgent::Stop => FailCause::Stopped,
                    _ => FailCause::Aborted,
                };
                self.on_urgent(urgent).await;
                self.kill_worker(ExitCause::Unloaded).await;
                Err(JobError::Failed(cause))
            }
        }
    }

    /// How to start the worker now: inside the sandbox when it is on.
    fn worker_spawn(&self) -> io::Result<WorkerSpawn> {
        match (&self.sandbox, self.sandbox_on) {
            (Some(setup), true) => {
                let cache = setup
                    .cache_root
                    .clone()
                    .ok_or_else(|| io::Error::other("no cache directory"))?;
                let params = crate::sandbox::Params::resolve(&setup.exe, &setup.models, &cache)?;
                Ok(crate::sandbox::wrap(
                    &self.spawn,
                    &params,
                    &setup.sandbox_exec,
                ))
            }
            _ => Ok(self.spawn.clone()),
        }
    }

    fn sandbox_failed(&mut self) -> JobError {
        self.enter_error(ErrorReason::Sandbox);
        JobError::NotReady(NotReadyWhy::Error(ErrorReason::Sandbox))
    }

    fn start_worker(&mut self) -> Result<(), JobError> {
        let spawn = match self.worker_spawn() {
            Ok(spawn) => spawn,
            Err(e) => {
                self.event(Event::SpawnFailed { kind: e.kind() });
                return Err(self.sandbox_failed());
            }
        };
        let sandboxed = self.sandbox_on;
        let mut command = Command::new(&spawn.program);
        // The worker gets a cleared environment plus a short allow-list, so nothing in
        // the daemon's environment (other programs' tokens, library paths the engine
        // would honour) reaches the engine. Its own process group lets utter end any
        // helper process it might start together with it.
        command.env_clear();
        for name in WORKER_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("GGML_NO_BACKTRACE", "1")
            .process_group(0)
            .args(&spawn.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // The server holds this lock only for the instant of an accept.
        let held = self
            .spawn_lock
            .as_ref()
            .map(|l| l.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let spawned = command.spawn();
        drop(held);
        let spawned = spawned.and_then(|mut child| {
            let stdin = child.stdin.take();
            let stdout = child.stdout.take();
            match (stdin, stdout) {
                (Some(stdin), Some(stdout)) => Ok((child, stdin, stdout)),
                _ => Err(io::Error::other("worker pipes missing")),
            }
        });
        let (child, stdin, stdout) = match spawned {
            Ok(parts) => parts,
            Err(e) => {
                self.event(Event::SpawnFailed { kind: e.kind() });
                // sandbox-exec itself could not be started: no worker will ever run.
                if sandboxed {
                    return Err(self.sandbox_failed());
                }
                self.count_crash();
                return Err(JobError::Failed(FailCause::LoadCrashed));
            }
        };
        let (frames_tx, frames) = mpsc::channel(4);
        tokio::spawn(read_frames(stdout, frames_tx, self.memory.new_worker()));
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
    /// A well-formed hello with another protocol version means another build of utter;
    /// anything else first is a fault, counted as a crash.
    async fn load_step(&mut self, spec: &LoadSpec) -> LoadStep {
        // The limits sit on top of the model: known before it loads, so a load is guarded.
        self.memory
            .model
            .store(file_size(&spec.model_path), Ordering::SeqCst);
        let Some(w) = self.worker.as_mut() else {
            return LoadStep::Died;
        };
        let deadline = deadline_after(self.load_limit);
        let pid = w.pid;
        if !w.greeted {
            match wait_or_urgent(w.frames.recv(), deadline, &mut self.urgent, pid).await {
                Waited::TimedOut => return LoadStep::TimedOut,
                Waited::Urgent(u) => return LoadStep::Urgent(u),
                Waited::Got(None) => return LoadStep::Died,
                Waited::Got(Some(Ok(FromWorker::Hello { proto, build })))
                    if proto == PROTO_VERSION && build == utter_core::BUILD_ID =>
                {
                    w.greeted = true;
                }
                Waited::Got(Some(Ok(FromWorker::Hello { .. }))) => return LoadStep::WrongVersion,
                Waited::Got(Some(_)) => return LoadStep::Unexpected,
            }
        }
        let Ok(header) = encode_header(&ToWorker::Load(spec.clone())) else {
            return LoadStep::Unexpected;
        };
        let stdin = &mut w.stdin;
        let write = async {
            stdin.write_all(&header).await?;
            stdin.flush().await
        };
        match wait_or_urgent(write, deadline, &mut self.urgent, pid).await {
            Waited::TimedOut => return LoadStep::TimedOut,
            Waited::Urgent(u) => return LoadStep::Urgent(u),
            Waited::Got(Err(_)) => return LoadStep::Died,
            Waited::Got(Ok(())) => {}
        }
        match wait_or_urgent(w.frames.recv(), deadline, &mut self.urgent, pid).await {
            Waited::TimedOut => LoadStep::TimedOut,
            Waited::Urgent(u) => LoadStep::Urgent(u),
            Waited::Got(None) => LoadStep::Died,
            Waited::Got(Some(Ok(FromWorker::Loaded { load_ms, info }))) => {
                LoadStep::Loaded(load_ms, info)
            }
            Waited::Got(Some(Ok(FromWorker::Failed { job_id: None, .. }))) => LoadStep::Refused,
            Waited::Got(Some(_)) => LoadStep::Unexpected,
        }
    }

    /// When the loaded model becomes idle long enough to unload, if ever.
    fn idle_deadline(&self) -> Option<Instant> {
        if !self.is_loaded() || self.busy {
            return None;
        }
        let after = self.idle_after?;
        let after = if self.idle_extended {
            after * self.idle_active_percent / 100
        } else {
            after
        };
        Some(self.idle_since? + after)
    }

    /// At the first idle deadline: if the person is at the Mac, puts the unload off once
    /// (to `idle_active_percent` % of the idle time) and returns true.
    fn extend_idle(&mut self) -> bool {
        if self.idle_extended
            || self.idle_active_percent <= 100
            || !self.presence.as_ref().is_some_and(|at_mac| (at_mac.0)())
        {
            return false;
        }
        self.idle_extended = true;
        let after_ms = self.idle_deadline().map_or(0, |d| {
            d.saturating_duration_since(Instant::now()).as_millis()
        });
        self.event(Event::UnloadExtended {
            after_ms: u64::try_from(after_ms).unwrap_or(u64::MAX),
        });
        true
    }

    fn is_loaded(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.loaded.is_some())
    }

    /// Ends the worker at once and reaps it.
    async fn kill_worker(&mut self, cause: ExitCause) {
        if let Some(mut w) = self.worker.take() {
            kill_group(w.child.id());
            let _ = w.child.start_kill();
            let status = w.child.wait().await.ok().map(exit_info);
            self.event(Event::WorkerExited { cause, status });
            self.publish();
        }
    }

    /// Reaps a worker that is exiting by itself, ending it if it does not within 500 ms.
    async fn reap_worker(&mut self, cause: ExitCause) -> Option<ExitStatus> {
        let mut w = self.worker.take()?;
        {
            let group = w.child.id();
            let status = match timeout(Duration::from_millis(500), w.child.wait()).await {
                Ok(Ok(status)) => Some(status),
                _ => {
                    kill_group(group);
                    let _ = w.child.start_kill();
                    w.child.wait().await.ok()
                }
            };
            kill_group(group);
            self.event(Event::WorkerExited {
                cause,
                status: status.map(exit_info),
            });
            self.publish();
            status
        }
    }

    /// Asks the worker to exit (closes its input), ending it after 250 ms.
    async fn stop_worker(&mut self) {
        if let Some(w) = self.worker.take() {
            let Worker {
                mut child, stdin, ..
            } = w;
            let group = child.id();
            drop(stdin);
            let status = match timeout(Duration::from_millis(250), child.wait()).await {
                Ok(Ok(status)) => Some(status),
                _ => {
                    kill_group(group);
                    let _ = child.start_kill();
                    child.wait().await.ok()
                }
            };
            kill_group(group);
            self.event(Event::WorkerExited {
                cause: ExitCause::Unloaded,
                status: status.map(exit_info),
            });
            self.publish();
        }
    }

    /// Before a sandboxed worker starts: finds the per-user cache directory (once), makes
    /// sure the worker's cache folder is a real folder of this user, and runs the
    /// self-check unless it has passed. Off the health path (a blocking task).
    async fn prepare_sandbox(&mut self) -> Result<(), JobError> {
        if self.sandbox_check == SandboxCheck::Leaked {
            return Err(self.sandbox_failed());
        }
        let Some(setup) = self.sandbox.as_mut() else {
            return Ok(());
        };
        if setup.cache_root.is_none() {
            match tokio::task::spawn_blocking(crate::sandbox::user_cache_dir).await {
                Ok(Ok(dir)) => setup.cache_root = Some(dir),
                _ => return Err(self.sandbox_failed()),
            }
        }
        let setup = setup.clone();
        if !setup.sandbox_exec.exists() {
            // Not a passing hiccup: macOS has no sandbox-exec.
            return Err(self.sandbox_failed());
        }
        if self.sandbox_check == SandboxCheck::Passed {
            let root = setup.cache_root.clone().unwrap_or_default();
            return match crate::sandbox::ensure_worker_cache(&root) {
                Ok(_) => Ok(()),
                Err(_) => Err(self.sandbox_failed()),
            };
        }
        let home = setup
            .models
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let lock = self.spawn_lock.clone();
        let checked = tokio::task::spawn_blocking(move || {
            crate::sandbox::self_check(&setup, &home, lock.as_deref())
        })
        .await
        .unwrap_or_else(|_| Err(CheckError::CouldNotRun("the check stopped".into())));
        match checked {
            Ok(()) => {
                self.sandbox_check = SandboxCheck::Passed;
                self.event(Event::SandboxChecked {
                    result: "passed",
                    first: None,
                });
                Ok(())
            }
            Err(CheckError::Leak(tries)) => {
                self.sandbox_check = SandboxCheck::Leaked;
                self.event(Event::SandboxChecked {
                    result: "leaked",
                    first: tries.first().copied(),
                });
                Err(self.sandbox_failed())
            }
            Err(CheckError::CouldNotRun(_)) => {
                self.event(Event::SandboxChecked {
                    result: "could_not_run",
                    first: None,
                });
                // Counted like a crash: three in a row are the sandbox error.
                self.count_crash();
                self.publish();
                Err(JobError::Failed(FailCause::LoadCrashed))
            }
        }
    }

    /// Empties the worker's cache folder after a sandboxed worker ended badly.
    fn wipe_cache(&self) {
        if !self.sandbox_on {
            return;
        }
        if let Some(root) = self.sandbox.as_ref().and_then(|s| s.cache_root.as_ref()) {
            let _ = crate::sandbox::wipe_worker_cache(root);
        }
    }

    /// The load spec with real paths, which must be inside the models folder (the only
    /// files the sandbox lets the worker read).
    fn sandboxed_spec(&mut self, mut spec: LoadSpec) -> Result<LoadSpec, JobError> {
        let Some(models) = self.sandbox.as_ref().map(|s| s.models.clone()) else {
            return Ok(spec);
        };
        let inside = |p: &std::path::Path| crate::sandbox::model_path_inside(p, &models);
        let model = inside(&spec.model_path);
        let vad = spec.vad_path.as_deref().map(inside);
        match (model, vad) {
            (Some(model), None) => {
                spec.model_path = model;
                Ok(spec)
            }
            (Some(model), Some(Some(vad))) => {
                spec.model_path = model;
                spec.vad_path = Some(vad);
                Ok(spec)
            }
            _ => Err(self.sandbox_failed()),
        }
    }

    fn count_crash(&mut self) {
        self.wipe_cache();
        let now = Instant::now();
        self.crashes.push_back(now);
        // After one crash loop, crashes count until a job succeeds, with no window.
        while !self.looped_once
            && self
                .crashes
                .front()
                .is_some_and(|t| now.duration_since(*t) > self.crash_window)
        {
            self.crashes.pop_front();
        }
        if self.crashes.len() >= self.crash_limit as usize {
            self.crashes.clear();
            // Crashes before any model ever loaded inside the sandbox are the sandbox's:
            // a crash loop would only retry a profile that cannot work.
            if self.sandbox_on && !self.loaded_in_sandbox {
                self.enter_error(ErrorReason::Sandbox);
                return;
            }
            if self.looped_once {
                self.enter_error(ErrorReason::CrashLoopStuck);
            } else {
                self.looped_once = true;
                self.enter_error_for_cooldown(ErrorReason::CrashLoop);
            }
        }
    }

    fn enter_error_for_cooldown(&mut self, reason: ErrorReason) {
        self.cooldown_until = Some(deadline_after(self.crash_cooldown));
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
            info: self.info.clone(),
            unload_at: self.idle_deadline().map(Instant::into_std),
            warming: self.warming,
            sandbox_on: self.sandbox_on,
            sandbox_check: self.sandbox_check,
        }));
        if let Some(changed) = &self.changed {
            changed.notify_one();
        }
    }
}

/// Reads frames from the worker's stdout into a channel, so the owner can wait on them
/// in `select!` safely. Ends at the end of the stream; a bad frame is passed on as
/// `Err` and ends it too. Memory reports are kept in `memory`, not passed on: they come
/// at any time and answer nothing.
async fn read_frames<R: tokio::io::AsyncRead + Unpin>(
    mut out: R,
    frames: mpsc::Sender<Result<FromWorker, ()>>,
    graphics: Arc<AtomicU64>,
) {
    read_frames_into(&mut out, &frames, &graphics).await;
    graphics.store(0, Ordering::SeqCst);
}

async fn read_frames_into<R: tokio::io::AsyncRead + Unpin>(
    out: &mut R,
    frames: &mpsc::Sender<Result<FromWorker, ()>>,
    graphics: &AtomicU64,
) {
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
        if let Ok(FromWorker::Memory { gpu_bytes }) = frame {
            graphics.store(gpu_bytes, Ordering::SeqCst);
            continue;
        }
        let bad = frame.is_err();
        if frames.send(frame).await.is_err() || bad {
            return;
        }
    }
}

/// A file's size in bytes, 0 if it cannot be read.
fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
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

/// Ended by SIGKILL. utter's own kills go through other paths, so this one came from
/// outside, most often macOS ending the process to free memory.
fn killed_from_outside(status: ExitStatus) -> bool {
    status.signal() == Some(rustix::process::Signal::KILL.as_raw())
}

fn exit_info(status: ExitStatus) -> ExitInfo {
    ExitInfo {
        code: status.code(),
        signal: status.signal(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use utter_core::proto::write_frame;

    fn frame(msg: &FromWorker) -> Vec<u8> {
        let mut buf = Vec::new();
        write_frame(&mut buf, msg, &[]).expect("frame");
        buf
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test]
    async fn memory_reports_are_kept_never_passed_on_and_cleared_at_the_end() {
        let memory = WorkerMemory::default();
        let (mut tx, rx) = tokio::io::duplex(4096);
        let (frames_tx, mut frames) = mpsc::channel(4);
        tokio::spawn(read_frames(rx, frames_tx, memory.new_worker()));
        let hello = FromWorker::Hello {
            proto: PROTO_VERSION,
            build: "b".into(),
        };
        for msg in [
            FromWorker::Memory { gpu_bytes: 100 },
            hello.clone(),
            FromWorker::Memory { gpu_bytes: 200 },
        ] {
            tx.write_all(&frame(&msg)).await.expect("write");
        }
        assert_eq!(frames.recv().await, Some(Ok(hello)));
        settle().await;
        assert_eq!(memory.graphics(), 200);
        assert!(frames.try_recv().is_err(), "a report is not a reply");
        drop(tx);
        assert_eq!(frames.recv().await, None);
        assert_eq!(memory.graphics(), 0, "nothing once the worker is gone");
    }

    #[tokio::test]
    async fn an_old_workers_late_report_does_not_count_for_the_new_one() {
        let memory = WorkerMemory::default();
        let (mut old_tx, old_rx) = tokio::io::duplex(4096);
        let (old_frames, _keep) = mpsc::channel(4);
        tokio::spawn(read_frames(old_rx, old_frames, memory.new_worker()));
        let (mut new_tx, new_rx) = tokio::io::duplex(4096);
        let (new_frames, _keep_new) = mpsc::channel(4);
        tokio::spawn(read_frames(new_rx, new_frames, memory.new_worker()));
        new_tx
            .write_all(&frame(&FromWorker::Memory { gpu_bytes: 7 }))
            .await
            .expect("write");
        settle().await;
        old_tx
            .write_all(&frame(&FromWorker::Memory { gpu_bytes: 999 }))
            .await
            .expect("write");
        drop(old_tx);
        settle().await;
        assert_eq!(memory.graphics(), 7);
    }
}
