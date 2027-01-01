//! The daemon: start-up, reloading and shutdown around the server and the supervisor.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arc_swap::ArcSwap;
use tokio::sync::{mpsc, watch};
use utter_core::clients::{ClientStore, TokenTable};
use utter_core::config::{Config, ConfigError, ConfigProblem, MAX_SETTINGS_BYTES, parse_config};
use utter_core::download;
use utter_core::lock::{DaemonLock, LockError};
use utter_core::logfile::{LogEvent, LogLevel, LogWriter};
use utter_core::models::{Entry, Kind};
use utter_core::paths::{HomeError, UtterHome};
use utter_core::proto::LoadSpec;
use utter_core::types::ModelId;
use utter_core::verified::FileCheck;

use crate::api::{ApiSettings, App, DaemonState, Phase};
use crate::app_status::{AppStatus, DaemonPhase, phase_of};
use crate::health::ErrorReason;
use crate::history::History;
use crate::logger::Logger;
use crate::pools::Pools;
use crate::selftest::{Clips, Verdict};
use crate::server::ServerOptions;
use crate::supervisor::{
    Event, ExitCause, FailCause, JobError, NotReadyWhy, Supervisor, SupervisorConfig, WorkerSpawn,
};

/// How the daemon runs. Every time is a field so tests can shorten it.
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    /// utter's home folder.
    pub home: UtterHome,
    /// The worker program.
    pub worker: WorkerSpawn,
    /// Connection rules.
    pub server: ServerOptions,
    /// How often the settings file and clients folder are checked (2 s).
    pub poll: Duration,
    /// Wait between the two reads that must match before settings apply (200 ms).
    pub settle: Duration,
    /// Time a running job gets at shutdown (15 s).
    pub shutdown_grace: Duration,
    /// The longest a model load may take (60 s).
    pub load_limit: Duration,
    /// The crash-loop cool-down (60 s).
    pub crash_cooldown: Duration,
    /// The job limit's floor (30 s).
    pub job_floor: Duration,
    /// Time for a whole upload (30 s).
    pub body_window: Duration,
    /// Tests only: an upper bound on the job limit.
    pub limit_cap: Option<Duration>,
    /// What one minute of `idle_unload_minutes` is (60 s; shorter in tests).
    pub idle_minute: Duration,
    /// The self-test's clips; `None` skips the self-test (tests).
    pub selftest: Option<Arc<Clips>>,
    /// How often memory is checked while a job runs (250 ms); idle, 8 times as long.
    pub memory_poll: Duration,
    /// After a self-test that was stopped, how long until it runs again (15 min).
    pub self_test_retry: Duration,
    /// The model list: only its files load, and only once `utter models download` has
    /// verified them (spec 17d, M5-b). The built-in list; tests give their own.
    pub models: Vec<Entry>,
    /// This build's engine, checked against each model's tested engines.
    pub engine: &'static str,
    /// How problems are shown to the person (macOS notifications).
    pub notifier: crate::notify::Notifier,
    /// How often the state is checked for notifications (1 s).
    pub notify_every: Duration,
    /// How to start the worker in its sandbox (the `worker_sandbox` setting turns it on
    /// and off); `None` never sandboxes it (tests with the fake worker).
    pub sandbox: Option<crate::sandbox::Setup>,
    /// Whether the person is at the Mac, which puts the idle unload off once
    /// (`idle_unload_active_percent`); `None`: never put off (tests, no desktop).
    pub presence: Option<crate::supervisor::PresenceProbe>,
}

impl DaemonOptions {
    /// The production values.
    pub fn new(home: UtterHome, worker: WorkerSpawn) -> DaemonOptions {
        DaemonOptions {
            home,
            worker,
            server: ServerOptions::default(),
            poll: Duration::from_secs(2),
            settle: Duration::from_millis(200),
            shutdown_grace: Duration::from_secs(15),
            load_limit: Duration::from_secs(60),
            crash_cooldown: Duration::from_secs(60),
            job_floor: crate::limit::JOB_FLOOR,
            body_window: Duration::from_secs(30),
            limit_cap: None,
            idle_minute: Duration::from_secs(60),
            selftest: None,
            memory_poll: Duration::from_millis(250),
            self_test_retry: Duration::from_secs(15 * 60),
            models: utter_core::models::LIST.to_vec(),
            engine: utter_engine::ENGINE_VERSION,
            notifier: crate::notify::Notifier::Osascript,
            notify_every: Duration::from_secs(1),
            presence: None,
            sandbox: None,
        }
    }
}

/// Why the daemon could not start.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// utter's home folder is missing, open or owned by someone else.
    #[error(transparent)]
    Home(#[from] HomeError),
    /// Another daemon holds the lock.
    #[error("another utter daemon is already running{}", .pid.map(|p| format!(" (process {p})")).unwrap_or_default())]
    AlreadyRunning {
        /// Its process ID, if recorded.
        pid: Option<u32>,
    },
    /// The socket path is longer than macOS allows.
    #[error("the socket path is {len} bytes, over the limit of 103; use a shorter UTTER_HOME")]
    SocketPathTooLong {
        /// Its length.
        len: usize,
    },
    /// Some other start-up step failed.
    #[error("{what}: {source}")]
    Io {
        /// The step.
        what: &'static str,
        /// The cause.
        source: io::Error,
    },
}

