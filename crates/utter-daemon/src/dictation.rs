//! utter's own dictations, from the menu bar app in the same process: no socket and no
//! token. A dictation goes through the same checks and the same sandboxed worker as an
//! API request, waits behind another app's job instead of getting `busy`, and is kept
//! in history as utter's own (client `utter`) unless nothing was heard.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use time::OffsetDateTime;
use tokio::sync::{mpsc, oneshot, watch};
use utter_core::ids::{TranscriptionId, new_id};
use utter_core::limits::MAX_AUDIO_MS;
use utter_core::logfile::{LogEvent, LogLevel};
use utter_core::types::JobOptions;
use utter_core::wav::parse_wav_range;

use crate::api::{App, Phase};
use crate::health::ErrorReason;
use crate::history::{HistoryEntry, SCHEMA, Source};
use crate::limit::{estimate, job_limit};
use crate::supervisor::{
    FailCause, Job, JobError, JobResult, LiveEnded, LiveError, LiveJob, LiveText, NotReadyWhy,
};

/// How long a dictation waits behind another app's job before giving up.
pub const DICTATION_WAIT: Duration = Duration::from_secs(60);

/// Pieces a live feed may hold: 30 s of 100 ms pieces, for a model that is still loading
/// or a Mac that is busy. Past that the live words have fallen too far behind to use.
const LIVE_QUEUE: usize = 300;

/// The microphone's end of the live words: recorded pieces go in. It never waits, so
/// recording is never slowed.
#[derive(Debug)]
pub struct LiveFeed {
    pieces: Option<mpsc::Sender<Vec<i16>>>,
    behind: Arc<AtomicBool>,
}

impl LiveFeed {
    /// Adds 16 kHz mono samples. False once the live words are over: the live job ended,
    /// or it fell too far behind (its words then miss audio and are not used).
    pub fn send(&mut self, samples: Vec<i16>) -> bool {
        match self.pieces.as_ref().map(|p| p.try_send(samples)) {
            Some(Ok(())) => return true,
            Some(Err(mpsc::error::TrySendError::Full(_))) => {
                self.behind.store(true, Ordering::SeqCst);
            }
            Some(Err(mpsc::error::TrySendError::Closed(_))) | None => {}
        }
        self.pieces = None;
        false
    }
}

/// The dictation flow's end of the live words. Dropping it cancels them.
#[derive(Debug)]
pub struct LiveWords {
    /// The text so far, to show.
    pub texts: watch::Receiver<LiveText>,
    behind: Arc<AtomicBool>,
    finish: oneshot::Sender<()>,
    ended: oneshot::Receiver<LiveEnded>,
}

impl LiveWords {
    /// The recording is over and everything was fed. `paste`: use the live words as the
    /// text, unless they fell behind; else they stop here.
    pub fn end(self, paste: bool) -> LiveResult {
        let behind = self.behind.load(Ordering::SeqCst);
        let paste = paste && !behind;
        if paste {
            let _ = self.finish.send(());
        }
        LiveResult {
            paste,
            behind,
            ended: self.ended,
        }
    }
}

/// The live words of a finished recording, for [`DictationMsg::Transcribe`].
#[derive(Debug)]
pub struct LiveResult {
    paste: bool,
    behind: bool,
    ended: oneshot::Receiver<LiveEnded>,
}

/// The daemon's end of the live words.
#[derive(Debug)]
pub struct LiveStart {
    pieces: mpsc::Receiver<Vec<i16>>,
    texts: watch::Sender<LiveText>,
    finish: oneshot::Receiver<()>,
    ended: oneshot::Sender<LiveEnded>,
}

/// Live words for one recording: the ends for the microphone, the flow and the daemon.
pub fn live_words() -> (LiveFeed, LiveWords, LiveStart) {
    let (pieces, pieces_rx) = mpsc::channel(LIVE_QUEUE);
    let (texts_tx, texts) = watch::channel(LiveText::default());
    let (finish, finish_rx) = oneshot::channel();
    let (ended_tx, ended) = oneshot::channel();
    let behind = Arc::new(AtomicBool::new(false));
    (
        LiveFeed {
            pieces: Some(pieces),
            behind: behind.clone(),
        },
        LiveWords {
            texts,
            behind,
            finish,
            ended,
        },
        LiveStart {
            pieces: pieces_rx,
            texts: texts_tx,
            finish: finish_rx,
            ended: ended_tx,
        },
    )
}

