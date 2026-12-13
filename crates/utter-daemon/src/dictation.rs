//! utter's own dictations, from the menu bar app in the same process: no socket and no
//! token. A dictation goes through the same checks and the same sandboxed worker as an
//! API request, waits behind another app's job instead of getting `busy`, and is kept
//! in history as utter's own (client `utter`) unless nothing was heard.

use std::sync::Arc;
use std::sync::atomic::Ordering;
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
use crate::supervisor::{FailCause, Job, JobError, NotReadyWhy};

/// How long a dictation waits behind another app's job before giving up.
pub const DICTATION_WAIT: Duration = Duration::from_secs(60);

/// What the menu bar app asks. Its `Debug` shows the recording's size only.
pub enum DictationMsg {
    /// A hold was confirmed: load the model now, so it is ready at release.
    Warm,
    /// Transcribe a recording (16 kHz mono 16-bit WAV).
    Transcribe {
        /// The recording.
        audio: Arc<[u8]>,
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
            DictationMsg::Transcribe { audio, reply } => {
                app.dictating.store(true, Ordering::SeqCst);
                let result = tokio::select! {
                    result = dictate(&app, audio, &engine) => result,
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

fn stopping(app: &App) -> bool {
    app.state.load().phase == Phase::Stopping
}

async fn dictate(app: &App, audio: Arc<[u8]>, engine: &str) -> Result<Dictated, DictationError> {
    if stopping(app) {
        return Err(DictationError::ShuttingDown);
    }
    let state = app.state.load();
    if state.home_unsafe || state.settings_problem.is_some() || state.model_problem.is_some() {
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
    let result = match app
        .supervisor
        .dictation_turn(estimate, DICTATION_WAIT)
        .await
    {
        Ok(permit) => {
            waited = started.elapsed();
            app.supervisor.run_with(job, permit).await
        }
        Err(e) => Err(e),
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
    if app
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
    let text = utter_core::text::clean_text(&done.transcript.raw)
        .trim()
        .to_owned();
    if text.is_empty() {
        // Not kept: three silent holds must not push the last real dictation out.
        return Err(DictationError::Empty);
    }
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
            trim_silence: settings.trim_silence,
            hints_used: false,
            raw: text.clone(),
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
            reply,
        };
        let shown = format!("{msg:?}");
        assert!(!shown.contains("115"), "{shown}");
        assert!(shown.contains("15 bytes"), "{shown}");
    }
}