impl DaemonError {
    /// A failure that starting again cannot fix (the home, the socket path, another
    /// daemon). Under launchd the daemon exits 0 after one notification for these, so
    /// launchd does not start it again and again (I4).
    pub fn is_permanent(&self) -> bool {
        match self {
            DaemonError::Home(HomeError::Io { .. }) => false,
            DaemonError::Home(_)
            | DaemonError::AlreadyRunning { .. }
            | DaemonError::SocketPathTooLong { .. } => true,
            DaemonError::Io { .. } => false,
        }
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn only_failures_a_restart_cannot_fix_are_permanent() {
        assert!(DaemonError::AlreadyRunning { pid: Some(1) }.is_permanent());
        assert!(DaemonError::SocketPathTooLong { len: 200 }.is_permanent());
        assert!(DaemonError::Home(HomeError::NoHome).is_permanent());
        assert!(
            !DaemonError::Home(HomeError::Io {
                path: "/x".into(),
                source: io::Error::other("disk full"),
            })
            .is_permanent(),
            "a disk error may pass"
        );
        assert!(
            !DaemonError::Io {
                what: "x",
                source: io::Error::other("disk"),
            }
            .is_permanent()
        );
    }
}

/// Receives reload and shutdown requests. Only the binaries connect these to signals.
#[derive(Debug)]
pub struct Control {
    reload: mpsc::UnboundedReceiver<()>,
    shutdown: mpsc::UnboundedReceiver<()>,
    stop_job: mpsc::UnboundedReceiver<()>,
    status: Option<watch::Sender<Option<AppStatus>>>,
    dictation: Option<(
        mpsc::Receiver<crate::dictation::DictationMsg>,
        mpsc::Receiver<crate::dictation::LiveStart>,
    )>,
}

/// The menu bar app's side of a daemon started with [`control_with_app`].
#[derive(Debug)]
pub struct AppLink {
    /// `None` until the daemon holds utter's lock, has opened its log and is listening
    /// on its socket; then the daemon's state on every change, ending with `Stopping`.
    /// A daemon that does not get that far drops the sender without sending.
    pub status: watch::Receiver<Option<AppStatus>>,
    /// Dictations for the daemon (answered one at a time; one more may wait).
    pub dictation: mpsc::Sender<crate::dictation::DictationMsg>,
    /// Live words for a recording that has just begun. Apart from `dictation`, so they
    /// never take the place of a recording waiting there.
    pub live: mpsc::Sender<crate::dictation::LiveStart>,
}

/// Sends reload and shutdown requests to a running daemon.
#[derive(Debug, Clone)]
pub struct ControlHandle {
    reload: mpsc::UnboundedSender<()>,
    shutdown: mpsc::UnboundedSender<()>,
    stop_job: mpsc::UnboundedSender<()>,
}

impl ControlHandle {
    /// Reloads settings and clients.
    pub fn reload(&self) {
        let _ = self.reload.send(());
    }

    /// Shuts down: the first request waits for a running job (up to the grace), a second
    /// ends at once.
    pub fn shutdown(&self) {
        let _ = self.shutdown.send(());
    }

    /// Stops the running job and the worker (`utter cancel`). Handled by its own task,
    /// so it works while the main loop waits for a job (a model switch).
    pub fn stop_job(&self) {
        let _ = self.stop_job.send(());
    }
}

/// A connected pair.
pub fn control() -> (ControlHandle, Control) {
    let (reload_tx, reload) = mpsc::unbounded_channel();
    let (shutdown_tx, shutdown) = mpsc::unbounded_channel();
    let (stop_job_tx, stop_job) = mpsc::unbounded_channel();
    (
        ControlHandle {
            reload: reload_tx,
            shutdown: shutdown_tx,
            stop_job: stop_job_tx,
        },
        Control {
            reload,
            shutdown,
            stop_job,
            status: None,
            dictation: None,
        },
    )
}

/// A connected pair plus the status feed for the menu bar app.
pub fn control_with_app() -> (ControlHandle, Control, AppLink) {
    let (handle, mut control) = control();
    let (tx, status) = watch::channel(None);
    control.status = Some(tx);
    let (dictation, requests) = mpsc::channel(1);
    let (live, live_requests) = mpsc::channel(4);
    control.dictation = Some((requests, live_requests));
    (
        handle,
        control,
        AppLink {
            status,
            dictation,
            live,
        },
    )
}

/// Connects SIGHUP to reload, SIGTERM and SIGINT to shutdown, and SIGUSR1 to stopping
/// the running job (`utter cancel`, sent by launchd). Call before anything records the
/// process ID, since SIGHUP's and SIGUSR1's default action ends the process. Must run
/// inside the tokio runtime.
pub fn wire_signals(handle: ControlHandle) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut hup = signal(SignalKind::hangup())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut usr1 = signal(SignalKind::user_defined1())?;
    let stop_job = handle.clone();
    tokio::spawn(async move {
        while usr1.recv().await.is_some() {
            stop_job.stop_job();
        }
    });
    let reload = handle.clone();
    tokio::spawn(async move {
        while hup.recv().await.is_some() {
            reload.reload();
        }
    });
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(()) = term.recv() => handle.shutdown(),
                Some(()) = int.recv() => handle.shutdown(),
                else => break,
            }
        }
    });
    Ok(())
}

/// Longest socket path macOS accepts (`sun_path` is 104 bytes with its terminator).
const MAX_SOCKET_PATH: usize = 103;