/// What the menu bar app asks. Its `Debug` shows the recording's size only.
pub enum DictationMsg {
    /// A hold was confirmed: load the model now, so it is ready at release.
    Warm,
    /// Transcribe a recording (16 kHz mono 16-bit WAV).
    Transcribe {
        /// The recording.
        audio: Arc<[u8]>,
        /// Its live words, if there were any.
        live: Option<LiveResult>,
        /// The answer.
        reply: oneshot::Sender<Result<Dictated, DictationError>>,
    },
}

impl std::fmt::Debug for DictationMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DictationMsg::Warm => f.write_str("Warm"),
            DictationMsg::Transcribe { audio, .. } => {
                write!(f, "Transcribe([{} bytes])", audio.len())
            }
        }
    }
}

/// A finished dictation.
#[derive(Clone, PartialEq, Eq)]
pub struct Dictated {
    /// Its ID (in history).
    pub id: TranscriptionId,
    /// The text, cleaned of control and invisible characters.
    pub text: String,
}

impl std::fmt::Debug for Dictated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dictated")
            .field("id", &self.id)
            .field(
                "text",
                &format_args!("[{} chars]", self.text.chars().count()),
            )
            .finish()
    }
}

/// Why a dictation gave no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictationError {
    /// Another app's job ran past [`DICTATION_WAIT`].
    Busy,
    /// Nothing was heard.
    Empty,
    /// Longer than the 5-minute limit.
    TooLong,
    /// The recording was not valid audio.
    BadAudio,
    /// No model is chosen.
    NoModel,
    /// utter cannot transcribe now (settings, folder, model file).
    NotReady,
    /// The speech worker is in an error state.
    Error(ErrorReason),
    /// The job failed.
    Failed(FailCause),
    /// The job ran past its limit.
    Timeout,
    /// utter is stopping: the dictation is dropped.
    ShuttingDown,
}

/// Serves the app's dictation requests one at a time until utter stops.
pub async fn serve(
    app: Arc<App>,
    mut requests: mpsc::Receiver<DictationMsg>,
    mut stop: watch::Receiver<bool>,
    engine: String,
) {
    loop {
        let msg = tokio::select! {
            msg = requests.recv() => match msg {
                Some(msg) => msg,
                None => return,
            },
            _ = stop.changed() => return,
        };
        match msg {
            DictationMsg::Warm => {
                let snap = app.supervisor.snapshot();
                if !snap.loaded && !snap.busy && !snap.warming {
                    let supervisor = app.supervisor.clone();
                    tokio::spawn(async move {
                        let _ = supervisor.warm().await;
                    });
                }
            }
            DictationMsg::Transcribe { audio, live, reply } => {
                app.dictating.store(true, Ordering::SeqCst);
                let result = tokio::select! {
                    result = dictate(&app, audio, live, &engine) => result,
                    _ = stop.changed() => Err(DictationError::ShuttingDown),
                };
                app.dictating.store(false, Ordering::SeqCst);
                let _ = reply.send(result);
                if *stop.borrow() {
                    return;
                }
            }
        }
    }
}

/// Runs the live words of the app's recordings (which also loads the model) until utter
/// stops.
pub async fn serve_live(
    app: Arc<App>,
    mut requests: mpsc::Receiver<LiveStart>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let start = tokio::select! {
            start = requests.recv() => match start {
                Some(start) => start,
                None => return,
            },
            _ = stop.changed() => return,
        };
        let app = app.clone();
        let mut stop = stop.clone();
        // Each on its own task: one that waits for its turn does not hold up the next.
        tokio::spawn(async move {
            tokio::select! {
                () = live(&app, start) => {}
                // Dropping it cancels the job.
                _ = stop.changed() => {}
            }
        });
    }
}

fn stopping(app: &App) -> bool {
    app.state.load().phase == Phase::Stopping
}

/// Why utter cannot transcribe now, whatever the worker says.
fn not_ready(app: &App) -> bool {
    let state = app.state.load();
    state.home_unsafe || state.settings_problem.is_some() || state.model_problem.is_some()
}

