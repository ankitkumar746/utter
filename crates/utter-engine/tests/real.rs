//! Real-model tests: the transcribe.cpp engine with the installed model.
//!
//! Run with `just test-model` (one at a time; they load a 731 MB model). The speech is
//! made on this Mac with `say` at test time and never stored in the repo.
//! `UTTER_TEST_MODEL` and `UTTER_TEST_VAD` override the model files.

#![cfg(feature = "real-engine")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use utter_engine::transcribe_cpp::TranscribeCpp;
use utter_engine::{Engine, EngineError, JobOptions, LoadSpec};

const SENTENCE: &str = "The quick brown fox jumps over the lazy dog near the old stone bridge";

fn models() -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME");
    PathBuf::from(home).join(".utter/models")
}

fn model_path() -> PathBuf {
    std::env::var_os("UTTER_TEST_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| models().join("parakeet-unified-en-0.6b-Q8_0.gguf"))
}

fn vad_path() -> Option<PathBuf> {
    let path = std::env::var_os("UTTER_TEST_VAD")
        .map(PathBuf::from)
        .unwrap_or_else(|| models().join("ggml-silero-v6.2.0.bin"));
    path.exists().then_some(path)
}

fn spec(vad: Option<PathBuf>) -> LoadSpec {
    let path = model_path();
    assert!(
        path.exists(),
        "real-model tests need {}; see docs/development.md",
        path.display()
    );
    LoadSpec {
        model_id: "parakeet-unified-en-0.6b-Q8_0".parse().expect("id"),
        model_path: path,
        vad_path: vad,
        model_check: None,
        vad_check: None,
        on_cpu: false,
    }
}

/// `say` into a file. It normally takes about a second, but once in a while macOS never
/// answers it: then it is ended and tried again.
fn say(aiff: &Path, text: &str) {
    for _ in 0..3 {
        let mut say = Command::new("/usr/bin/say")
            .arg("-o")
            .arg(aiff)
            .arg(text)
            .spawn()
            .expect("say");
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if let Some(status) = say.try_wait().expect("say") {
                assert!(status.success());
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        say.kill().expect("end say");
        say.wait().expect("end say");
    }
    panic!("`say` did not answer three times");
}

/// Speaks `text` with `say` and returns 16 kHz mono 16-bit samples.
fn speak(text: &str) -> Vec<i16> {
    let dir = tempfile::tempdir().expect("tempdir");
    let aiff = dir.path().join("s.aiff");
    let wav = dir.path().join("s.wav");
    say(&aiff, text);
    let ok = Command::new("/usr/bin/afconvert")
        .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
        .arg(&aiff)
        .arg(&wav)
        .status()
        .expect("afconvert");
    assert!(ok.success());
    let bytes = std::fs::read(&wav).expect("wav");
    let range = utter_core::wav::parse_wav_range(&bytes).expect("parse").pcm;
    bytes[range]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

use utter_core::wer::wer;

/// Loads, showing the engine's own message on failure (tests only; never shown by utter).
fn load(engine: &mut TranscribeCpp, spec: &LoadSpec) -> utter_engine::EngineInfo {
    engine
        .load(spec)
        .unwrap_or_else(|e| panic!("load failed: {}", e.text().as_str()))
}

fn opts(trim: bool) -> JobOptions {
    JobOptions {
        trim_silence: trim,
        ..JobOptions::default()
    }
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn real_engine_transcribes_on_metal() {
    let mut engine = TranscribeCpp::new();
    let info = load(&mut engine, &spec(None));
    assert_eq!(info.languages, vec!["en".to_owned()]);
    let backend = engine.backend().unwrap_or_default().to_lowercase();
    assert!(
        backend.starts_with("mtl") || backend == "metal",
        "the GPU must be used, got {backend:?}"
    );
    let t = engine
        .transcribe(&speak(SENTENCE), &opts(false))
        .expect("transcribe");
    let e = wer(SENTENCE, &t.raw);
    assert!(e <= 0.15, "WER {e:.2} for {:?}", t.raw);
    assert_eq!(t.lang, "en");
    assert_eq!(t.speech_ms, None, "not trimmed");
    assert!(!t.incomplete);
}

/// The samples of one of the public golden clips.
fn clip(name: &str) -> Vec<i16> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/public");
    let wav = std::fs::read(dir.join(name)).expect("golden clip");
    let range = utter_core::wav::parse_wav_range(&wav).expect("wav").pcm;
    wav[range]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

/// Where voices change, the model sometimes writes nothing for a whole piece (6 of the
/// first 10 pieces of this recording). Such a piece must be heard again in shorter ones.
#[test]
#[ignore = "needs the installed model and the silence detector; run with `just test-model`"]
fn two_voices_taking_turns_lose_no_stretch_of_text() {
    const S: usize = 16_000;
    let voices = [clip("4992-23283-long.wav"), clip("1995-1836-0004.wav")];
    let mut at = [0, 0];
    let mut turns = Vec::new();
    for (i, secs) in [7, 4, 11, 3, 8, 6].into_iter().cycle().take(18).enumerate() {
        let voice = &voices[i % 2];
        let from = &mut at[i % 2];
        if *from + secs * S > voice.len() {
            *from = 0;
        }
        turns.push(&voice[*from..*from + secs * S]);
        *from += secs * S;
    }
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(vad_path()));
    assert!(engine.has_silence_detector());
    let mut whole = Vec::new();
    let mut expected = 0;
    for turn in turns {
        let alone = engine.transcribe(turn, &opts(false)).expect("one turn");
        expected += alone.raw.split_whitespace().count();
        whole.extend_from_slice(turn);
        whole.resize(whole.len() + S * 35 / 100, 0);
    }
    for trim in [true, false] {
        let t = engine.transcribe(&whole, &opts(trim)).expect("whole");
        let words = t.raw.split_whitespace().count();
        assert!(
            words * 100 >= expected * 85,
            "trim {trim}: {words} of {expected} words"
        );
        assert!(!t.incomplete, "trim {trim}: the engine never stopped early");
        // A short piece can stay without text the second time too. It is then listed, and
        // there really are words in it.
        let mut listed = 0;
        for gap in &t.gaps {
            let [from, to] = [gap.start_ms, gap.end_ms].map(|ms| ms as usize * S / 1000);
            listed += to - from;
            let alone = engine
                .transcribe(&whole[from..to], &opts(false))
                .expect("a gap");
            assert!(
                !alone.raw.trim().is_empty(),
                "trim {trim}: no words in {gap:?}"
            );
        }
        assert!(listed * 10 < whole.len(), "trim {trim}: {:?}", t.gaps);
        // This model stays silent once when nothing is trimmed (65 to 68 s). A newer model that
        // does not needs another recording here.
        assert!(trim || listed > 0, "the lost words are listed");
    }
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn silence_gives_empty_text() {
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(vad_path()));
    let t = engine
        .transcribe(&vec![0i16; 16_000 * 5], &opts(true))
        .expect("transcribe");
    assert_eq!(t.raw.trim(), "");
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn language_hints_the_model_does_not_list_are_not_errors() {
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(None));
    let audio = speak("hello there");
    for lang in ["en", "en-US", "de"] {
        let o = JobOptions {
            lang: Some(lang.into()),
            ..JobOptions::default()
        };
        let t = engine.transcribe(&audio, &o).expect(lang);
        assert_eq!(t.lang, "en", "{lang}");
    }
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn not_a_model_file_fails_to_load() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bogus = dir.path().join("bogus.gguf");
    std::fs::write(&bogus, b"not a model").expect("write");
    let mut engine = TranscribeCpp::new();
    let mut s = spec(None);
    s.model_path = bogus;
    assert!(matches!(engine.load(&s), Err(EngineError::Load(_))));
}

#[test]
#[ignore = "needs the installed model and the silence detector; run with `just test-model`"]
fn trimming_removes_leading_silence_and_keeps_the_words() {
    let Some(vad) = vad_path() else {
        panic!("needs ~/.utter/models/ggml-silero-v6.2.0.bin");
    };
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(Some(vad)));
    assert!(engine.has_silence_detector());
    let speech = speak(SENTENCE);
    let mut padded = vec![0i16; 16_000 * 5];
    padded.extend_from_slice(&speech);
    let t = engine.transcribe(&padded, &opts(true)).expect("transcribe");
    let speech_ms = t.speech_ms.expect("trimmed");
    assert!(speech_ms < 5_000 + speech.len() as u64 / 16, "{speech_ms}");
    let e = wer(SENTENCE, &t.raw);
    assert!(e <= 0.15, "WER {e:.2} for {:?}", t.raw);
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn missing_silence_detector_means_untrimmed_not_an_error() {
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(Some("/nonexistent/vad.bin".into())));
    assert!(!engine.has_silence_detector());
    let t = engine
        .transcribe(&speak("hello there"), &opts(true))
        .expect("transcribe");
    assert_eq!(t.speech_ms, None);
    assert!(!t.raw.is_empty());
}

#[test]
fn wer_helper_counts_edits() {
    assert!(wer("a b c", "a b c") < f64::EPSILON);
    assert!((wer("a b c d", "a x c") - 0.5).abs() < f64::EPSILON);
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn corrupt_silence_detector_means_untrimmed_not_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bad = dir.path().join("vad.bin");
    std::fs::write(&bad, b"lmgg\x0a\0\0\0 definitely not a model").expect("write");
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(Some(bad)));
    assert!(!engine.has_silence_detector());
    let t = engine
        .transcribe(&speak("hello there"), &opts(true))
        .expect("transcribe");
    assert_eq!(t.speech_ms, None);
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn very_short_and_noise_clips_do_not_break_the_engine() {
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(vad_path()));
    for len in [1usize, 160, 1_600, 8_000] {
        for trim in [false, true] {
            match engine.transcribe(&vec![0i16; len], &opts(trim)) {
                // Untrimmed, a fraction of a second of silence can come back as one
                // stray word ("I"); trimmed (the default), it must be empty.
                Ok(t) if trim => assert!(t.raw.trim().is_empty(), "{len}: {:?}", t.raw),
                Ok(t) => assert!(t.raw.split_whitespace().count() <= 1, "{len}: {:?}", t.raw),
                Err(EngineError::BadAudio(_)) => {}
                Err(e) => panic!("{len} samples: {}", e.text().as_str()),
            }
        }
    }
    // Five seconds of loud white noise (a fixed generator, so the test repeats).
    let mut x: u32 = 1;
    let noise: Vec<i16> = (0..16_000 * 5)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 16) as i16 / 2
        })
        .collect();
    for trim in [false, true] {
        let t = engine.transcribe(&noise, &opts(trim)).expect("noise");
        assert!(t.raw.split_whitespace().count() <= 5, "{trim}: {:?}", t.raw);
    }
    // The engine still works afterwards.
    let t = engine
        .transcribe(&speak(SENTENCE), &opts(false))
        .expect("after");
    assert!(wer(SENTENCE, &t.raw) <= 0.15, "{:?}", t.raw);
}