/// Runs the daemon until shut down.
pub async fn run(opts: DaemonOptions, mut control: Control) -> Result<(), DaemonError> {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let home = opts.home.clone();
    let sock = home.socket();
    let len = sock.as_os_str().len();
    if len > MAX_SOCKET_PATH {
        return Err(DaemonError::SocketPathTooLong { len });
    }
    home.ensure()?;
    home.check()?;
    let lock = DaemonLock::acquire(&home).map_err(|e| match e {
        LockError::AlreadyRunning { pid } => DaemonError::AlreadyRunning { pid },
        LockError::Io(source) => DaemonError::Io {
            what: "taking the daemon lock",
            source,
        },
    })?;
    lock.remove_stale_socket(&home)
        .map_err(|source| DaemonError::Io {
            what: "removing an old socket",
            source,
        })?;
    let writer =
        LogWriter::open(&home.logs_dir(), 5, 5 << 20, LogLevel::Info).map_err(|source| {
            DaemonError::Io {
                what: "opening the log",
                source,
            }
        })?;
    let logger = Logger::start(writer);
    logger.log(
        LogLevel::Info,
        LogEvent::DaemonStarted {
            version: utter_core::VERSION,
            build: utter_core::BUILD_ID,
        },
    );

    // Serve first, in `starting`, so health answers while settings and clients load.
    // History prunes and saves nothing until the settings are known.
    let spawn_lock = Arc::new(Mutex::new(()));
    let changed = Arc::new(tokio::sync::Notify::new());
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let supervisor = Arc::new(Supervisor::new(SupervisorConfig {
        spawn: opts.worker.clone(),
        model: None,
        load_limit: opts.load_limit,
        crash_window: Duration::from_secs(60),
        crash_limit: 3,
        crash_cooldown: opts.crash_cooldown,
        events: Some(events_tx),
        spawn_lock: Some(spawn_lock.clone()),
        changed: Some(changed.clone()),
        sandbox: opts.sandbox.clone(),
        live_step_limit: crate::supervisor::LIVE_STEP_LIMIT,
        presence: opts.presence.clone(),
    }));
    let keep_warm = Arc::new(AtomicBool::new(false));
    tokio::spawn(pump_events(
        events_rx,
        logger.clone(),
        supervisor.clone(),
        keep_warm.clone(),
    ));
    let history = History::start_waiting(home.history_dir(), logger.clone());
    let pools = Pools::new(
        Config::default().max_connections as usize,
        opts.server.silent_drop_after,
    );
    let app = Arc::new(App {
        supervisor: supervisor.clone(),
        tokens: ArcSwap::from_pointee(TokenTable::default()),
        state: ArcSwap::from_pointee(DaemonState {
            phase: Phase::Starting,
            settings_problem: None,
            model_problem: None,
            home_unsafe: false,
        }),
        settings: ArcSwap::from_pointee(ApiSettings::default()),
        pools: pools.clone(),
        history,
        logger: logger.clone(),
        speed: Arc::new(crate::speed::Active::default()),
        checking: Default::default(),
        bad: crate::badjobs::BadJobs::default(),
        draining: std::sync::atomic::AtomicBool::new(false),
        last_jobs: Default::default(),
        dictating: std::sync::atomic::AtomicBool::new(false),
        requests: Default::default(),
    });
    tokio::spawn({
        let (supervisor, logger) = (supervisor.clone(), logger.clone());
        let mut requests = control.stop_job;
        async move {
            while requests.recv().await.is_some() {
                logger.log(LogLevel::Info, LogEvent::JobStopRequested);
                supervisor.stop_job();
            }
        }
    });
    tokio::spawn(watch_for_notifications(
        app.clone(),
        opts.notifier.clone(),
        opts.notify_every,
        spawn_lock.clone(),
    ));
    let (memory_stop, memory_stopped) = watch::channel(false);
    tokio::spawn(watch_memory(app.clone(), opts.memory_poll, memory_stopped));
    let listener = {
        // No worker may inherit the listener before its close-on-exec flag is set.
        let _no_spawn = spawn_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::server::bind(&sock)
    }
    .map_err(|source| DaemonError::Io {
        what: "creating the socket",
        source,
    })?;
    if let Some(status) = control.status.take() {
        // Spawned, so serving does not wait for the history scan.
        tokio::spawn(feed_status(
            app.clone(),
            changed.clone(),
            status,
            home.history_dir(),
        ));
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    if let Some((requests, live)) = control.dictation.take() {
        tokio::spawn(crate::dictation::serve_live(
            app.clone(),
            live,
            stop_rx.clone(),
        ));
        tokio::spawn(crate::dictation::serve(
            app.clone(),
            requests,
            stop_rx.clone(),
            opts.engine.to_owned(),
        ));
    }
    tokio::spawn(crate::server::serve(
        listener,
        opts.server.clone(),
        pools.clone(),
        crate::api::handler(app.clone()),
        Some(logger.clone()),
        spawn_lock,
        stop_rx,
    ));

    let mut daemon = Daemon {
        opts: opts.clone(),
        app: app.clone(),
        changed,
        store: ClientStore::new(&home),
        applied: None,
        model_seen: None,
        model_refused: None,
        warm_pending: false,
        keep_warm,
        self_test_tried: Arc::new(Mutex::new(None)),
        self_test_stopped: Arc::new(Mutex::new(None)),
    };
    let mut watcher = daemon
        .reload(Watcher::new(home.clone(), opts.settle), true)
        .await;
    daemon.set_phase(Phase::Running);

    let mut tick = tokio::time::interval(opts.poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let forced;
        tokio::select! {
            Some(()) = control.shutdown.recv() => break,
            Some(()) = control.reload.recv() => forced = true,
            _ = tick.tick() => forced = false,
        }
        // A model change waits for the running job, which with live words is a whole
        // recording: stopping does not wait for that.
        watcher = tokio::select! {
            Some(()) = control.shutdown.recv() => break,
            watcher = daemon.reload(watcher, forced) => watcher,
        };
    }

    // Shutdown: no new connections, then the running job gets its grace.
    daemon.set_phase(Phase::Stopping);
    // Requests waiting for their turn are answered 503 now; nothing new starts.
    supervisor.queue().shut();
    // Requests that arrived together with the first (two Quit clicks, Quit and
    // `utter stop`) are the same request; only a later one ends the job at once.
    while control.shutdown.try_recv().is_ok() {}
    logger.log(LogLevel::Info, LogEvent::DaemonStopping);
    let _ = stop_tx.send(true);
    let _ = memory_stop.send(true);
    let _ = std::fs::remove_file(&sock);
    let deadline = tokio::time::Instant::now() + opts.shutdown_grace;
    // App requests (uploads, and a running job) get the grace. A warm-up or the
    // self-test is not waited for, nor a dictation: it is dropped (nothing typed after
    // Quit).
    let requests = || app.requests.load(std::sync::atomic::Ordering::SeqCst) > 0;
    while requests() {
        tokio::select! {
            Some(()) = control.shutdown.recv() => break,
            () = tokio::time::sleep_until(deadline) => break,
            () = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
    supervisor.abort().await;
    // Let a handler whose job was just ended write its 503.
    let answered = tokio::time::Instant::now() + Duration::from_secs(1);
    while requests() && tokio::time::Instant::now() < answered {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The last recording may still be on its way to disk.
    let flushing = app.clone();
    blocking(move || {
        flushing.history.flush();
        flushing.logger.flush();
    })
    .await;
    drop(lock);
    Ok(())
}

/// Sends the menu bar app the daemon's state now and on every change, until `Stopping`
/// has been sent. Woken by the supervisor's snapshot and the daemon's own state.
async fn feed_status(
    app: Arc<App>,
    changed: Arc<tokio::sync::Notify>,
    status: watch::Sender<Option<AppStatus>>,
    history_dir: std::path::PathBuf,
) {
    let history_changed = Arc::new(tokio::sync::Notify::new());
    app.history.on_change(history_changed.clone());
    let read_has_last = move || {
        let dir = history_dir.clone();
        blocking(move || crate::history::last_dictation_text(&dir).is_ok_and(|t| t.is_some()))
    };
    let mut has_last = read_has_last().await;
    loop {
        let snap = app.supervisor.snapshot();
        let phase = phase_of(&app.state.load(), &snap);
        let stopping = phase == DaemonPhase::Stopping;
        let next = AppStatus {
            phase,
            has_last,
            loaded: snap.loaded,
            warming: snap.warming,
            checking: app.checking.now().map(|check| check.first),
            sandbox_on: snap.sandbox_on,
            dictation: app.settings.load().dictation,
            idle_unload_minutes: app.settings.load().idle_unload_minutes,
        };
        status.send_if_modified(|now| {
            let differs = now.as_ref() != Some(&next);
            if differs {
                *now = Some(next);
            }
            differs
        });
        if stopping {
            return;
        }
        tokio::select! {
            () = changed.notified() => {}
            () = history_changed.notified() => has_last = read_has_last().await,
        }
    }
}

/// Runs blocking file work off the async runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// The parts of a file's metadata that show it changed (links are not followed).
type Signature = Option<(i64, i64, u64, u64, u32)>;

/// The files the daemon may load now.
#[derive(Default)]
struct Files {
    /// The speech model's file, when it is listed, meant for this engine and verified.
    path: Option<std::path::PathBuf>,
    /// Its signature (`None` when not loadable).
    sig: Signature,
    /// The silence detector's file, when verified.
    vad_path: Option<std::path::PathBuf>,
    /// Its signature (`None` when not verified).
    vad_sig: Signature,
    /// The verified signatures the engine checks the files against when it opens them.
    model_check: Option<FileCheck>,
    vad_check: Option<FileCheck>,
    /// The model is made for the processor.
    on_cpu: bool,
    /// Why the chosen model cannot load: a fixed name for the log, and health's
    /// `detail`.
    problem: Option<(&'static str, String)>,
}

/// Checks the chosen model and the silence detector against the model list and
/// `utter models download`'s records (spec 17d, M5-b). An unverified silence detector
/// only means untrimmed jobs, unless the model does not work without it.
fn check_files(home: &UtterHome, list: &[Entry], engine: &str, wanted: Option<&ModelId>) -> Files {
    let mut files = Files::default();
    let Some(id) = wanted else { return files };
    let id = id.as_str();
    let Some(entry) = list.iter().find(|e| e.kind == Kind::Speech && e.id == id) else {
        files.problem = Some((
            "not_listed",
            format!("'{id}' is not a model utter knows; run `utter models list`"),
        ));
        return files;
    };
    if !entry.engines.contains(&engine) {
        files.problem = Some((
            "other_engine",
            format!(
                "'{id}' needs another version of utter; choose another with `utter models use`"
            ),
        ));
        return files;
    }
    files.on_cpu = entry.on_cpu;
    let silence = utter_core::models::silence_for(list, entry)
        .filter(|e| e.engines.contains(&engine))
        .and_then(|e| Some((home.models_dir().join(e.file), download::record(home, e)?)));
    if let Some((path, record)) = silence {
        files.vad_sig = signature(&path);
        if files.vad_sig.is_some() {
            files.vad_path = Some(path);
            files.vad_check = Some(FileCheck::of(&record));
        }
    }
    let path = home.models_dir().join(entry.file);
    if path.symlink_metadata().is_err() {
        files.problem = Some((
            "missing",
            format!("the model file is missing; run `utter models download {id}`"),
        ));
        return files;
    }
    let Some(record) = download::record(home, entry) else {
        files.problem = Some((
            "not_verified",
            format!("the model file was changed or not checked; run `utter models download {id}`"),
        ));
        return files;
    };
    if entry.needs_silence && files.vad_path.is_none() {
        files.problem = Some((
            "silence_missing",
            format!("the silence detector of '{id}' is missing; run `utter models download {id}`"),
        ));
        return files;
    }
    files.sig = signature(&path);
    if files.sig.is_some() {
        files.path = Some(path);
        files.model_check = Some(FileCheck::of(&record));
    }
    files
}

fn signature(path: &std::path::Path) -> Signature {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|m| (m.mtime(), m.mtime_nsec(), m.size(), m.ino(), m.mode()))
}

/// Every entry of a folder with its signature, so a file rewritten in place (which does
/// not change the folder itself) is noticed too.
type FolderSignature = Option<Vec<(std::ffi::OsString, Signature)>>;

fn folder_signature(dir: &std::path::Path) -> FolderSignature {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| (e.file_name(), signature(&e.path())))
        .collect();
    entries.sort();
    Some(entries)
}

/// Watches the settings file and the clients folder.
struct Watcher {
    home: UtterHome,
    settle: Duration,
    /// Whether the last settings read had content (an emptied file is then an error).
    had_content: bool,
    settings_sig: Signature,
    clients_sig: FolderSignature,
}

impl Watcher {
    fn new(home: UtterHome, settle: Duration) -> Watcher {
        Watcher {
            home,
            settle,
            had_content: false,
            settings_sig: None,
            clients_sig: None,
        }
    }

    /// Reads the settings once they are stable: two reads `settle` apart must match, so a
    /// file caught half-saved is not acted on.
    fn read_settings(&mut self) -> Result<Config, ConfigError> {
        let path = self.home.config_file();
        // Taken before reading: an edit landing after the last read is seen next poll.
        let before = signature(&path);
        let mut text = read_settings_text(&path)?;
        for _ in 0..5 {
            std::thread::sleep(self.settle);
            let again = read_settings_text(&path)?;
            if again == text {
                break;
            }
            text = again;
        }
        self.settings_sig = before;
        let empty = text.as_deref().is_none_or(|t| t.trim().is_empty());
        if empty {
            if self.had_content {
                return Err(ConfigError {
                    line: None,
                    key: None,
                    message: "the file was emptied or removed".into(),
                    kind: ConfigProblem::Emptied,
                });
            }
            return Ok(Config::default());
        }
        let parsed = parse_config(text.as_deref().unwrap_or_default());
        if parsed.is_ok() {
            self.had_content = true;
        }
        parsed
    }

    /// Whether the settings file or the clients folder changed since last looked at.
    fn changed(&mut self) -> (bool, bool) {
        let settings = signature(&self.home.config_file()) != self.settings_sig;
        let clients_now = folder_signature(&self.home.clients_dir());
        let clients = clients_now != self.clients_sig;
        self.clients_sig = clients_now;
        (settings, clients)
    }
}

/// Reads the settings file: a regular file, not followed through a link, at most 64 KiB.
/// `None` when there is no file.
fn read_settings_text(path: &std::path::Path) -> Result<Option<String>, ConfigError> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let unreadable = || ConfigError {
        line: None,
        key: None,
        message: "cannot read the file".into(),
        kind: ConfigProblem::Unreadable,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path);
    let file = match file {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unreadable()),
    };
    if !file.metadata().map(|m| m.is_file()).unwrap_or(false) {
        return Err(unreadable());
    }
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(unreadable());
    }
    String::from_utf8(bytes).map(Some).map_err(|_| ConfigError {
        line: None,
        key: None,
        message: "not UTF-8".into(),
        kind: ConfigProblem::Syntax,
    })
}