/// Runs the live words of one recording, in the dictation's place in the line.
/// Stops when the recording is dropped, also while it waits.
async fn live(app: &App, start: LiveStart) {
    let LiveStart {
        pieces,
        texts,
        finish,
        mut ended,
    } = start;
    if stopping(app) || not_ready(app) {
        return;
    }
    let turn = tokio::select! {
        turn = app.supervisor.dictation_turn(Duration::ZERO, DICTATION_WAIT) => turn,
        () = ended.closed() => return,
    };
    let mut result = match turn {
        Ok(permit) => {
            let (heard_tx, mut heard) = watch::channel(LiveText::default());
            let job = LiveJob {
                id: new_id(),
                opts: JobOptions::default(),
                pieces,
                finish,
                texts: heard_tx,
            };
            // Ends with the job, which holds the other end.
            let corrected = async {
                while heard.changed().await.is_ok() {
                    let text = app.words.load().apply(&heard.borrow_and_update().0);
                    texts.send_replace(LiveText(text));
                }
            };
            tokio::select! {
                (result, ()) = async { tokio::join!(app.supervisor.live(job, permit), corrected) } => result,
                () = ended.closed() => return,
            }
        }
        Err(e) => LiveEnded {
            permit: None,
            result: Err(e.into()),
        },
    };
    if let Err(e) = &result.result
        && !stopping(app)
    {
        let reason = match e {
            LiveError::NoStreaming => "no_streaming",
            LiveError::Resting => "resting",
            LiveError::Job(e) => reason_name(error_of(*e)),
        };
        app.logger
            .log(LogLevel::Warn, LogEvent::LiveFailed { reason });
    }
    if result.result.is_err() {
        // The recording may go on for minutes: other apps need not wait for nothing.
        result.permit = None;
    }
    // Nobody waits any more (the recording was dropped): the slot is freed here.
    let _ = ended.send(result);
}

/// The text of live words that may be used as the dictation.
fn usable(result: Result<Option<JobResult>, LiveError>) -> Option<JobResult> {
    result
        .ok()
        .flatten()
        .filter(|done| !spoken(&done.transcript.raw).is_empty())
}

/// What was said, cleaned of control and invisible characters.
fn spoken(raw: &str) -> String {
    utter_core::text::clean_text(raw).trim().to_owned()
}

