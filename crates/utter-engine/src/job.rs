//! One transcription, the same for every engine: the language, cutting silence out, hearing
//! the audio in pieces, and the reply.

use crate::prep::{
    Heard, Places, Said, gaps, hear_all, pick_language, reply_language, said_between, trim,
};
use crate::{EngineError, JobOptions, Transcript, WorkerText};

/// Samples per millisecond at 16 kHz.
const PER_MS: usize = 16;
/// Pauses shorter than this are left inside a speech segment.
pub(crate) const MIN_SILENCE_MS: u32 = 500;
/// Padding kept on both sides of each speech segment, so edge words are not clipped.
pub(crate) const SPEECH_PAD_MS: u32 = 200;
/// A longer pause is shortened to this.
const MAX_GAP_MS: usize = 400;

/// What the loaded model is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Able<'a> {
    /// The languages it knows.
    pub languages: &'a [String],
    /// It uses vocabulary hints.
    pub hints: bool,
}

/// What the model is told with each piece.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Told {
    /// The language spoken.
    pub language: Option<String>,
    /// Words that may come up.
    pub hints: Vec<String>,
}

/// A loaded model, as a transcription uses it.
pub(crate) trait Hear {
    /// Runs the model once over `piece`.
    fn hear(&mut self, piece: &[f32], told: &Told) -> Result<Heard, EngineError>;
    /// Every word of `audio`, however long it is, from a model that cuts it at the ends of
    /// sentences itself. `None` from the others: they hear 30 seconds at most.
    fn hear_long(
        &mut self,
        _audio: &[f32],
        _told: &Told,
        _stopped: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<Said>>, EngineError> {
        Ok(None)
    }
    /// The stretches of speech in `audio`, in samples; `None` without a silence detector or
    /// when it fails.
    fn speech_in(&mut self, audio: &[f32]) -> Option<Vec<(usize, usize)>>;
}

/// The job was stopped before it was done.
pub(crate) fn stopped_early() -> EngineError {
    EngineError::Stopped(WorkerText::new("stopped"))
}

/// 16-bit samples as the models take them.
pub(crate) fn to_f32(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| f32::from(s) / 32768.0).collect()
}

/// The language to tell the model: the one asked for, or English, if the model knows it. A
/// model that knows several is not left to guess: on a few words it guesses wrong.
pub(crate) fn language(asked: Option<&str>, known: &[String]) -> Option<String> {
    pick_language(asked, known).or_else(|| pick_language(Some("en"), known))
}