struct Daemon {
    opts: DaemonOptions,
    app: Arc<App>,
    store: ClientStore,
    /// The settings in force.
    applied: Option<Config>,
    /// The active model, its file's signature and the silence detector's, as last
    /// given to the supervisor.
    model_seen: Option<(Option<ModelId>, Signature, Signature)>,
    /// The last reason the chosen model was refused, logged once per change.
    model_refused: Option<&'static str>,
    /// The model should be loaded ahead of requests once it is set (unload turned off).
    warm_pending: bool,
    /// Unload is off: a worker ended by a cancel or a time-out is started again.
    keep_warm: Arc<AtomicBool>,
    /// The build and model file the self-test last started for (running or done), so it
    /// runs once each; cleared by `utter reload`, or when it could not start.
    self_test_tried: Arc<Mutex<Option<String>>>,
    /// The same, once that self-test was stopped: dictation does not wait for the next
    /// one.
    self_test_stopped: Arc<Mutex<Option<String>>>,
    /// Wakes the menu bar's status feed.
    changed: Arc<tokio::sync::Notify>,
}

impl Daemon {
    fn set_state(&self, change: impl FnOnce(&mut DaemonState)) {
        let mut next = DaemonState::clone(&self.app.state.load());
        change(&mut next);
        self.app.state.store(Arc::new(next));
        self.changed.notify_one();
    }

