//! TinyASR: a small model with a library of its own, which runs on the processor alone.
//!
//! It has its own silence detector (Silero, in another format than transcribe.cpp's) and does
//! not work without it. Both files are gzipped; they are unpacked in memory.

use std::cell::RefCell;
use std::io::Read;
use std::path::Path;

use tinyasr::{DEFAULT_BEAM, Event, Files, Models, Options, Session, Transcription, Word};
use tinyasr::{Vad, VadState};
use utter_core::verified::FileCheck;

use crate::job::{self, Able, Hear, MIN_SILENCE_MS, SPEECH_PAD_MS, Told, stopped_early, to_f32};
use crate::prep::{Heard, Said, in_a_row};
use crate::{
    Engine, EngineError, EngineInfo, JobOptions, LiveEnd, LiveInput, LiveIo, LoadSpec, Transcript,
    WorkerText,
};

/// How the name of its model file ends.
pub const SUFFIX: &str = ".tzf.gz";
/// More than this is not one of its files, packed or not.
const MAX_BYTES: u64 = 256 << 20;
/// How many processor cores it may use at once.
const THREADS: usize = 4;

/// The silence detector looks at this many samples at a time.
const STEP: usize = 512;
/// Speech starts above the first and ends below the second, as the detector's makers set it.
const SPEECH_ON: f32 = 0.5;
const SPEECH_OFF: f32 = 0.35;
/// Shorter sounds are no speech: 0.25 s, in steps.
const MIN_SPEECH_STEPS: usize = 250 * 16 / STEP;

/// The TinyASR engine.
#[derive(Default)]
pub struct TinyAsr {
    loaded: Option<Loaded>,
}

impl std::fmt::Debug for TinyAsr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TinyAsr")
            .field("loaded", &self.loaded.is_some())
            .finish()
    }
}

struct Loaded {
    models: Models,
    /// The library keeps its own copy to itself; this one cuts the silence out.
    vad: Vad,
    languages: Vec<String>,
}

fn load_error(why: impl Into<String>) -> EngineError {
    EngineError::Load(WorkerText::new(why))
}

/// The unpacked contents of the gzipped file at `path`. With a check, it is read from the very
/// file that was checked.
fn unpack(path: &Path, check: Option<&FileCheck>) -> Result<Vec<u8>, EngineError> {
    let file = match check {
        Some(check) => utter_core::verified::open_checked(path, check),
        None => std::fs::File::open(path),
    }
    .map_err(|e| load_error(e.to_string()))?;
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(file.take(MAX_BYTES))
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| load_error(e.to_string()))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(load_error("its file is too large"));
    }
    Ok(bytes)
}

/// The words as text.
fn join<'a>(words: impl IntoIterator<Item = &'a Word>) -> String {
    in_a_row(words.into_iter().map(|w| (w.text.as_str(), w.join)))
}

/// The library ends a recording with "..." where it thinks the speaker had more to say. Nobody
/// said that: a full stop, as the other models write.
fn no_dots(last: Option<&mut Word>) {
    if let Some(word) = last
        && let Some(text) = word.text.strip_suffix("...")
    {
        word.text = format!("{text}.");
    }
}

/// The stretches of speech, in samples, from how likely each step of [`STEP`] samples is
/// speech: with the same pauses and padding as the other engine.
fn stretches(likely: &[f32], len: usize) -> Vec<(usize, usize)> {
    let pause = MIN_SILENCE_MS as usize * 16 / STEP;
    let pad = SPEECH_PAD_MS as usize * 16;
    let mut out: Vec<(usize, usize)> = Vec::new();
    // Where the speech that is going on began, and the last step with any.
    let mut open: Option<(usize, usize)> = None;
    let mut close = |open: &mut Option<(usize, usize)>| {
        if let Some((from, last)) = open.take()
            && last + 1 - from >= MIN_SPEECH_STEPS
        {
            out.push((
                (from * STEP).saturating_sub(pad),
                ((last + 1) * STEP + pad).min(len),
            ));
        }
    };
    for (i, &p) in likely.iter().enumerate() {
        match &mut open {
            Some((_, last)) if p > SPEECH_OFF => *last = i,
            Some((_, last)) if i - *last >= pause => close(&mut open),
            None if p > SPEECH_ON => open = Some((i, i)),
            _ => {}
        }
    }
    close(&mut open);
    out
}

