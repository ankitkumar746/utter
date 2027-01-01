//! The contract's two endpoints: `GET /v1/health` and `POST /v1/transcribe`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Method, Request, Response};
use serde_json::{Value, json};
use utter_core::clients::{ClientName, TokenTable};
use utter_core::ids::{TranscriptionId, new_id};
use utter_core::limits::{MAX_AUDIO_MS, MAX_REQUEST_BYTES};
use utter_core::logfile::{ErrorCode, LogEvent, LogLevel};
use utter_core::options::parse_options;
use utter_core::types::{Gap, JobOptions, RequestOptions};
use utter_core::wav::{WavError, parse_wav_range};

use crate::health::State;
use crate::history::History;
use crate::limit::{estimate, job_limit};
use crate::logger::Logger;
use crate::pools::Pools;
use crate::server::{Conn, Handler, close_silently};
use crate::supervisor::{FailCause, Job, JobError, NotReadyWhy, Supervisor, retry_after};

/// Largest `options` part.
pub const MAX_OPTIONS_BYTES: u64 = 65_536;
/// Largest whole body: the audio part plus room for options and multipart framing.
pub const MAX_BODY_BYTES: u64 = MAX_REQUEST_BYTES + 262_144;

/// Where the daemon is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Reading settings and clients; health says `starting`.
    Starting,
    /// Serving.
    Running,
    /// Shutting down; health says `error` ("utter is stopping").
    Stopping,
}

/// The daemon's own reasons for not transcribing, on top of the supervisor's.
#[derive(Debug, Clone)]
pub struct DaemonState {
    /// Where the daemon is in its life.
    pub phase: Phase,
    /// The fixed `detail` text of a settings problem, if any.
    pub settings_problem: Option<String>,
    /// Why the chosen model cannot load (not listed, not for this engine, missing, or
    /// not verified), for health's `detail`.
    pub model_problem: Option<String>,
    /// utter's home folder was found with unsafe permissions.
    pub home_unsafe: bool,
}

/// Settings the API uses, replaced as a whole on reload.
#[derive(Debug, Clone)]
pub struct ApiSettings {
    /// Whether silence is trimmed (a request may override it).
    pub trim_silence: bool,
    /// Whether apps' vocabulary hints reach the model.
    pub use_hints: bool,
    /// The memory target, limit and unload setting.
    pub memory: crate::memory::Limits,
    /// How many recordings are kept.
    pub keep_recordings: u8,
    /// The job limit's floor (30 s).
    pub job_floor: Duration,
    /// Time for the whole upload (30 s).
    pub body_window: Duration,
    /// Assumed load time when the model is not in memory.
    pub load_estimate: Duration,
    /// Tests only: an upper bound on the job limit. `None` in production.
    pub limit_cap: Option<Duration>,
    /// Whether utter shows a notification when it enters `error`.
    pub notifications: bool,
    /// The menu bar app's dictation settings.
    pub dictation: crate::app_status::DictationSettings,
    /// `idle_unload_minutes`, for the menu.
    pub idle_unload_minutes: u32,
    /// Apps' wait limits set by the user, by app name; others wait [`DEFAULT_WAIT`].
    pub waits: std::collections::BTreeMap<String, Duration>,
}

/// How long an app's request waits for its turn unless the user set otherwise.
pub const DEFAULT_WAIT: Duration =
    Duration::from_secs(utter_core::config::DEFAULT_WAIT_SECONDS as u64);

impl ApiSettings {
    /// The longest `client`'s requests wait for their turn.
    pub fn wait_of(&self, client: &ClientName) -> Duration {
        self.waits
            .get(client.as_str())
            .copied()
            .unwrap_or(DEFAULT_WAIT)
    }
}

impl Default for ApiSettings {
    fn default() -> Self {
        ApiSettings {
            trim_silence: true,
            use_hints: false,
            memory: crate::memory::Limits::default(),
            keep_recordings: 3,
            job_floor: crate::limit::JOB_FLOOR,
            body_window: Duration::from_secs(30),
            load_estimate: crate::limit::DEFAULT_LOAD_ESTIMATE,
            limit_cap: None,
            notifications: true,
            dictation: crate::app_status::DictationSettings::default(),
            idle_unload_minutes: 5,
            waits: std::collections::BTreeMap::new(),
        }
    }
}