    fn set_phase(&self, phase: Phase) {
        self.set_state(|s| s.phase = phase);
    }

    fn settings_invalid(&self, e: &ConfigError) {
        self.app
            .logger
            .log(LogLevel::Warn, LogEvent::ConfigInvalid { line: e.line });
        let detail = e.detail();
        self.set_state(|s| s.settings_problem = Some(detail));
    }

    /// Puts valid settings in force.
    fn apply(&mut self, c: &Config) {
        let previous = self.applied.replace(c.clone());
        self.app.settings.store(Arc::new(ApiSettings {
            trim_silence: c.trim_silence,
            use_hints: c.use_hints,
            memory: crate::memory::Limits {
                target: u64::from(c.memory_target_mb) << 20,
                limit: u64::from(c.memory_limit_mb) << 20,
                unload_off: c.idle_unload_minutes == 0,
            },
            keep_recordings: c.keep_recordings,
            job_floor: self.opts.job_floor,
            body_window: self.opts.body_window,
            limit_cap: self.opts.limit_cap,
            notifications: c.notifications,
            dictation: crate::app_status::DictationSettings {
                on: c.dictation,
                key: c.dictation_key,
                mode: c.dictation_mode,
                live: c.dictation_live,
                control_undoes: c.dictation_control_undoes,
                sounds: c.sounds,
                output: c.dictation_output,
                indicator: c.dictation_indicator,
                capturable: c.indicator_in_screen_capture,
                message_for: std::time::Duration::from_secs(u64::from(c.indicator_message_seconds)),
            },
            idle_unload_minutes: c.idle_unload_minutes,
            waits: c
                .clients
                .iter()
                .map(|(name, client)| {
                    (
                        name.clone(),
                        std::time::Duration::from_secs(u64::from(client.wait_seconds)),
                    )
                })
                .collect(),
            ..ApiSettings::default()
        }));
        self.app.supervisor.queue().set_max(c.max_queued as usize);
        self.app.logger.set_level(c.log_level);
        self.app
            .logger
            .set_limits(c.log_max_files, u64::from(c.log_max_size_mb) << 20);
        self.app.history.set_keep(c.keep_recordings);

        if previous.is_some() {
            self.app
                .logger
                .log(LogLevel::Info, LogEvent::ConfigReloaded);
        }
        self.app.pools.set_arriving(c.max_connections as usize);
        self.app.supervisor.set_sandbox(c.worker_sandbox);
        if previous
            .as_ref()
            .is_some_and(|p| p.worker_sandbox != c.worker_sandbox)
            && c.idle_unload_minutes == 0
        {
            // The worker was stopped for the change; load the model again now.
            self.warm_pending = true;
        }
        self.app.supervisor.set_idle_unload(
            (c.idle_unload_minutes > 0).then(|| self.opts.idle_minute * c.idle_unload_minutes),
            c.idle_unload_active_percent,
        );
        self.set_state(|s| s.settings_problem = None);
        self.keep_warm
            .store(c.idle_unload_minutes == 0, Ordering::Relaxed);
        let unload_turned_off = c.idle_unload_minutes == 0
            && previous.as_ref().is_none_or(|p| p.idle_unload_minutes != 0);
        if unload_turned_off {
            // Warmed in `sync_model`, once the supervisor has the model.
            self.warm_pending = true;
        }
    }