impl Loaded {
    /// Every word of `audio`. The library hears it a sentence at a time, at most 20 seconds,
    /// and `stopped` is asked before each.
    fn words(
        &self,
        audio: &[f32],
        told: &Told,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Vec<Word>, EngineError> {
        let language = told.language.as_deref().unwrap_or_default();
        let mut job = Transcription::new(&self.models, language, DEFAULT_BEAM)
            .map_err(|e| EngineError::Internal(WorkerText::new(e)))?;
        if !told.hints.is_empty() {
            let hints: Vec<&str> = told.hints.iter().map(String::as_str).collect();
            job.set_context_phrases(&hints, 0.0);
        }
        job.push(audio);
        job.finish();
        let mut words = Vec::new();
        loop {
            if stopped() {
                return Err(stopped_early());
            }
            match job.next() {
                Some(more) => words.extend(more),
                None => break,
            }
        }
        no_dots(words.last_mut());
        Ok(words)
    }
}

impl Hear for Loaded {
    fn hear(&mut self, piece: &[f32], told: &Told) -> Result<Heard, EngineError> {
        Ok(Heard {
            text: join(&self.words(piece, told, &|| false)?),
            ..Heard::default()
        })
    }

    fn hear_long(
        &mut self,
        audio: &[f32],
        told: &Told,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<Said>>, EngineError> {
        let words = self.words(audio, told, stopped)?;
        let said = words.into_iter().map(|word| Said {
            at: (word.start.max(0.0) * 16_000.0) as usize,
            text: word.text,
            join: word.join,
        });
        Ok(Some(said.collect()))
    }

    fn speech_in(&mut self, audio: &[f32]) -> Option<Vec<(usize, usize)>> {
        let mut state = VadState::new();
        let likely: Vec<f32> = audio
            .chunks(STEP)
            .map(|step| {
                let mut whole = [0.0; STEP];
                whole[..step.len()].copy_from_slice(step);
                self.vad.chunk(&mut state, &whole)
            })
            .collect();
        Some(stretches(&likely, audio.len()))
    }
}

/// The text of a live job: words that stay, and words that may still change.
#[derive(Default)]
struct Shown {
    fixed: Vec<Word>,
    rest: Vec<Word>,
}

impl Shown {
    fn take(&mut self, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Commit(words) => {
                    self.fixed.extend(words);
                    self.rest.clear();
                }
                Event::Replace(words) => {
                    self.fixed = words;
                    self.rest.clear();
                }
                Event::Partial { open, tail } => {
                    self.rest = open;
                    self.rest.extend(tail);
                }
                Event::Eou { .. } => {}
            }
        }
    }

    fn text(&self) -> String {
        join(self.fixed.iter().chain(&self.rest))
    }
}

impl Engine for TinyAsr {
    fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError> {
        self.loaded = None;
        let Some(vad_path) = &spec.vad_path else {
            return Err(load_error("its silence detector is missing"));
        };
        let vad_bytes = unpack(vad_path, spec.vad_check.as_ref())?;
        let vad = Vad::from_onnx(&vad_bytes).map_err(load_error)?;
        let asr = unpack(&spec.model_path, spec.model_check.as_ref())?;
        let mut models = Models::load(Files {
            asr: &asr,
            vad: &vad_bytes,
        })
        .map_err(load_error)?;
        models.set_threads(THREADS);
        let languages: Vec<String> = models.langs().into_iter().map(str::to_owned).collect();
        self.loaded = Some(Loaded {
            models,
            vad,
            languages: languages.clone(),
        });
        Ok(EngineInfo {
            model_id: spec.model_id.clone(),
            languages,
            supports_hints: true,
            supports_streaming: true,
            backend: Some(utter_core::types::Backend::from_engine("cpu")),
        })
    }