/// Everything a request needs.
#[derive(Debug)]
pub struct App {
    /// The worker supervisor.
    pub supervisor: Arc<Supervisor>,
    /// Client tokens, replaced on reload.
    pub tokens: ArcSwap<TokenTable>,
    /// The daemon's state.
    pub state: ArcSwap<DaemonState>,
    /// Settings, replaced on reload.
    pub settings: ArcSwap<ApiSettings>,
    /// The connection pools.
    pub pools: Pools,
    /// History.
    pub history: History,
    /// The log.
    pub logger: Logger,
    /// The learned speed of the active model.
    pub speed: Arc<crate::speed::Active>,
    /// The self-test going on.
    pub checking: crate::selftest::Checking,
    /// Recordings that keep failing.
    pub bad: crate::badjobs::BadJobs,
    /// A refused upload is being drained (one at a time).
    pub draining: std::sync::atomic::AtomicBool,
    /// Each client's last finished job.
    pub last_jobs: LastJobs,
    /// A dictation from the menu bar app is running (stopping drops it at once).
    pub dictating: std::sync::atomic::AtomicBool,
    /// App transcriptions admitted and not yet answered (uploading, waiting or running):
    /// shutdown gives these its grace, and waits for each to write its answer.
    pub requests: std::sync::atomic::AtomicUsize,
}