    /// Gives the supervisor the model in force, when it or its file changed.
    async fn sync_model(&mut self) {
        let wanted = self.applied.as_ref().and_then(|c| c.model.clone());
        let files = {
            let home = self.opts.home.clone();
            let list = self.opts.models.clone();
            let engine = self.opts.engine;
            let wanted = wanted.clone();
            blocking(move || check_files(&home, &list, engine, wanted.as_ref())).await
        };
        let Files {
            path,
            sig,
            vad_path,
            vad_sig,
            model_check,
            vad_check,
            on_cpu,
            problem,
        } = files;
        let unusable = problem.is_some();
        let reason = problem.as_ref().map(|(name, _)| *name);
        if reason != self.model_refused {
            self.model_refused = reason;
            if let Some(reason) = reason {
                self.app
                    .logger
                    .log(LogLevel::Warn, LogEvent::ModelRefused { reason });
            }
        }
        self.set_state(|s| s.model_problem = problem.map(|(_, detail)| detail));
        let now = (wanted.clone(), sig, vad_sig);
        let changed = self.model_seen.as_ref() != Some(&now);
        let model_changed = self
            .model_seen
            .as_ref()
            .is_none_or(|(w, s, _)| (w, s) != (&now.0, &now.1));
        if changed {
            self.model_seen = Some(now);
            let file = wanted
                .as_ref()
                .map(|id| crate::speed::path(&self.opts.home, id));
            let record = {
                let file = file.clone();
                blocking(move || file.as_deref().map(crate::speed::load).unwrap_or_default()).await
            };
            self.app.speed.set(file, record);
            let spec = match (wanted.clone(), path) {
                (Some(model_id), Some(model_path)) => Some(LoadSpec {
                    model_id,
                    model_path,
                    vad_path,
                    model_check,
                    vad_check,
                    on_cpu,
                }),
                _ => None,
            };
            if model_changed {
                // The change would wait for the self-test of the model that goes.
                self.app.supervisor.queue().want_slot();
            }
            self.app.supervisor.change_model(spec).await;
            if model_changed {
                // A new model file is tested afresh, even if the old one failed.
                *lock(&self.self_test_tried) = None;
                *lock(&self.self_test_stopped) = None;
                if self.app.supervisor.snapshot().state
                    == crate::health::State::Error(crate::health::ErrorReason::SelfTestFailed)
                {
                    self.app.supervisor.retry_load().await;
                }
            }
        }
        // It loads the model, too.
        let testing = match (self.opts.selftest.clone(), sig) {
            (Some(clips), Some(sig)) => self.maybe_self_test(clips, sig),
            _ => false,
        };
        let unload_off = self
            .applied
            .as_ref()
            .is_some_and(|c| c.idle_unload_minutes == 0);
        if (changed || self.warm_pending) && unload_off && wanted.is_some() && !unusable && !testing
        {
            let supervisor = self.app.supervisor.clone();
            tokio::spawn(async move {
                let _ = supervisor.warm().await;
            });
        }
        self.warm_pending = false;
    }

    /// Starts the self-test if this build has not passed it on this model file, and it
    /// has not been tried yet; `true` if so.
    fn maybe_self_test(&mut self, clips: Arc<Clips>, sig: (i64, i64, u64, u64, u32)) -> bool {
        let (mtime, nsec, size, ino, _) = sig;
        let model_file = format!("{size}-{mtime}.{nsec}-{ino}");
        let (file, record) = self.app.speed.current();
        let Some(file) = file else {
            return false;
        };
        let now = self.app.supervisor.snapshot();
        if !record.needs_self_test(utter_core::BUILD_ID, &model_file)
            || now.state != crate::health::State::Ready
            // At a later poll, when the model is free.
            || now.busy
            || now.warming
        {
            return false;
        }
        let key = format!("{}|{model_file}", utter_core::BUILD_ID);
        {
            let mut tried = lock(&self.self_test_tried);
            if tried.as_deref() == Some(key.as_str()) {
                return false;
            }
            *tried = Some(key.clone());
        }
        let stopped = lock(&self.self_test_stopped).as_deref() == Some(key.as_str());
        let shown = Shown::new(
            self.app.clone(),
            self.changed.clone(),
            !stopped && !record.has_passed(&model_file),
        );
        tokio::spawn(run_self_test(
            self.app.clone(),
            clips,
            file,
            model_file,
            Tries {
                key,
                tried: self.self_test_tried.clone(),
                stopped: self.self_test_stopped.clone(),
                retry: self.opts.self_test_retry,
            },
            shown,
        ));
        true
    }