async fn dictate(
    app: &App,
    audio: Arc<[u8]>,
    live: Option<LiveResult>,
    engine: &str,
) -> Result<Dictated, DictationError> {
    if stopping(app) {
        return Err(DictationError::ShuttingDown);
    }
    if not_ready(app) {
        return Err(DictationError::NotReady);
    }
    let info = parse_wav_range(&audio).map_err(|_| DictationError::BadAudio)?;
    if info.duration_ms > MAX_AUDIO_MS {
        return Err(DictationError::TooLong);
    }
    let settings = app.settings.load_full();
    let speed = app.speed.speed();
    let mut limit = job_limit(info.duration_ms, speed, settings.job_floor);
    if let Some(cap) = settings.limit_cap {
        limit = limit.min(cap);
    }
    let loaded = app.supervisor.snapshot().loaded;
    let id = new_id();
    let job = Job {
        id: id.clone(),
        audio: audio.clone(),
        pcm: info.pcm.clone(),
        opts: JobOptions {
            lang: None,
            hints: Vec::new(),
            trim_silence: settings.trim_silence,
        },
        limit,
        estimate: Some(estimate(
            info.duration_ms,
            speed,
            (!loaded).then_some(settings.load_estimate),
        )),
    };
    let started = Instant::now();
    let estimate = job.estimate.unwrap_or_default();
    let mut waited = Duration::ZERO;
    // The live words hand their slot on, so no app gets in between.
    let (mut slot, mut outcome) = (None, None);
    if let Some(mut live) = live {
        if live.behind {
            app.logger
                .log(LogLevel::Warn, LogEvent::LiveFailed { reason: "behind" });
        }
        let early = live.ended.try_recv();
        // It ended while the user still spoke: that says nothing about this full pass.
        let was_early = early.is_ok();
        let ended = match early {
            Err(oneshot::error::TryRecvError::Empty) => live.ended.await.ok(),
            early => early.ok(),
        };
        if let Some(ended) = ended {
            slot = ended.permit;
            outcome = match ended.result {
                // `utter cancel` after the key was let go: this dictation is cancelled.
                Err(LiveError::Job(e @ JobError::Failed(FailCause::Stopped))) if !was_early => {
                    Some(Err(e))
                }
                result if live.paste => usable(result).map(Ok),
                _ => None,
            };
        }
    }
    let was_live = matches!(outcome, Some(Ok(_)));
    let result = match outcome {
        Some(outcome) => {
            drop(slot);
            outcome
        }
        None => {
            let turn = match slot {
                Some(permit) => Ok(permit),
                None => {
                    app.supervisor
                        .dictation_turn(estimate, DICTATION_WAIT)
                        .await
                }
            };
            match turn {
                Ok(permit) => {
                    waited = started.elapsed();
                    app.supervisor.run_with(job, permit).await
                }
                Err(e) => Err(e),
            }
        }
    };
    if stopping(app) {
        return Err(DictationError::ShuttingDown);
    }
    let done = result.map_err(|e| {
        let error = error_of(e);
        app.logger.log(
            LogLevel::Warn,
            LogEvent::DictationFailed {
                id: id.clone(),
                reason: reason_name(error),
            },
        );
        error
    })?;
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    *app.last_job
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((info.duration_ms, ms, std::time::Instant::now()));
    // Finishing live words says nothing about the speed of a full pass.
    if !was_live
        && app
            .speed
            .add_sample(done.compute_ms, done.transcript.speech_ms)
    {
        let speed = app.speed.clone();
        tokio::task::spawn_blocking(move || speed.save());
    }
    app.logger.log(
        LogLevel::Info,
        LogEvent::TranscribeDone {
            client: utter_core::clients::reserved(),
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
    let raw = spoken(&done.transcript.raw);
    if raw.is_empty() {
        // Not kept: three silent holds must not push the last real dictation out.
        return Err(DictationError::Empty);
    }
    let text = app.words.load().apply(&raw);
    app.history.save(
        HistoryEntry {
            schema: SCHEMA,
            source: Source::Dictation,
            id: id.clone(),
            time: OffsetDateTime::now_utc(),
            client: utter_core::clients::reserved(),
            model: done.model,
            engine_version: engine.to_owned(),
            lang: Some(done.transcript.lang).filter(|l| !l.is_empty()),
            hint_count: 0,
            trim_silence: settings.trim_silence && !was_live,
            hints_used: false,
            text: (text != raw).then(|| text.clone()),
            raw,
            audio_ms: info.duration_ms,
            ms,
        },
        audio,
    );
    Ok(Dictated { id, text })
}

fn error_of(e: JobError) -> DictationError {
    match e {
        JobError::Busy { .. } | JobError::NotReady(NotReadyWhy::Loading) => DictationError::Busy,
        JobError::NotReady(NotReadyWhy::Error(ErrorReason::NoModel)) => DictationError::NoModel,
        JobError::NotReady(NotReadyWhy::Error(reason)) => DictationError::Error(reason),
        JobError::Timeout => DictationError::Timeout,
        JobError::BadAudio | JobError::BadOptions => DictationError::BadAudio,
        JobError::Failed(cause) => DictationError::Failed(cause),
        // Turned away while waiting: `utter cancel` (utter stopping is seen separately).
        JobError::NotReady(NotReadyWhy::TurnedAway) => DictationError::Failed(FailCause::Stopped),
    }
}

/// A fixed name for the log.
pub fn reason_name(e: DictationError) -> &'static str {
    match e {
        DictationError::Busy => "busy",
        DictationError::Empty => "empty",
        DictationError::TooLong => "too_long",
        DictationError::BadAudio => "bad_audio",
        DictationError::NoModel => "no_model",
        DictationError::NotReady => "not_ready",
        DictationError::Error(_) => "error",
        DictationError::Failed(_) => "failed",
        DictationError::Timeout => "timeout",
        DictationError::ShuttingDown => "shutting_down",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_shows_the_recording() {
        let (reply, _answer) = oneshot::channel();
        let msg = DictationMsg::Transcribe {
            audio: Arc::from(&b"RIFFsecretaudio"[..]),
            live: None,
            reply,
        };
        let shown = format!("{msg:?}");
        assert!(!shown.contains("115"), "{shown}");
        assert!(shown.contains("15 bytes"), "{shown}");
    }
}