/// With a check, the model loads only while the file matches what utter verified (it
/// is compared before and after the load); a file that no longer matches is refused.
#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn a_checked_model_loads_only_while_it_matches_the_record() {
    use std::os::unix::fs::MetadataExt;
    let mut s = spec(vad_path());
    let check = |p: &std::path::Path| {
        let m = std::fs::metadata(p).expect("meta");
        utter_core::verified::FileCheck {
            size: m.size(),
            mtime: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            ino: m.ino(),
        }
    };
    s.model_check = Some(check(&s.model_path));
    s.vad_check = s.vad_path.as_deref().map(check);
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &s);
    let t = engine
        .transcribe(&speak(SENTENCE), &opts(true))
        .expect("transcribe");
    let e = wer(SENTENCE, &t.raw);
    assert!(e <= 0.15, "WER {e:.2} for {:?}", t.raw);

    let mut wrong = s.clone();
    wrong.model_check = wrong.model_check.map(|c| utter_core::verified::FileCheck {
        size: c.size + 1,
        ..c
    });
    assert!(
        engine.load(&wrong).is_err(),
        "a file that no longer matches is refused"
    );
}

/// Feeds a recording to a live job in 100 ms pieces, as the microphone would, and keeps
/// every text the engine reports.
struct Replay {
    pieces: std::vec::IntoIter<Vec<i16>>,
    texts: Vec<String>,
}