    /// Reloads what changed (or everything, when asked by a signal).
    async fn reload(&mut self, watcher: Watcher, forced: bool) -> Watcher {
        let store = self.store.clone();
        let home = self.opts.home.clone();
        let (watcher, settings, clients, home_ok) = blocking(move || {
            let mut watcher = watcher;
            let (settings_changed, clients_changed) = watcher.changed();
            let settings = (forced || settings_changed).then(|| watcher.read_settings());
            let clients = (forced || clients_changed).then(|| store.load_all());
            if matches!(clients, Some(Err(_))) {
                // Try again next poll.
                watcher.clients_sig = None;
            }
            let home_ok = home.check().is_ok();
            (watcher, settings, clients, home_ok)
        })
        .await;
        if forced {
            *lock(&self.self_test_tried) = None;
            self.app.supervisor.retry_load().await;
            // With unloading off, `sync_model` loads it again at once.
            self.warm_pending = true;
        }
        match settings {
            Some(Ok(config)) => {
                if self.applied.as_ref() != Some(&config)
                    || self.app.state.load().settings_problem.is_some()
                {
                    self.apply(&config);
                }
            }
            Some(Err(e)) => self.settings_invalid(&e),
            None => {}
        }
        match clients {
            Some(Ok(table)) => {
                self.app.logger.log(
                    LogLevel::Info,
                    LogEvent::ClientsLoaded {
                        count: table.len(),
                        skipped: table.skipped().len(),
                    },
                );
                self.app.tokens.store(Arc::new(table));
            }
            // The old tokens stay: an empty table would lock every client out.
            Some(Err(_)) => self
                .app
                .logger
                .log(LogLevel::Warn, LogEvent::ClientsUnreadable),
            None => {}
        }
        self.set_state(|s| s.home_unsafe = !home_ok);
        self.sync_model().await;
        watcher
    }
}

