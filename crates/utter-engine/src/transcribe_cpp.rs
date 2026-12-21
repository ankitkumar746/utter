//! The real engine: transcribe.cpp (feature `real-engine`).
//!
//! One speech model and, when installed, the Silero silence detector. The model's
//! weights are memory-mapped, so most of them sit in the file cache, which macOS can
//! drop without swapping.

use transcribe_cpp::{
    ErrorKind, Feature, Model, ModelOptions, ParakeetBufferedStreamOptions, RunOptions, Session,
    StreamExtension, StreamOptions, TimestampKind, VadOptions, VadSession,
};

use crate::prep::{cuts, join_pieces, pick_language, reply_language, trim};
use crate::{
    Engine, EngineError, EngineInfo, JobOptions, LiveEnd, LiveInput, LiveIo, LoadSpec, Transcript,
    WorkerText,
};
use utter_core::verified::FileCheck;

/// Samples per millisecond at 16 kHz.
const PER_MS: usize = 16;
/// Pauses shorter than this are left inside a speech segment.
const MIN_SILENCE_MS: i32 = 500;
/// Padding kept on both sides of each speech segment, so edge words are not clipped.
const SPEECH_PAD_MS: i32 = 200;
/// A longer pause is shortened to this.
const MAX_GAP_MS: usize = 400;

/// Live transcription: audio per model step, and how far ahead of a word the model
/// looks before it commits it (the first words show after about 1.7 s of speech).
const LIVE_CHUNK_MS: i32 = 560;
const LIVE_RIGHT_MS: i32 = 560;

/// The transcribe.cpp engine.
#[derive(Default)]
pub struct TranscribeCpp {
    loaded: Option<Loaded>,
}

struct Loaded {
    session: Session,
    vad: Option<VadSession>,
    languages: Vec<String>,
    vocabulary: bool,
    streaming: bool,
    backend: String,
}

impl std::fmt::Debug for TranscribeCpp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscribeCpp")
            .field("loaded", &self.loaded.is_some())
            .finish()
    }
}

impl TranscribeCpp {
    /// An engine with nothing loaded. Switches the engine's own logging off (its
    /// messages would go to stderr, which the daemon discards anyway).
    pub fn new() -> TranscribeCpp {
        transcribe_cpp::disable_logging();
        // The first device query builds the engine's device list. Do it here, on the one
        // thread, before the worker's memory reporter starts reading it from another.
        let _ = metal_in_use();
        TranscribeCpp::default()
    }

    /// The compute backend of the loaded model ("metal" normally; "cpu" means the GPU
    /// was not used).
    pub fn backend(&self) -> Option<&str> {
        self.loaded.as_ref().map(|l| l.backend.as_str())
    }

    /// Whether a silence detector is loaded.
    pub fn has_silence_detector(&self) -> bool {
        self.loaded.as_ref().is_some_and(|l| l.vad.is_some())
    }
}

fn text(e: &transcribe_cpp::Error) -> WorkerText {
    WorkerText::new(e.to_string())
}

/// The Metal memory this process holds (the engine's weights and working buffers):
/// what each Metal device reports as total minus free. Reading it takes microseconds.
fn metal_in_use() -> Option<u64> {
    let metal: Vec<_> = transcribe_cpp::devices()
        .into_iter()
        .filter(|d| d.kind == "metal")
        .collect();
    (!metal.is_empty()).then(|| {
        metal
            .iter()
            .map(|d| d.memory_total.saturating_sub(d.memory_free))
            .sum()
    })
}

impl Engine for TranscribeCpp {
    fn gpu_reader(&self) -> fn() -> Option<u64> {
        metal_in_use
    }

    fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError> {
        self.loaded = None;
        // With a check, the file must match what utter verified just before the load and
        // again just after it (M5 review). The engine cannot read an already-open file
        // (`/dev/fd/<n>` fails: it opens the file more than once and the opens would share
        // one position), so a same-user program could still swap the file within the
        // load itself; that program can already do anything as the user (spec 13).
        let checked = |path: &std::path::Path, check: &Option<FileCheck>| match check {
            Some(check) => utter_core::verified::open_checked(path, check)
                .map(Some)
                .map_err(|e| EngineError::Load(WorkerText::new(e.to_string()))),
            None => Ok(None),
        };
        let _model_file = checked(&spec.model_path, &spec.model_check)?;
        let model = Model::load_with(&spec.model_path, &ModelOptions::default())
            .map_err(|e| EngineError::Load(text(&e)))?;
        checked(&spec.model_path, &spec.model_check)?;
        let caps = model
            .capabilities()
            .map_err(|e| EngineError::Load(text(&e)))?;
        let session = model.session().map_err(|e| EngineError::Load(text(&e)))?;
        // A missing or broken silence detector is not fatal: jobs then run untrimmed and
        // say so (`speech_ms: None`).
        let vad = spec
            .vad_path
            .as_ref()
            .filter(|path| checked(path, &spec.vad_check).is_ok())
            .and_then(|path| Model::load(path).ok())
            .filter(|_| {
                spec.vad_path
                    .as_ref()
                    .is_some_and(|path| checked(path, &spec.vad_check).is_ok())
            })
            .and_then(|vad| vad.vad_session().ok());
        let vocabulary = model.supports(Feature::Vocabulary);
        let info = EngineInfo {
            model_id: spec.model_id.clone(),
            languages: caps.languages.clone(),
            supports_hints: vocabulary,
            supports_streaming: caps.supports_streaming,
            backend: Some(utter_core::types::Backend::from_engine(&model.backend())),
        };
        self.loaded = Some(Loaded {
            session,
            vad,
            languages: caps.languages,
            vocabulary,
            streaming: caps.supports_streaming,
            backend: model.backend(),
        });
        Ok(info)
    }