impl utter_engine::LiveIo for Replay {
    fn next(&mut self) -> Result<utter_engine::LiveInput, EngineError> {
        Ok(match self.pieces.next() {
            Some(piece) => utter_engine::LiveInput::Audio(piece),
            None => utter_engine::LiveInput::Finish,
        })
    }
    fn text(&mut self, text: &str) {
        self.texts.push(text.to_owned());
    }
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn live_transcription_streams_a_public_clip_in_100_ms_pieces() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/public");
    let wav = std::fs::read(dir.join("121-127105-0000.wav")).expect("golden clip");
    let range = utter_core::wav::parse_wav_range(&wav).expect("wav").pcm;
    let samples: Vec<i16> = wav[range]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    let reference = utter_core::wer::Reference::parse(
        "IT WAS THIS OBSERVATION THAT DREW FROM DOUGLAS NOT IMMEDIATELY BUT LATER IN THE \
         EVENING A REPLY THAT HAD THE INTERESTING CONSEQUENCE TO WHICH I CALL ATTENTION",
    )
    .expect("reference");

    let mut engine = TranscribeCpp::new();
    let info = load(&mut engine, &spec(None));
    assert!(info.supports_streaming, "this model streams");
    let mut io = Replay {
        pieces: samples
            .chunks(1600)
            .map(<[i16]>::to_vec)
            .collect::<Vec<_>>()
            .into_iter(),
        texts: Vec::new(),
    };
    let job = JobOptions {
        hints: vec!["ignored while streaming".into()],
        trim_silence: true,
        ..JobOptions::default()
    };
    let end = engine.live(&job, &mut io).expect("live");
    let utter_engine::LiveEnd::Finished(t) = end else {
        panic!("expected a finished job");
    };