    fn transcribe_until(
        &mut self,
        samples: &[i16],
        opts: &JobOptions,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Transcript, EngineError> {
        let Some(loaded) = self.loaded.as_mut() else {
            return Err(EngineError::Internal(WorkerText::new("no model loaded")));
        };
        let languages = loaded.languages.clone();
        let able = Able {
            languages: &languages,
            hints: true,
        };
        job::transcribe(&RefCell::new(loaded), able, samples, opts, stopped)
    }

    fn live(&mut self, opts: &JobOptions, io: &mut dyn LiveIo) -> Result<LiveEnd, EngineError> {
        let Some(loaded) = self.loaded.as_ref() else {
            return Err(EngineError::Internal(WorkerText::new("no model loaded")));
        };
        let language = job::language(opts.lang.as_deref(), &loaded.languages).unwrap_or_default();
        let start = std::time::Instant::now();
        let options = Options {
            clock: Some(Box::new(move || start.elapsed().as_secs_f64())),
            ..Options::default()
        };
        let mut session = Session::new(&loaded.models, &language, options)
            .map_err(|e| EngineError::Internal(WorkerText::new(e)))?;
        let mut shown = Shown::default();
        let mut last = String::new();
        loop {
            match io.next()? {
                LiveInput::Audio(samples) => {
                    shown.take(session.push(&to_f32(&samples)));
                    let text = shown.text();
                    if text != last {
                        io.text(&text);
                        last = text;
                    }
                }
                LiveInput::Finish => {
                    shown.take(session.finish());
                    no_dots(match shown.rest.is_empty() {
                        true => shown.fixed.last_mut(),
                        false => shown.rest.last_mut(),
                    });
                    return Ok(LiveEnd::Finished(Transcript {
                        raw: shown.text(),
                        lang: language,
                        hints_used: false,
                        speech_ms: None,
                        incomplete: false,
                        gaps: Vec::new(),
                    }));
                }
                LiveInput::Cancel => return Ok(LiveEnd::Cancelled),
            }
        }
    }

    fn unload(&mut self) {
        self.loaded = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, join: bool) -> Word {
        Word {
            text: text.into(),
            start: 0.0,
            end: 0.0,
            join,
        }
    }

    #[test]
    fn live_text_is_what_stays_and_what_may_change() {
        let mut shown = Shown::default();
        let w = |t: &str| vec![word(t, false)];
        shown.take(vec![Event::Partial {
            open: w("Hello"),
            tail: w("wor"),
        }]);
        assert_eq!(shown.text(), "Hello wor");
        shown.take(vec![
            Event::Commit(w("Hello.")),
            Event::Eou { at: 1.0, p: 0.9 },
        ]);
        assert_eq!(shown.text(), "Hello.");
        shown.take(vec![Event::Partial {
            open: Vec::new(),
            tail: vec![word("Next", false), word(",", true)],
        }]);
        assert_eq!(shown.text(), "Hello. Next,");
    }

    #[test]
    fn a_recording_does_not_end_in_dots() {
        for (written, kept) in [("on...", "on."), ("on.", "on."), ("on?", "on?")] {
            let mut word = word(written, false);
            no_dots(Some(&mut word));
            assert_eq!(word.text, kept);
        }
    }

    #[test]
    fn the_version_utter_tells_is_the_librarys() {
        let told = format!("tinyasr {}", tinyasr::version());
        assert!(crate::ENGINE_VERSION.ends_with(&told), "{told}");
    }

    #[test]
    fn speech_is_found_with_room_around_it_and_short_pauses_inside() {
        let mut likely = vec![0.0; 100];
        likely[30..50].fill(0.9);
        // A pause of 0.3 s, which stays inside, and unsure speech, which keeps it open.
        likely[59..70].fill(0.4);
        likely[62] = 0.9;
        assert_eq!(
            stretches(&likely, 100 * STEP),
            [(30 * STEP - 3200, 70 * STEP + 3200)]
        );
        // A click is no speech; neither is silence.
        let mut click = vec![0.0; 100];
        click[40..43].fill(0.9);
        assert!(stretches(&click, 100 * STEP).is_empty());
        // At the edges the room ends with the recording; a pause of 1 s makes two stretches.
        let mut two = vec![0.9; 100];
        two[40..72].fill(0.0);
        let len = 100 * STEP - 5;
        assert_eq!(
            stretches(&two, len),
            [(0, 40 * STEP + 3200), (72 * STEP - 3200, len)]
        );
    }

    #[test]
    fn a_file_that_is_not_gzipped_is_no_model() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("x.tzf.gz");
        std::fs::write(&path, b"not a model").expect("write");
        assert!(matches!(unpack(&path, None), Err(EngineError::Load(_))));
    }
}