/// Checks memory every `poll` while a job runs (8 times as rarely otherwise) and acts
/// on the policy in [`crate::memory`].
async fn watch_memory(app: Arc<App>, poll: Duration, mut stop: watch::Receiver<bool>) {
    use crate::memory::{Act, Policy, Reading, footprint, pressure};
    let mut policy = Policy::default();
    loop {
        let snap = app.supervisor.snapshot();
        let pid = snap.worker_pid;
        let loaded = snap.loaded;
        let graphics = app.supervisor.memory().graphics();
        let model = app.supervisor.memory().model();
        let reading = blocking(move || Reading {
            pressure: pressure(),
            worker: pid.and_then(|p| footprint(p).map(|f| (p, f))),
            graphics,
            model,
            loaded,
            at: std::time::Instant::now(),
        })
        .await;
        let limits = app.settings.load().memory;
        for act in policy.step(&reading, &limits) {
            match act {
                Act::EndWorker(pid) => app.supervisor.end_worker(pid),
                Act::Unload => app.supervisor.request_unload(),
                Act::Warm => {
                    let supervisor = app.supervisor.clone();
                    tokio::spawn(async move {
                        let _ = supervisor.warm().await;
                    });
                }
                Act::Log(event) => {
                    let level = match event {
                        LogEvent::PressureChanged { level: "critical" }
                        | LogEvent::MemoryOverLimit { .. } => LogLevel::Warn,
                        _ => LogLevel::Info,
                    };
                    app.logger.log(level, event);
                }
            }
        }
        let wait = if snap.busy || snap.warming || snap.state == crate::health::State::Loading {
            poll
        } else {
            poll * 8
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = stop.changed() => return,
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The self-test as others see it, until dropped.
struct Shown {
    check: crate::selftest::Check,
    app: Arc<App>,
    changed: Arc<tokio::sync::Notify>,
}

impl Shown {
    fn new(app: Arc<App>, changed: Arc<tokio::sync::Notify>, first: bool) -> Shown {
        let check = app.checking.begin(first);
        changed.notify_one();
        Shown {
            check,
            app,
            changed,
        }
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.app.checking.end(self.check);
        self.changed.notify_one();
    }
}

/// When a self-test may run again.
struct Tries {
    /// The build and model file it is for.
    key: String,
    tried: Arc<Mutex<Option<String>>>,
    stopped: Arc<Mutex<Option<String>>>,
    retry: Duration,
}

impl Tries {
    /// At the next poll, unless another model or file took over.
    fn again(&self) {
        let mut tried = lock(&self.tried);
        if tried.as_deref() == Some(self.key.as_str()) {
            *tried = None;
        }
    }

    /// The same after `retry`: it was stopped.
    fn later(self) {
        *lock(&self.stopped) = Some(self.key.clone());
        tokio::spawn(async move {
            tokio::time::sleep(self.retry).await;
            self.again();
        });
    }
}

/// Runs the self-test and acts on it (M4-b): wrong text is `error`; a pass is saved so it
/// does not run again for this build and file. So is a slow one, without its speed
/// (planning stays on the current numbers): another run could be just as slow. A test
/// that was stopped runs again later.
async fn run_self_test(
    app: Arc<App>,
    clips: Arc<Clips>,
    file: std::path::PathBuf,
    model_file: String,
    tries: Tries,
    _shown: Shown,
) {
    let done = |result: &'static str, rate: Option<f64>| {
        app.logger.log(
            if matches!(result, "passed" | "gave_way") {
                LogLevel::Info
            } else {
                LogLevel::Warn
            },
            LogEvent::SelfTestDone {
                result,
                ms_per_s: rate.map(|r| (r * 1000.0).round() as u64),
            },
        );
    };
    let jobs = match crate::selftest::jobs(&clips) {
        Ok(jobs) => jobs,
        Err(_) => return done("bad_clip", None),
    };
    match app.supervisor.self_test(jobs).await {
        Ok(None) => {
            done("gave_way", None);
            tries.later();
        }
        Ok(Some(results)) => match crate::selftest::judge(&clips, &results) {
            Verdict::Passed { long_rate, slow } => {
                let before = app.speed.current().1.self_test;
                let measured = before
                    .filter(|t| t.model_file == model_file)
                    .and_then(|t| t.long_rate);
                let saved = app.speed.set_self_test(
                    &file,
                    crate::speed::SelfTestRecord {
                        build: utter_core::BUILD_ID.to_owned(),
                        model_file,
                        long_rate: if slow { measured } else { Some(long_rate) },
                    },
                );
                if saved {
                    let speed = app.speed.clone();
                    let _ = tokio::task::spawn_blocking(move || speed.save()).await;
                }
                done(if slow { "slow" } else { "passed" }, Some(long_rate));
            }
            Verdict::WrongText { .. } => {
                // Logged first: whoever sees `error` finds the reason in the log.
                done("wrong_text", None);
                app.supervisor.fail_self_test().await;
            }
        },
        // Something else was using the model: try again at the next poll.
        Err(JobError::Busy { .. } | JobError::NotReady(NotReadyWhy::Loading)) => {
            tries.again();
        }
        // Stopped from the command line, which also freed the model's memory: not an
        // error, and not again at once.
        Err(JobError::Failed(FailCause::Stopped)) => {
            done("stopped", None);
            tries.later();
        }
        // A very busy Mac.
        Err(JobError::Timeout) => {
            done("timeout", None);
            tries.later();
        }
        Err(_) => done("error", None),
    }
}

/// Shows a notification when utter enters `error` (see [`crate::notify::Gate`]). Runs
/// until the process ends; reads health only, so it never waits on a job.
async fn watch_for_notifications(
    app: Arc<App>,
    notifier: crate::notify::Notifier,
    every: Duration,
    spawn_lock: Arc<Mutex<()>>,
) {
    if matches!(notifier, crate::notify::Notifier::Off) {
        return;
    }
    let mut gate = crate::notify::Gate::new(crate::notify::QUIET_FOR);
    loop {
        tokio::time::sleep(every).await;
        // Starting and stopping show as `error` in health, but are not problems.
        if app.state.load().phase != Phase::Running {
            continue;
        }
        let health = crate::api::health(&app);
        let enabled = app.settings.load().notifications;
        let text = gate.observe(
            health["state"].as_str().unwrap_or(""),
            health["detail"].as_str(),
            enabled,
            std::time::Instant::now(),
        );
        if let Some(text) = text {
            let (notifier, lock) = (notifier.clone(), spawn_lock.clone());
            tokio::task::spawn_blocking(move || notifier.show(&text, Some(&lock)));
        }
    }
}

/// Writes the supervisor's events to the log, and loads the model again after a cancel
/// or a time-out ended its worker while unloading is off.
async fn pump_events(
    mut events: mpsc::UnboundedReceiver<Event>,
    logger: Logger,
    supervisor: Arc<Supervisor>,
    keep_warm: Arc<AtomicBool>,
) {
    while let Some(event) = events.recv().await {
        if let Event::WorkerExited {
            cause: ExitCause::Cancelled | ExitCause::Timeout,
            ..
        } = event
            && keep_warm.load(Ordering::Relaxed)
        {
            let supervisor = supervisor.clone();
            tokio::spawn(async move {
                let _ = supervisor.warm().await;
            });
        }
        let (level, line) = match event {
            Event::WorkerStarted { pid } => (
                LogLevel::Debug,
                LogEvent::WorkerStarted {
                    pid: pid.unwrap_or(0),
                },
            ),
            Event::Loaded { load_ms, sandboxed } => {
                (LogLevel::Info, LogEvent::ModelLoaded { load_ms, sandboxed })
            }
            Event::JobDone { .. } => continue,
            Event::WorkerExited { cause, status } => (
                LogLevel::Info,
                LogEvent::WorkerExited {
                    cause: exit_name(cause),
                    code: status.and_then(|s| s.code),
                    signal: status.and_then(|s| s.signal),
                },
            ),
            Event::EnteredError(reason) => (
                LogLevel::Error,
                LogEvent::EnteredError {
                    reason: reason_name(reason),
                },
            ),
            Event::LeftError => (LogLevel::Info, LogEvent::LeftError),
            Event::UnloadExtended { after_ms } => {
                (LogLevel::Info, LogEvent::ModelUnloadExtended { after_ms })
            }
            Event::SandboxChecked { result, first } => (
                if result == "passed" {
                    LogLevel::Info
                } else {
                    LogLevel::Warn
                },
                LogEvent::SandboxChecked { result, first },
            ),
            Event::SpawnFailed { kind } => (
                LogLevel::Error,
                LogEvent::SpawnFailed {
                    kind: crate::history::kind_name(kind),
                },
            ),
        };
        logger.log(level, line);
    }
}

fn exit_name(cause: ExitCause) -> &'static str {
    match cause {
        ExitCause::Crashed => "crashed",
        ExitCause::DiedIdle => "died_idle",
        ExitCause::Timeout => "timeout",
        ExitCause::Cancelled => "cancelled",
        ExitCause::Unloaded => "unloaded",
        ExitCause::LoadTimeout => "load_timeout",
        ExitCause::LoadFailed => "load_failed",
        ExitCause::Protocol => "protocol",
        ExitCause::MemoryLimit => "memory_limit",
        ExitCause::Stopped => "stopped",
    }
}

fn reason_name(reason: ErrorReason) -> &'static str {
    match reason {
        ErrorReason::NoModel => "no_model",
        ErrorReason::ModelLoadFailed => "model_load_failed",
        ErrorReason::CrashLoop => "crash_loop",
        ErrorReason::CrashLoopStuck => "crash_loop_stuck",
        ErrorReason::Updated => "updated",
        ErrorReason::MemoryLimit => "memory_limit",
        ErrorReason::SelfTestFailed => "self_test_failed",
        ErrorReason::Sandbox => "sandbox",
        ErrorReason::SandboxCpu => "sandbox_cpu",
    }
}