    assert!(
        !io.texts.is_empty(),
        "text appeared while the audio was fed"
    );
    for pair in io.texts.windows(2) {
        assert_ne!(pair[0], pair[1], "a repeat is not reported");
        assert!(
            pair[1].starts_with(&pair[0]),
            "the text only grows: {:?} then {:?}",
            pair[0].len(),
            pair[1].len()
        );
    }
    let score = reference.score(&t.raw);
    assert!(
        score.errors <= 2,
        "{} errors in {} words: {:?}",
        score.errors,
        score.words,
        t.raw
    );
    assert!(!t.hints_used, "hints are not used while streaming");
    assert_eq!(t.speech_ms, None, "silence is not trimmed while streaming");
    assert_eq!(t.lang, "en");
}

/// Five minutes (the longest dictation) of the public clips, one after another.
fn five_minutes() -> Vec<i16> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/public");
    let mut clips: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("golden clips")
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "wav"))
        .collect();
    clips.sort();
    let mut all = Vec::new();
    for path in clips.iter().cycle() {
        let wav = std::fs::read(path).expect("clip");
        let range = utter_core::wav::parse_wav_range(&wav).expect("wav").pcm;
        all.extend(
            wav[range]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b)),
        );
        if all.len() >= 4_800_000 {
            break;
        }
    }
    all.truncate(4_800_000);
    all
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn live_transcription_keeps_up_for_five_minutes() {
    let samples = five_minutes();
    let mut engine = TranscribeCpp::new();
    load(&mut engine, &spec(None));
    let mut io = Replay {
        pieces: samples
            .chunks(1600)
            .map(<[i16]>::to_vec)
            .collect::<Vec<_>>()
            .into_iter(),
        texts: Vec::new(),
    };
    let start = std::time::Instant::now();
    let end = engine.live(&JobOptions::default(), &mut io).expect("live");
    let took = start.elapsed();
    assert!(matches!(end, utter_engine::LiveEnd::Finished(ref t) if t.raw.len() > 1000));
    eprintln!("live: 300 s of speech in {:.1} s", took.as_secs_f32());
    assert!(took.as_secs() < 200, "fell behind: {took:?}");
}

/// The public clips one after another, whole, for as long as they fit in five minutes; and
/// their published text.
fn whole_clips() -> (Vec<i16>, utter_core::wer::Reference) {
    let list = include_str!("../../../tests/golden/public/clips.toml");
    let quoted = |line: &str, key: &str| {
        let value = line.strip_prefix(key)?.strip_prefix(" = \"")?;
        Some(value.strip_suffix('"')?.to_owned())
    };
    let names = list.lines().filter_map(|l| quoted(l, "name"));
    let texts = list.lines().filter_map(|l| quoted(l, "text"));
    let (mut samples, mut text) = (Vec::new(), String::new());
    for (name, words) in names.zip(texts) {
        let more = clip(&format!("{name}.wav"));
        if samples.len() + more.len() > 4_800_000 {
            break;
        }
        samples.extend(more);
        text += &words;
        text.push(' ');
    }
    assert!(samples.len() > 3_200_000, "more than 200 s");
    let reference = utter_core::wer::Reference::parse(&text).expect("reference");
    (samples, reference)
}