/// Counts one admitted request in [`App::requests`] until dropped.
struct InFlight<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> InFlight<'a> {
    fn new(count: &'a std::sync::atomic::AtomicUsize) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        InFlight(count)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The request handler for the server.
pub fn handler(app: Arc<App>) -> Handler {
    Arc::new(move |req, conn| {
        let app = app.clone();
        Box::pin(async move { route(&app, req, conn).await })
    })
}

type Resp = Response<Full<Bytes>>;

async fn route(app: &App, req: Request<Incoming>, conn: Arc<Conn>) -> Resp {
    let path = req.uri().path().to_owned();
    match (path.as_str(), req.method()) {
        ("/v1/health", &Method::GET) => respond(200, &health(app)),
        ("/v1/health", _) => method_not_allowed(app, "GET"),
        ("/v1/transcribe", &Method::POST) => transcribe(app, req, conn).await,
        ("/v1/transcribe", _) => method_not_allowed(app, "POST"),
        ("/v1/warm", &Method::POST) => warm(app, &req),
        ("/v1/warm", _) => method_not_allowed(app, "POST"),
        ("/v1/status", &Method::GET) => status(app, &req),
        ("/v1/status", _) => method_not_allowed(app, "GET"),
        _ => reject(app, 404, ErrorCode::NotFound, "no such endpoint"),
    }
}

/// Health as JSON.
pub fn health(app: &App) -> Value {
    let snap = app.supervisor.snapshot();
    let daemon = app.state.load();
    let (state, detail) = if daemon.phase == Phase::Starting {
        ("starting", None)
    } else if let Some(why) = daemon_reason(&daemon) {
        ("error", Some(why))
    } else {
        match snap.state {
            State::Loading => ("loading", None),
            // The self-test is about to take the model.
            State::Ready if app.checking.now().is_some() => ("loading", None),
            State::Ready => ("ready", None),
            State::Error(reason) => ("error", Some(reason.detail().to_owned())),
        }
    };
    let models = snap.model.as_ref().map_or_else(
        || json!([]),
        |m| {
            let mut model = json!({"id": m.as_str(), "loaded": snap.loaded});
            if let Some(info) = &snap.info {
                let languages: Vec<String> = info
                    .languages
                    .iter()
                    .map(|l| clean_lang(l))
                    .filter(|l| l != "und")
                    .collect();
                model["languages"] = json!(languages);
                model["hints"] = json!(info.supports_hints && app.settings.load().use_hints);
            }
            json!([model])
        },
    );
    let mut out = json!({
        "api": ["v1"],
        "version": utter_core::VERSION,
        "build": utter_core::BUILD_ID,
        "state": state,
        "models": models,
        "busy": snap.busy,
        "queued": app.supervisor.queue().queued(),
        "limits": {"max_audio_ms": MAX_AUDIO_MS, "max_bytes": MAX_REQUEST_BYTES},
    });
    if let Some(detail) = detail {
        out["detail"] = Value::String(detail);
    }
    out
}

/// Why the daemon itself cannot transcribe, in order of precedence.
fn daemon_reason(daemon: &DaemonState) -> Option<String> {
    match daemon.phase {
        Phase::Starting => return Some("utter is starting".into()),
        Phase::Stopping => return Some("utter is stopping".into()),
        Phase::Running => {}
    }
    if daemon.home_unsafe {
        return Some("utter's folder has unsafe permissions; run `utter doctor`".into());
    }
    if let Some(problem) = &daemon.settings_problem {
        return Some(problem.clone());
    }
    daemon.model_problem.clone()
}

/// The client named by the request's token, if it is valid.
fn authorize(app: &App, req: &Request<Incoming>) -> Option<ClientName> {
    bearer(req).and_then(|t| app.tokens.load().verify(t))
}

/// The 401 answer.
fn unauthorized(app: &App) -> Resp {
    let mut r = reject(
        app,
        401,
        ErrorCode::Unauthorized,
        "a valid client token is required",
    );
    r.headers_mut().insert(
        "www-authenticate",
        hyper::header::HeaderValue::from_static("Bearer"),
    );
    r
}

/// `POST /v1/warm`: starts loading the model so the next transcription does not wait
/// for it. 202 when a load was started (or is under way), 200 when already loaded.
fn warm(app: &App, req: &Request<Incoming>) -> Resp {
    if let Some(why) = daemon_reason(&app.state.load()) {
        return reject(app, 503, ErrorCode::NotReady, &why);
    }
    if authorize(app, req).is_none() {
        return unauthorized(app);
    }
    let snap = app.supervisor.snapshot();
    match snap.state {
        State::Error(reason) => return reject(app, 503, ErrorCode::NotReady, reason.detail()),
        State::Loading => return respond(202, &json!({"state": "loading"})),
        State::Ready if snap.warming => return respond(202, &json!({"state": "loading"})),
        State::Ready if snap.loaded || snap.busy => {
            return respond(200, &json!({"state": "ready"}));
        }
        State::Ready => {}
    }
    let supervisor = app.supervisor.clone();
    tokio::spawn(async move {
        let _ = supervisor.warm().await;
    });
    respond(202, &json!({"state": "loading"}))
}

/// The last finished job of each client.
#[derive(Debug, Default)]
pub struct LastJobs(std::sync::Mutex<std::collections::BTreeMap<ClientName, LastJob>>);

/// A finished job.
#[derive(Debug, Clone, Copy)]
struct LastJob {
    audio_ms: u64,
    /// From the request to its answer.
    ms: u64,
    at: std::time::Instant,
}

impl LastJobs {
    /// `client`'s job ended now.
    pub fn ended(&self, client: &ClientName, audio_ms: u64, ms: u64) {
        let at = std::time::Instant::now();
        self.lock()
            .insert(client.clone(), LastJob { audio_ms, ms, at });
    }

    /// An app sees its own last job only: how long someone dictated is not for other
    /// apps. The `utter` command sees the last one of all.
    fn shown_to(&self, client: &ClientName) -> Option<LastJob> {
        let jobs = self.lock();
        if client.is_command() {
            jobs.values().max_by_key(|job| job.at).copied()
        } else {
            jobs.get(client).copied()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::BTreeMap<ClientName, LastJob>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// `GET /v1/status`: live numbers for `utter status`.
fn status(app: &App, req: &Request<Incoming>) -> Resp {
    let Some(client) = authorize(app, req) else {
        return unauthorized(app);
    };
    let health = health(app);
    let snap = app.supervisor.snapshot();
    let settings = app.settings.load();
    let mb = |b: u64| b >> 20;
    let daemon = crate::memory::footprint(std::process::id());
    let worker = snap.worker_pid.and_then(crate::memory::footprint);
    let (_, record) = app.speed.current();
    let ms_per_s = |rate: f64| (rate * 1000.0).round() as u64;
    let model = health["models"]
        .as_array()
        .and_then(|m| m.first())
        .cloned()
        .unwrap_or(Value::Null);
    let mut model = model;
    if let (Some(info), true) = (&snap.info, model.is_object()) {
        model["backend"] = json!(info.backend);
    }
    let mut out = json!({
        "state": health["state"],
        "version": utter_core::VERSION,
        "build": utter_core::BUILD_ID,
        "model": model,
        "busy": health["busy"],
        "queued": health["queued"],
        "wait_ms": u64::try_from(settings.wait_of(&client).as_millis()).unwrap_or(u64::MAX),
        "sandbox": {
            "on": snap.sandbox_on,
            "check": snap.sandbox_check.as_str(),
        },
        "memory": {
            "daemon_mb": daemon.map(|f| mb(f.now)),
            "daemon_peak_mb": daemon.map(|f| mb(f.peak)),
            "worker_mb": worker.map(|f| mb(f.now)),
            "worker_peak_mb": worker.map(|f| mb(f.peak)),
            // The settings are on top of the model; these are the totals in force.
            "target_mb": mb(app.supervisor.memory().model().saturating_add(settings.memory.target)),
            "limit_mb": mb(app.supervisor.memory().model().saturating_add(settings.memory.limit)),
            "graphics_mb": mb(app.supervisor.memory().graphics()),
            "pressure": crate::memory::pressure().as_str(),
        },
        "speed": {
            "ms_per_s": ms_per_s(record.speed()),
            "samples": record.samples.len(),
            "self_test": record.self_test.as_ref().map(|t| json!({
                "ms_per_s": t.long_rate.map(ms_per_s),
                "build": t.build,
            })),
        },
        "checking": app.checking.now().map(|check| json!({
            "seconds": check.since.elapsed().as_secs(),
            "first": check.first,
        })),
        "limits": {
            "one_minute_clip_s": job_limit(60_000, record.speed(), settings.job_floor).as_secs(),
        },
        "last_job": app.last_jobs.shown_to(&client).map(|job| json!({
            "audio_ms": job.audio_ms,
            "ms": job.ms,
            "age_s": job.at.elapsed().as_secs(),
        })),
        "unload_in_s": snap.unload_at.map(|at| {
            at.saturating_duration_since(std::time::Instant::now()).as_secs()
        }),
        "trim_silence": settings.trim_silence,
        "use_hints": settings.use_hints,
    });
    if let Some(detail) = health.get("detail") {
        out["detail"] = detail.clone();
    }
    respond(200, &out)
}

async fn transcribe(app: &App, req: Request<Incoming>, conn: Arc<Conn>) -> Resp {
    let (client, ticket) = match admit(app, &req, &conn) {
        Ok(admitted) => admitted,
        Err(refusal) => {
            drain(app, req).await;
            return *refusal;
        }
    };
    let _in_flight = InFlight::new(&app.requests);
    // Checked again when its turn comes: the app may be revoked while it waits.
    let req_token = bearer(&req).map(str::to_owned);
    let settings = app.settings.load_full();
    let Some(boundary) = req
        .headers()
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|ct| multer::parse_boundary(ct).ok())
    else {
        return reject(app, 400, ErrorCode::BadAudio, NOT_MULTIPART);
    };
    let parts =
        match tokio::time::timeout(settings.body_window, read_parts(req.into_body(), boundary))
            .await
        {
            Err(_) => {
                return reject(
                    app,
                    400,
                    ErrorCode::BadAudio,
                    "the upload did not finish in time",
                );
            }
            Ok(Err(e)) => {
                let (status, code, message) = e.answer();
                return reject(app, status, code, message);
            }
            Ok(Ok(parts)) => parts,
        };
    // utter may have started stopping, or its settings gone bad, during the upload.
    if let Some(why) = daemon_reason(&app.state.load()) {
        return reject(app, 503, ErrorCode::NotReady, &why);
    }
    let Some(audio) = parts.audio else {
        return reject(
            app,
            400,
            ErrorCode::BadAudio,
            "the request has no audio part",
        );
    };
    let info = match parse_wav_range(&audio) {
        Ok(info) => info,
        Err(WavError::BadAudio(_)) if other_container(&audio) => {
            return reject(app, 415, ErrorCode::BadFormat, BAD_FORMAT);
        }
        Err(WavError::BadAudio(_)) => {
            return reject(
                app,
                400,
                ErrorCode::BadAudio,
                "the audio is not a valid WAV file",
            );
        }
        Err(WavError::BadFormat { .. }) => {
            return reject(app, 415, ErrorCode::BadFormat, BAD_FORMAT);
        }
    };
    if info.duration_ms > MAX_AUDIO_MS {
        return reject(app, 413, ErrorCode::TooLarge, TOO_LARGE);
    }
    let opts = match parts.options.as_deref().map(parse_options) {
        None => RequestOptions::default(),
        Some(Ok(opts)) => opts,
        Some(Err(e)) => return reject(app, 400, ErrorCode::BadOptions, &e.to_string()),
    };

    // One copy for the job and history; the upload buffer is freed here, not after the job.
    let audio: Arc<[u8]> = {
        let upload = audio;
        Arc::from(&upload[..])
    };
    let id = new_id();
    let trim_silence = opts.trim_silence.unwrap_or(settings.trim_silence);
    let speed = app.speed.speed();
    let mut limit = job_limit(info.duration_ms, speed, settings.job_floor);
    if let Some(cap) = settings.limit_cap {
        limit = limit.min(cap);
    }
    let loaded = app.supervisor.snapshot().loaded;
    let expected = estimate(
        info.duration_ms,
        speed,
        (!loaded).then_some(settings.load_estimate),
    );
    let job = Job {
        id: id.clone(),
        audio: audio.clone(),
        pcm: info.pcm.clone(),
        opts: JobOptions {
            lang: opts.lang.clone(),
            hints: if settings.use_hints {
                opts.hints.clone()
            } else {
                Vec::new()
            },
            trim_silence,
        },
        limit,
        estimate: Some(expected),
    };
    let mut gone = CancelLog {
        logger: Some(app.logger.clone()),
        client: client.clone(),
        id: id.clone(),
    };
    // `ms` runs from here: the wait, any load and the job, as one number (user).
    let started = Instant::now();
    let limit = settings.wait_of(&client);
    let wait = opts
        .wait_ms
        .map_or(limit, |ms| Duration::from_millis(ms).min(limit));
    let mut waited = Duration::ZERO;
    let fingerprint = crate::badjobs::fingerprint(&audio[info.pcm.clone()]);
    let result = if let Some(before) = app.bad.refuse(&fingerprint) {
        // Failed twice already: answered at once with the error it got (M4-c).
        drop(ticket);
        Err(before)
    } else {
        let turn = tokio::select! {
            turn = ticket.turn(expected, tokio::time::Instant::now() + wait) => turn,
            () = conn.hung_up() => {
                // Gone while waiting: its place and its recording are freed.
                return close_silently();
            }
        };
        waited = started.elapsed();
        // Revoked while it waited: refused like any request without a valid token. The
        // copy of the token is not kept past this check.
        let allowed = turn.is_ok() && still_allowed(app, req_token.as_deref(), &client);
        drop(req_token);
        match turn {
            Err(missed) => Err(app.supervisor.missed(missed)),
            Ok(_) if !allowed => {
                gone.logger = None;
                return unauthorized(app);
            }
            Ok(permit) => tokio::select! {
                result = app.supervisor.run_with(job, permit) => result,
                () = conn.hung_up() => {
                    // The client is gone; `gone` logs the cancellation when dropped.
                    return close_silently();
                }
            },
        }
    };
    if let Err(e) = &result {
        app.bad.failed(fingerprint, e);
    }
    gone.logger = None;
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match result {
        Ok(done) => {
            app.last_jobs.ended(&client, info.duration_ms, ms);
            let raw = utter_core::text::clean_text(&done.transcript.raw);
            let lang = clean_lang(&done.transcript.lang);
            let speech_ms = done.transcript.speech_ms;
            if app.speed.add_sample(done.compute_ms, speech_ms) {
                let speed = app.speed.clone();
                tokio::task::spawn_blocking(move || speed.save());
            }
            if trim_silence && speech_ms.is_none() {
                app.logger
                    .log(LogLevel::Warn, LogEvent::SilenceTrimUnavailable);
            }
            app.logger.log(
                LogLevel::Info,
                LogEvent::TranscribeDone {
                    client: client.clone(),
                    id: id.clone(),
                    audio_ms: info.duration_ms,
                    ms,
                    wait_ms: u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
                    load_ms: done.load_ms,
                    model: done.model.clone(),
                    peak_mb: app
                        .supervisor
                        .snapshot()
                        .worker_pid
                        .and_then(crate::memory::footprint)
                        .map(|f| f.peak >> 20),
                    pressure: crate::memory::pressure().as_str(),
                },
            );
            let reply = json!({
                "id": id.as_str(),
                "raw": raw,
                "text": raw,
                "model": done.model.as_str(),
                "lang": lang,
                "ms": ms,
                "audio_ms": info.duration_ms,
                "hints_used": done.transcript.hints_used,
                "trimmed": speech_ms.is_some(),
                "speech_ms": speech_ms,
                "incomplete": done.transcript.incomplete,
                "gaps": clean_gaps(done.transcript.gaps, info.duration_ms),
            });
            // Requests from apps are never kept: history holds only utter's own
            // dictations. `keep` is still accepted (contract v1) and has no effect.
            respond(200, &reply)
        }
        Err(e) => {
            let stopping = app.state.load().phase == Phase::Stopping;
            let (status, code, message, retry) = match e {
                JobError::Failed(_) if stopping => (
                    503,
                    ErrorCode::NotReady,
                    "utter is stopping".to_owned(),
                    None,
                ),
                _ => job_error(&e),
            };
            app.logger.log(
                LogLevel::Warn,
                LogEvent::TranscribeFailed { client, id, code },
            );
            let mut r = error_response(status, code, &message);
            if let Some(secs) = retry {
                r.headers_mut()
                    .insert(hyper::header::RETRY_AFTER, secs.into());
            }
            r
        }
    }
}

/// The checks made before reading the body: the client and a working slot, or the
/// refusal.
fn admit(
    app: &App,
    req: &Request<Incoming>,
    conn: &Conn,
) -> Result<(ClientName, crate::queue::Ticket), Box<Resp>> {
    if let Some(why) = daemon_reason(&app.state.load()) {
        return Err(Box::new(reject(app, 503, ErrorCode::NotReady, &why)));
    }
    let Some(client) = authorize(app, req) else {
        return Err(Box::new(unauthorized(app)));
    };
    let snap = app.supervisor.snapshot();
    match snap.state {
        State::Loading => return Err(Box::new(reject(app, 503, ErrorCode::NotReady, LOADING))),
        State::Error(reason) => {
            return Err(Box::new(reject(
                app,
                503,
                ErrorCode::NotReady,
                reason.detail(),
            )));
        }
        State::Ready => {}
    }
    if content_length(req).is_some_and(|n| n > MAX_BODY_BYTES) {
        return Err(Box::new(reject(app, 413, ErrorCode::TooLarge, TOO_LARGE)));
    }
    // Its place in line is taken before the upload, so uploads are bounded too.
    match app
        .supervisor
        .queue()
        .reserve(crate::queue::Who::App(client.clone()))
    {
        Ok(ticket) => {
            conn.admitted();
            Ok((client, ticket))
        }
        Err(crate::queue::Refused::Closed) => Err(Box::new(reject(
            app,
            503,
            ErrorCode::NotReady,
            "utter is stopping",
        ))),
        Err(crate::queue::Refused::AlreadyWaiting) => Err(Box::new(busy(
            app,
            retry_after(&snap),
            "this app already has a request in line; send the next one once it is answered",
        ))),
        Err(crate::queue::Refused::Full) => Err(Box::new(busy(
            app,
            retry_after(&snap),
            "too many requests are waiting for their turn",
        ))),
    }
}

/// Whether the token a request was admitted with is still valid (it may have been
/// revoked while the request waited).
fn still_allowed(app: &App, token: Option<&str>, client: &ClientName) -> bool {
    token.is_some_and(|t| app.tokens.load().verify(t).as_ref() == Some(client))
}

/// How long a refused upload is read and thrown away before the refusal is sent.
pub const DRAIN_WINDOW: Duration = Duration::from_secs(2);

/// Reads and throws away a refused request's body (at most its declared length, at most
/// [`DRAIN_WINDOW`], one request at a time), so a client that sends everything without
/// waiting can finish writing and read the refusal (Q1). Not for a client that sent
/// `Expect: 100-continue`: reading would invite the upload it never needs to send.
async fn drain(app: &App, req: Request<Incoming>) {
    let asks_first = req
        .headers()
        .get(hyper::header::EXPECT)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"100-continue"));
    let Some(len) = content_length(&req).filter(|n| *n > 0 && *n <= MAX_BODY_BYTES) else {
        return;
    };
    if asks_first {
        return;
    }
    let Some(_claim) = Claim::take(&app.draining) else {
        return;
    };
    let mut body = req.into_body();
    let mut read = 0u64;
    let window = tokio::time::sleep(DRAIN_WINDOW);
    tokio::pin!(window);
    while read < len {
        tokio::select! {
            frame = body.frame() => match frame {
                Some(Ok(frame)) => {
                    read += frame.data_ref().map_or(0, |d| d.len() as u64);
                }
                _ => break,
            },
            () = &mut window => break,
        }
    }
}

/// Holds a one-at-a-time flag; dropping it (also when the drain is dropped part-way)
/// frees it.
struct Claim<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> Claim<'a> {
    fn take(flag: &'a std::sync::atomic::AtomicBool) -> Option<Claim<'a>> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Claim(flag))
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The message of a `not_ready` that ends by itself. `utter transcribe` waits for it.
pub const LOADING: &str = "utter is loading the model; try again shortly";
const TOO_LARGE: &str = "the request is over the limit of 10 MB or 5 minutes of audio";
const NOT_MULTIPART: &str = "the body must be multipart/form-data with an audio part";
const BAD_FORMAT: &str = "the audio must be WAV, PCM 16-bit little-endian, 16 kHz, mono";

/// Whether the bytes start like another audio or media container (MP3, MP4/M4A, Ogg,
/// FLAC, AIFF, CAF, or a RIFF file that is not WAVE): those are 415, not 400.
fn other_container(b: &[u8]) -> bool {
    let at = |offset: usize, magic: &[u8]| b.get(offset..offset + magic.len()) == Some(magic);
    at(0, b"ID3")
        || (b.len() >= 2 && b[0] == 0xFF && b[1] & 0xE0 == 0xE0)
        || at(4, b"ftyp")
        || at(0, b"OggS")
        || at(0, b"fLaC")
        || at(0, b"FORM")
        || at(0, b"caff")
        || (at(0, b"RIFF") && !at(8, b"WAVE"))
}

fn job_error(e: &JobError) -> (u16, ErrorCode, String, Option<u32>) {
    match e {
        JobError::Busy { retry_after_s } => (
            429,
            ErrorCode::Busy,
            "utter was working on other requests and this one's wait ran out".into(),
            Some(*retry_after_s),
        ),
        JobError::NotReady(NotReadyWhy::Loading) => (503, ErrorCode::NotReady, LOADING.into(), None),
        JobError::NotReady(NotReadyWhy::TurnedAway) => (
            503,
            ErrorCode::NotReady,
            "utter stopped the requests that were waiting (utter cancel, or utter is stopping)"
                .into(),
            None,
        ),
        JobError::NotReady(NotReadyWhy::Error(reason)) => {
            (503, ErrorCode::NotReady, reason.detail().into(), None)
        }
        JobError::Timeout => (
            504,
            ErrorCode::Timeout,
            "the job ran longer than utter's limit for this machine".into(),
            None,
        ),
        JobError::BadAudio => (
            400,
            ErrorCode::BadAudio,
            "the speech engine could not use this audio".into(),
            None,
        ),
        JobError::BadOptions => (
            400,
            ErrorCode::BadOptions,
            "the options are too large".into(),
            None,
        ),
        JobError::Failed(FailCause::Stopped) => (
            500,
            ErrorCode::Internal,
            "the job was stopped from the command line".into(),
            None,
        ),
        JobError::Failed(_) => (
            500,
            ErrorCode::Internal,
            "utter failed while working on this request; retrying the same audio may fail the same way".into(),
            None,
        ),
    }
}

/// Logs a cancelled transcription if dropped while still armed (the client hung up, or
/// the server dropped the request).
struct CancelLog {
    logger: Option<Logger>,
    client: ClientName,
    id: TranscriptionId,
}

impl Drop for CancelLog {
    fn drop(&mut self) {
        if let Some(logger) = self.logger.take() {
            logger.log(
                LogLevel::Info,
                LogEvent::TranscribeFailed {
                    client: self.client.clone(),
                    id: self.id.clone(),
                    code: ErrorCode::Cancelled,
                },
            );
        }
    }
}

struct Parts {
    audio: Option<Bytes>,
    options: Option<Bytes>,
}

enum BodyError {
    TooLarge,
    OptionsTooLarge,
    Malformed,
    Unreadable,
    DuplicateAudio,
    DuplicateOptions,
}

impl BodyError {
    fn answer(&self) -> (u16, ErrorCode, &'static str) {
        match self {
            BodyError::TooLarge => (413, ErrorCode::TooLarge, TOO_LARGE),
            BodyError::OptionsTooLarge => {
                (400, ErrorCode::BadOptions, "the options part is too large")
            }
            BodyError::Malformed => (400, ErrorCode::BadAudio, "the multipart body is malformed"),
            BodyError::Unreadable => (400, ErrorCode::BadAudio, "the upload could not be read"),
            BodyError::DuplicateAudio => (
                400,
                ErrorCode::BadAudio,
                "the request has more than one audio part",
            ),
            BodyError::DuplicateOptions => (
                400,
                ErrorCode::BadOptions,
                "the request has more than one options part",
            ),
        }
    }

    /// multer's own messages can contain client-supplied names, so only the kind is kept.
    fn from_multer(e: &multer::Error) -> BodyError {
        match e {
            multer::Error::FieldSizeExceeded { field_name, .. } => {
                if field_name.as_deref() == Some("options") {
                    BodyError::OptionsTooLarge
                } else {
                    BodyError::TooLarge
                }
            }
            multer::Error::StreamSizeExceeded { .. } => BodyError::TooLarge,
            multer::Error::StreamReadFailed(_) => BodyError::Unreadable,
            _ => BodyError::Malformed,
        }
    }
}

async fn read_parts(body: Incoming, boundary: String) -> Result<Parts, BodyError> {
    let limits = multer::SizeLimit::new()
        .whole_stream(MAX_BODY_BYTES)
        .per_field(MAX_REQUEST_BYTES)
        .for_field("options", MAX_OPTIONS_BYTES);
    let mut multipart = multer::Multipart::with_constraints(
        http_body_util::BodyDataStream::new(body),
        boundary,
        multer::Constraints::new().size_limit(limits),
    );
    let mut parts = Parts {
        audio: None,
        options: None,
    };
    let err = |e: multer::Error| BodyError::from_multer(&e);
    while let Some(mut field) = multipart.next_field().await.map_err(err)? {
        match field.name() {
            Some("audio") => {
                if parts.audio.is_some() {
                    return Err(BodyError::DuplicateAudio);
                }
                parts.audio = Some(field.bytes().await.map_err(err)?);
            }
            Some("options") => {
                if parts.options.is_some() {
                    return Err(BodyError::DuplicateOptions);
                }
                parts.options = Some(field.bytes().await.map_err(err)?);
            }
            // Unknown parts are skipped (the compatibility rule), still within the caps.
            _ => while field.chunk().await.map_err(err)?.is_some() {},
        }
    }
    Ok(parts)
}

fn bearer(req: &Request<Incoming>) -> Option<&str> {
    let value = req
        .headers()
        .get(hyper::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

fn content_length(req: &Request<Incoming>) -> Option<u64> {
    req.headers()
        .get(hyper::header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// The worker's language, if it looks like a language code; otherwise "und".
fn clean_lang(lang: &str) -> String {
    let ok = (2..=16).contains(&lang.len())
        && lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if ok {
        lang.to_owned()
    } else {
        "und".to_owned()
    }
}

/// The worker's gaps that the contract allows: inside the recording, in order and not
/// overlapping. No more than an honest worker finds in the longest recording.
fn clean_gaps(gaps: Vec<Gap>, audio_ms: u64) -> Vec<Gap> {
    const MOST: usize = 300;
    let mut end = 0;
    gaps.into_iter()
        .filter(|gap| {
            let ok = end <= gap.start_ms && gap.start_ms < gap.end_ms && gap.end_ms <= audio_ms;
            if ok {
                end = gap.end_ms;
            }
            ok
        })
        .take(MOST)
        .collect()
}

fn respond(status: u16, body: &Value) -> Resp {
    Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap_or_default()
}

fn error_response(status: u16, code: ErrorCode, message: &str) -> Resp {
    respond(status, &json!({"error": code.as_str(), "message": message}))
}

/// An error answered before any job, logged as a rejection.
fn reject(app: &App, status: u16, code: ErrorCode, message: &str) -> Resp {
    app.logger
        .log(LogLevel::Info, LogEvent::RequestRejected { status, code });
    error_response(status, code, message)
}

fn busy(app: &App, retry_after_s: u32, message: &str) -> Resp {
    let mut r = reject(app, 429, ErrorCode::Busy, message);
    r.headers_mut()
        .insert(hyper::header::RETRY_AFTER, retry_after_s.into());
    r
}

fn method_not_allowed(app: &App, allow: &'static str) -> Resp {
    let mut r = reject(
        app,
        405,
        ErrorCode::MethodNotAllowed,
        "method not allowed on this endpoint",
    );
    r.headers_mut().insert(
        hyper::header::ALLOW,
        hyper::header::HeaderValue::from_static(allow),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_claim_at_a_time_and_dropping_frees_it() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        let first = Claim::take(&flag).expect("free");
        assert!(Claim::take(&flag).is_none(), "one at a time");
        drop(first);
        assert!(Claim::take(&flag).is_some(), "freed when dropped");
    }

    #[test]
    fn a_worker_cannot_send_more_gaps_than_a_recording_can_have() {
        let many = (0..10_000).map(|i| Gap {
            start_ms: 2 * i,
            end_ms: 2 * i + 1,
        });
        let kept = clean_gaps(many.collect(), 300_000);
        assert_eq!(kept.len(), 300);
        assert_eq!(kept[299].end_ms, 599);
    }
}