    fn transcribe(
        &mut self,
        samples: &[i16],
        opts: &JobOptions,
    ) -> Result<Transcript, EngineError> {
        let Some(loaded) = self.loaded.as_mut() else {
            return Err(EngineError::Internal(WorkerText::new("no model loaded")));
        };
        let pcm: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
        let language = pick_language(opts.lang.as_deref(), &loaded.languages);

        let mut speech_ms = None;
        let mut audio = pcm;
        if opts.trim_silence
            && let Some(vad) = loaded.vad.as_mut()
        {
            let vad_opts = VadOptions {
                min_silence_ms: MIN_SILENCE_MS,
                speech_pad_ms: SPEECH_PAD_MS,
                ..VadOptions::default()
            };
            if let Ok(found) = vad.run(&audio, &vad_opts) {
                let segments: Vec<(usize, usize)> = found
                    .segments
                    .iter()
                    .map(|s| {
                        (
                            usize::try_from(s.start_sample).unwrap_or(0),
                            usize::try_from(s.end_sample).unwrap_or(0),
                        )
                    })
                    .collect();
                let (trimmed, speech) = trim(&audio, &segments, MAX_GAP_MS * PER_MS);
                speech_ms = Some((speech / PER_MS) as u64);
                audio = trimmed;
            }
        }
        if speech_ms == Some(0) || audio.is_empty() {
            return Ok(Transcript {
                raw: String::new(),
                lang: reply_language(None, language.as_deref(), &loaded.languages),
                hints_used: false,
                speech_ms: speech_ms.or(Some(0)),
                incomplete: false,
            });
        }

        let vocabulary = if loaded.vocabulary {
            opts.hints.clone()
        } else {
            Vec::new()
        };
        let hints_used = !vocabulary.is_empty();
        let run = RunOptions {
            language: language.clone(),
            vocabulary,
            timestamps: TimestampKind::None,
            ..RunOptions::default()
        };
        // A long recording goes in pieces cut at pauses, which keeps the engine's working
        // memory to that of 30 seconds (a 5-minute pass at once needs 1.2 GB more).
        let mut edges = vec![0];
        edges.extend(cuts(&audio));
        edges.push(audio.len());
        let mut texts = Vec::with_capacity(edges.len() - 1);
        let mut detected = None;
        let mut incomplete = false;
        for piece in edges.windows(2) {
            let result = match loaded.session.run(&audio[piece[0]..piece[1]], &run) {
                Ok(t) => t,
                Err(e) => match (e.kind(), e.partial()) {
                    (ErrorKind::OutputTruncated | ErrorKind::OutputRepetition, Some(partial)) => {
                        incomplete = true;
                        partial.clone()
                    }
                    (
                        ErrorKind::InputTooLong
                        | ErrorKind::InputTooShort
                        | ErrorKind::InvalidArgument,
                        _,
                    ) => {
                        return Err(EngineError::BadAudio(text(&e)));
                    }
                    _ => return Err(EngineError::Internal(text(&e))),
                },
            };
            detected = detected.or(result.language);
            texts.push(result.text);
        }
        Ok(Transcript {
            raw: join_pieces(&texts),
            lang: reply_language(detected.as_deref(), language.as_deref(), &loaded.languages),
            hints_used,
            speech_ms,
            incomplete,
        })
    }

    fn live(&mut self, opts: &JobOptions, io: &mut dyn LiveIo) -> Result<LiveEnd, EngineError> {
        let Some(loaded) = self.loaded.as_mut() else {
            return Err(EngineError::Internal(WorkerText::new("no model loaded")));
        };
        if !loaded.streaming {
            return Err(EngineError::Internal(WorkerText::new(
                "the model does not support streaming",
            )));
        }
        let language = pick_language(opts.lang.as_deref(), &loaded.languages);
        // No hints: the library ignores them while streaming. No silence trimming: the
        // audio is not all there yet.
        let run = RunOptions {
            language: language.clone(),
            timestamps: TimestampKind::None,
            ..RunOptions::default()
        };
        let stream_opts = StreamOptions {
            family: Some(StreamExtension::ParakeetBuffered(
                ParakeetBufferedStreamOptions {
                    left_ms: None,
                    chunk_ms: Some(LIVE_CHUNK_MS),
                    right_ms: Some(LIVE_RIGHT_MS),
                },
            )),
            ..StreamOptions::default()
        };
        let mut stream = loaded
            .session
            .stream(&run, &stream_opts)
            .map_err(|e| EngineError::Internal(text(&e)))?;
        let mut shown = String::new();
        loop {
            match io.next()? {
                LiveInput::Audio(samples) => {
                    if samples.is_empty() {
                        continue;
                    }
                    let pcm: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
                    let update = stream
                        .feed(&pcm)
                        .map_err(|e| EngineError::Internal(text(&e)))?;
                    if update.result_changed {
                        let full = stream.text().full;
                        if full != shown {
                            io.text(&full);
                            shown = full;
                        }
                    }
                }
                LiveInput::Finish => {
                    stream
                        .finalize()
                        .map_err(|e| EngineError::Internal(text(&e)))?;
                    return Ok(LiveEnd::Finished(Transcript {
                        raw: stream.text().full,
                        lang: reply_language(None, language.as_deref(), &loaded.languages),
                        hints_used: false,
                        speech_ms: None,
                        incomplete: false,
                    }));
                }
                LiveInput::Cancel => {
                    stream.reset();
                    return Ok(LiveEnd::Cancelled);
                }
            }
        }
    }

    fn unload(&mut self) {
        self.loaded = None;
    }
}