/// Transcribes `samples` with `model`.
pub(crate) fn transcribe(
    model: &std::cell::RefCell<&mut dyn Hear>,
    able: Able<'_>,
    samples: &[i16],
    opts: &JobOptions,
    stopped: &dyn Fn() -> bool,
) -> Result<Transcript, EngineError> {
    let pcm = to_f32(samples);
    let language = language(opts.lang.as_deref(), able.languages);

    let mut speech_ms = None;
    let mut places = Places::whole(pcm.len());
    let mut audio = pcm;
    if opts.trim_silence
        && let Some(segments) = model.borrow_mut().speech_in(&audio)
    {
        let (trimmed, speech, kept) = trim(&audio, &segments, MAX_GAP_MS * PER_MS);
        speech_ms = Some((speech / PER_MS) as u64);
        audio = trimmed;
        places = kept;
    }
    if speech_ms == Some(0) || audio.is_empty() {
        return Ok(Transcript {
            raw: String::new(),
            lang: reply_language(None, language.as_deref(), able.languages),
            hints_used: false,
            speech_ms: speech_ms.or(Some(0)),
            incomplete: false,
            gaps: Vec::new(),
        });
    }

    let told = Told {
        language,
        hints: if able.hints {
            opts.hints.clone()
        } else {
            Vec::new()
        },
    };
    let said = model.borrow_mut().hear_long(&audio, &told, stopped)?;
    // A piece is at most 30 seconds of audio: a second or two of work.
    let hear = |piece: &[f32]| match stopped() {
        true => Err(stopped_early()),
        false => model.borrow_mut().hear(piece, &told),
    };
    let (heard, missing) = hear_all(
        &audio,
        |from, to| match &said {
            // A word can be timed a little after the end.
            Some(said) if to == audio.len() => Ok(said_between(said, from, usize::MAX)),
            Some(said) => Ok(said_between(said, from, to)),
            None => hear(&audio[from..to]),
        },
        hear,
        |piece| model.borrow_mut().speech_in(piece),
    )?;
    Ok(Transcript {
        raw: heard.text,
        lang: reply_language(
            heard.language.as_deref(),
            told.language.as_deref(),
            able.languages,
        ),
        hints_used: !told.hints.is_empty(),
        speech_ms,
        incomplete: heard.incomplete,
        gaps: gaps(&missing, &places),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Writes "word" for every piece and keeps what it was told.
    #[derive(Default)]
    struct Fake {
        told: Vec<Told>,
        speech: Option<Vec<(usize, usize)>>,
        /// It cuts long audio itself, and heard this.
        long: Option<Vec<Said>>,
    }

    impl Hear for Fake {
        fn hear(&mut self, _: &[f32], told: &Told) -> Result<Heard, EngineError> {
            self.told.push(told.clone());
            Ok(Heard {
                text: "word".into(),
                ..Heard::default()
            })
        }
        fn hear_long(
            &mut self,
            _: &[f32],
            _: &Told,
            _: &dyn Fn() -> bool,
        ) -> Result<Option<Vec<Said>>, EngineError> {
            Ok(self.long.clone())
        }
        fn speech_in(&mut self, _: &[f32]) -> Option<Vec<(usize, usize)>> {
            self.speech.clone()
        }
    }

    fn run(fake: &mut Fake, known: &[&str], hints: bool, opts: &JobOptions) -> Transcript {
        let languages: Vec<String> = known.iter().map(|l| (*l).to_owned()).collect();
        let able = Able {
            languages: &languages,
            hints,
        };
        transcribe(&RefCell::new(fake), able, &[1; 16_000], opts, &|| false).expect("job")
    }

    #[test]
    fn a_model_of_many_languages_is_told_english_unless_asked_for_another() {
        for (known, asked, told) in [
            (&["de", "en", "fr"][..], None, Some("en")),
            (&["de", "en", "fr"], Some("fr-CA"), Some("fr")),
            (&["de", "en", "fr"], Some("ja"), Some("en")),
            (&["en"], None, Some("en")),
            (&["de", "fr"], None, None),
        ] {
            let mut fake = Fake::default();
            let opts = JobOptions {
                lang: asked.map(str::to_owned),
                ..JobOptions::default()
            };
            let t = run(&mut fake, known, false, &opts);
            assert_eq!(
                fake.told[0].language.as_deref(),
                told,
                "{known:?} {asked:?}"
            );
            assert_eq!(t.lang, told.unwrap_or("und"));
        }
    }

    #[test]
    fn hints_go_only_to_a_model_that_uses_them() {
        let opts = JobOptions {
            hints: vec!["Istio".into()],
            ..JobOptions::default()
        };
        for hints in [true, false] {
            let mut fake = Fake::default();
            let t = run(&mut fake, &["en"], hints, &opts);
            assert_eq!(t.hints_used, hints);
            assert_eq!(!fake.told[0].hints.is_empty(), hints);
        }
    }

    #[test]
    fn a_recording_without_speech_never_reaches_the_model() {
        let mut fake = Fake {
            speech: Some(Vec::new()),
            ..Fake::default()
        };
        let opts = JobOptions {
            trim_silence: true,
            ..JobOptions::default()
        };
        let t = run(&mut fake, &["en"], false, &opts);
        assert_eq!((t.raw.as_str(), t.speech_ms), ("", Some(0)));
        assert!(fake.told.is_empty());
    }

    /// The words come whole, but a stretch of speech without any is still heard again.
    #[test]
    fn a_model_that_cuts_by_itself_is_heard_again_only_where_it_wrote_nothing() {
        const S: usize = 16_000;
        let word = |at: usize| Said {
            text: format!("w{}", at / S),
            at,
            join: false,
        };
        let all: Vec<Said> = (0..90).map(|s| word(s * S)).collect();
        let hole: Vec<Said> = (all.iter())
            .filter(|w| !(20 * S..60 * S).contains(&w.at))
            .cloned()
            .collect();
        for (long, again) in [(all, false), (hole, true)] {
            let mut fake = Fake {
                speech: Some(vec![(0, 4 * S)]),
                long: Some(long),
                ..Fake::default()
            };
            let languages = ["en".to_owned()];
            let able = Able {
                languages: &languages,
                hints: false,
            };
            let t = transcribe(
                &RefCell::new(&mut fake),
                able,
                &vec![1; 90 * S],
                &JobOptions::default(),
                &|| false,
            )
            .expect("job");
            assert!(t.raw.starts_with("w0 w1 ") && t.raw.ends_with(" w89"));
            assert_eq!(t.raw.contains(" word "), again, "{}", t.raw);
            assert_eq!(!fake.told.is_empty(), again);
        }
    }
}