/// The list's other models, as the worker runs them: each one that is in the models folder
/// (`UTTER_TEST_MODELS`, else the installed one) does what the list says of it.
#[test]
#[ignore = "needs installed models; run with `just test-model`"]
fn every_other_model_that_is_here_does_what_the_list_says() {
    use utter_core::models::{self, Kind};
    let folder = std::env::var_os("UTTER_TEST_MODELS").map_or_else(models, PathBuf::from);
    let (long, reference) = whole_clips();
    let sentence = speak(SENTENCE);
    let others = models::LIST
        .iter()
        .filter(|e| e.kind == Kind::Speech && *e != models::default_model());
    for e in others {
        let silence = models::silence_for(models::LIST, e).expect("listed");
        let (model, vad) = (folder.join(e.file), folder.join(silence.file));
        if !model.exists() || !vad.exists() {
            eprintln!("{}: not here, not tested", e.id);
            continue;
        }
        let mut engine = utter_engine::real::Real::new();
        let spec = LoadSpec {
            model_id: e.id.parse().expect("id"),
            model_path: model,
            vad_path: Some(vad),
            model_check: None,
            vad_check: None,
            on_cpu: e.on_cpu,
        };
        let info = (engine.load(&spec))
            .unwrap_or_else(|why| panic!("{}: load failed: {}", e.id, why.text().as_str()));
        assert_eq!(info.supports_streaming, e.live, "{}", e.id);
        assert_eq!(info.supports_hints, e.hints, "{}", e.id);
        let on_cpu = info.backend == Some(utter_core::types::Backend::Cpu);
        assert_eq!(on_cpu, e.on_cpu, "{}", e.id);
        for language in e.languages {
            assert!(
                info.languages.iter().any(|l| l == language),
                "{}: {language} is not in {:?}",
                e.id,
                info.languages
            );
        }

        let quiet = (engine.transcribe(&vec![0i16; 16_000 * 5], &opts(true))).expect("silence");
        assert_eq!(quiet.raw.trim(), "", "{}", e.id);
        let t = engine.transcribe(&sentence, &opts(true)).expect("sentence");
        let wrong = wer(SENTENCE, &t.raw);
        assert!(wrong <= 0.2, "{}: {wrong:.2} for {:?}", e.id, t.raw);
        // Cut off in the middle of a sentence: no dots for what was not said.
        let cut = &sentence[..sentence.len() / 2];
        let t = engine
            .transcribe(cut, &opts(true))
            .expect("half a sentence");
        assert!(!t.raw.contains("..."), "{}: {:?}", e.id, t.raw);

        let start = Instant::now();
        let t = engine.transcribe(&long, &opts(true)).expect("long");
        let score = reference.score(&t.raw);
        eprintln!(
            "{}: {} s of speech in {:.1} s, {} of {} words wrong",
            e.id,
            long.len() / 16_000,
            start.elapsed().as_secs_f32(),
            score.errors,
            score.words
        );
        assert!(!t.incomplete, "{}", e.id);
        assert!(t.gaps.is_empty(), "{}: {:?}", e.id, t.gaps);
        let dots = t.raw.matches("...").count();
        assert_eq!(dots, 0, "{}: dots nobody said", e.id);
        assert!(score.rate() < 0.08, "{}: {:.3}", e.id, score.rate());

        if e.live {
            let pieces: Vec<_> = sentence.chunks(1600).map(<[i16]>::to_vec).collect();
            let mut io = Replay {
                pieces: pieces.into_iter(),
                texts: Vec::new(),
            };
            let end = engine.live(&JobOptions::default(), &mut io).expect("live");
            let utter_engine::LiveEnd::Finished(t) = end else {
                panic!("{}: expected a finished job", e.id);
            };
            let wrong = wer(SENTENCE, &t.raw);
            assert!(wrong <= 0.3, "{}: live {wrong:.2} for {:?}", e.id, t.raw);
        }
    }
}
