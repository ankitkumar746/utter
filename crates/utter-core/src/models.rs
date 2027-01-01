//! The model list compiled into utter (spec 7): every model utter may download and load,
//! pinned to an exact upstream commit, size and SHA-256. New models arrive with utter
//! updates, after being tested with the pinned engine.

use crate::types::ModelId;

/// What a listed file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A speech model, chosen with `model = "<id>"`.
    Speech,
    /// The silence detector used for trimming; downloaded with any speech model.
    SilenceDetector,
}

/// One listed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// The ID people and settings use.
    pub id: &'static str,
    /// What it is.
    pub kind: Kind,
    /// Its name as people say it: "Parakeet Unified".
    pub name: &'static str,
    /// What it is good at and what it cannot do, in a line or two (speech models).
    pub about: &'static str,
    /// Its file name in `models/`.
    pub file: &'static str,
    /// The Hugging Face repository.
    pub repo: &'static str,
    /// The exact upstream commit (40 hex digits), so a later upstream change cannot swap
    /// the file under the same name.
    pub commit: &'static str,
    /// The file's path in the repository.
    pub path: &'static str,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lower-case hex.
    pub sha256: &'static str,
    /// Licence name, shown before download.
    pub licence: &'static str,
    /// Where to read the licence.
    pub licence_url: &'static str,
    /// The languages utter is tested with it in (speech models). Some know more of them: an
    /// app that asks for one of those gets it.
    pub languages: &'static [&'static str],
    /// Whether it uses vocabulary hints.
    pub hints: bool,
    /// Whether it can show words while the user speaks.
    pub live: bool,
    /// The ID of the silence detector that works with it (speech models).
    pub silence: Option<&'static str>,
    /// Whether it does not load without its silence detector.
    pub needs_silence: bool,
    /// Whether it runs on the processor, not the graphics processor. For any other model that
    /// means something is wrong.
    pub on_cpu: bool,
    /// Whether setup offers it. The others are in the list and in the window's settings.
    pub in_setup: bool,
    /// Memory in use while this model is loaded, in MB, rounded up: the graphics
    /// memory it holds (macOS counts it as wired, not in the worker's footprint) plus the
    /// worker's peak footprint. Measured with `just golden` (blueprints research notes).
    pub memory_mb: u32,
    /// The part of `memory_mb` the graphics processor holds while loaded (wired memory,
    /// not in the worker's footprint), in MB.
    pub graphics_mb: u32,
    /// Engine versions it was tested with (`utter_engine::ENGINE_VERSION`).
    pub engines: &'static [&'static str],
    /// Words wrong per thousand on the public golden clips (`just golden`; 13 is 1.3%),
    /// with the first engine in `engines`; `None` until measured.
    pub words_wrong_per_mille: Option<u16>,
}

impl Entry {
    /// The download address: the file at the pinned commit, over HTTPS.
    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.commit, self.path
        )
    }

    /// Its ID as a [`ModelId`].
    pub fn model_id(&self) -> ModelId {
        self.id.parse().expect("listed ids are valid")
    }
}

const PARAKEET_REPO: &str = "handy-computer/parakeet-unified-en-0.6b-gguf";
const PARAKEET_COMMIT: &str = "843b1b175ace04f5a89d379c79e2518c0d065b25";
const PARAKEET_LICENCE: &str = "NVIDIA Open Model License";
const APACHE: &str = "Apache License 2.0";
const ENGINES: &[&str] = &["transcribe-cpp 0.6.0, tinyasr 10"];
/// The silence detector of transcribe.cpp's models, and TinyASR's.
const SILENCE: &str = "silero-vad-v6.2.0";
const TINY_SILENCE: &str = "silero-vad-onnx";
const SILENCE_LICENCE: &str = "https://github.com/snakers4/silero-vad/blob/master/LICENSE";
const TINY_REPO: &str = "TelegramMessenger/TinyASR";
const TINY_COMMIT: &str = "e536ec4abc61625b162a37275b9bdb6b23c1cc5d";
const VAD_COMMIT: &str = "9ffd54a1e1ee413ddf265af9913beaf518d1639b";

/// Every listed file. The first speech model is the default.
pub const LIST: &[Entry] = &[
    Entry {
        id: "parakeet-unified-en-0.6b-Q8_0",
        kind: Kind::Speech,
        name: "Parakeet Unified",
        about: "Can show words while you speak, and use word hints.",
        file: "parakeet-unified-en-0.6b-Q8_0.gguf",
        repo: PARAKEET_REPO,
        commit: PARAKEET_COMMIT,
        path: "parakeet-unified-en-0.6b-Q8_0.gguf",
        size: 731_357_568,
        sha256: "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
        licence: PARAKEET_LICENCE,
        licence_url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/blob/843b1b175ace04f5a89d379c79e2518c0d065b25/LICENSE",
        languages: &["en"],
        hints: true,
        live: true,
        silence: Some(SILENCE),
        needs_silence: false,
        on_cpu: false,
        in_setup: true,
        memory_mb: 1000,
        graphics_mb: 740,
        engines: ENGINES,
        words_wrong_per_mille: Some(13),
    },
    Entry {
        id: "parakeet-unified-en-0.6b-Q4_K_M",
        kind: Kind::Speech,
        name: "Parakeet Unified, small",
        about: "Can show words while you speak, and use word hints.",
        file: "parakeet-unified-en-0.6b-Q4_K_M.gguf",
        repo: PARAKEET_REPO,
        commit: PARAKEET_COMMIT,
        path: "parakeet-unified-en-0.6b-Q4_K_M.gguf",
        size: 477_274_496,
        sha256: "a8bf3de2b393bd14ead5a858c3748d5e3b07a20fdeabdd3b498fba4f463fa929",
        licence: PARAKEET_LICENCE,
        licence_url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/blob/843b1b175ace04f5a89d379c79e2518c0d065b25/LICENSE",
        languages: &["en"],
        hints: true,
        live: true,
        silence: Some(SILENCE),
        needs_silence: false,
        on_cpu: false,
        in_setup: false,
        memory_mb: 720,
        graphics_mb: 460,
        engines: ENGINES,
        words_wrong_per_mille: Some(13),
    },
    Entry {
        id: "cohere-transcribe-2.0-nano-Q8_0",
        kind: Kind::Speech,
        name: "Cohere Transcribe 2 Nano",
        about: "Better punctuation. No live words, no word hints.",
        file: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        repo: "handy-computer/cohere-transcribe-2.0-nano-gguf",
        commit: "e964315c3683c5c767418452ccce0819f455ac11",
        path: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        size: 527_797_280,
        sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
        licence: APACHE,
        licence_url: "https://www.apache.org/licenses/LICENSE-2.0",
        languages: &["en"],
        hints: false,
        live: false,
        silence: Some(SILENCE),
        needs_silence: false,
        on_cpu: false,
        in_setup: true,
        memory_mb: 800,
        graphics_mb: 514,
        engines: ENGINES,
        words_wrong_per_mille: Some(14),
    },
    Entry {
        id: "granite-speech-5.0-470m-turboctc-Q8_0",
        kind: Kind::Speech,
        name: "Granite Speech 5",
        about: "Writes no punctuation. No live words, no word hints.",
        file: "granite-speech-5.0-470m-turboctc-Q8_0.gguf",
        repo: "handy-computer/granite-speech-5.0-470m-turboctc-gguf",
        commit: "0cf5be9f4bcd479989e6a24d142094d34d552daa",
        path: "granite-speech-5.0-470m-turboctc-Q8_0.gguf",
        size: 505_606_496,
        sha256: "0408fe0b33be19af5be423d8ba6b43768608b6f065e1ac97b78c84b55c140738",
        licence: APACHE,
        licence_url: "https://huggingface.co/handy-computer/granite-speech-5.0-470m-turboctc-gguf/blob/0cf5be9f4bcd479989e6a24d142094d34d552daa/LICENSE",
        languages: &["en"],
        hints: false,
        live: false,
        silence: Some(SILENCE),
        needs_silence: false,
        on_cpu: false,
        in_setup: true,
        memory_mb: 800,
        graphics_mb: 482,
        engines: ENGINES,
        words_wrong_per_mille: Some(35),
    },
    Entry {
        id: "tinyasr-en-ru-uk",
        kind: Kind::Speech,
        name: "TinyASR",
        about: "Small and light, but gets more words wrong. Live words and word hints work.",
        file: "tinyasr-en-ru-uk.tzf.gz",
        repo: TINY_REPO,
        commit: TINY_COMMIT,
        path: "models/en-ru-uk.tzf.gz",
        size: 33_400_935,
        sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
        licence: APACHE,
        licence_url: "https://huggingface.co/TelegramMessenger/TinyASR/blob/e536ec4abc61625b162a37275b9bdb6b23c1cc5d/LICENSE",
        languages: &["en"],
        hints: true,
        live: true,
        silence: Some(TINY_SILENCE),
        needs_silence: true,
        on_cpu: true,
        in_setup: true,
        memory_mb: 400,
        graphics_mb: 0,
        engines: ENGINES,
        words_wrong_per_mille: Some(41),
    },
    Entry {
        id: SILENCE,
        kind: Kind::SilenceDetector,
        name: "Silero VAD",
        about: "",
        file: "ggml-silero-v6.2.0.bin",
        repo: "ggml-org/whisper-vad",
        commit: VAD_COMMIT,
        path: "ggml-silero-v6.2.0.bin",
        size: 885_098,
        sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
        licence: "MIT",
        licence_url: SILENCE_LICENCE,
        languages: &[],
        hints: false,
        live: false,
        silence: None,
        needs_silence: false,
        on_cpu: false,
        in_setup: false,
        memory_mb: 0,
        graphics_mb: 0,
        engines: ENGINES,
        words_wrong_per_mille: None,
    },
    Entry {
        id: TINY_SILENCE,
        kind: Kind::SilenceDetector,
        name: "Silero VAD for TinyASR",
        about: "",
        file: "silero-vad-onnx.gz",
        repo: TINY_REPO,
        commit: TINY_COMMIT,
        path: "models/silero_vad.onnx.gz",
        size: 1_936_861,
        sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
        licence: "MIT",
        licence_url: SILENCE_LICENCE,
        languages: &[],
        hints: false,
        live: false,
        silence: None,
        needs_silence: false,
        on_cpu: false,
        in_setup: false,
        memory_mb: 0,
        graphics_mb: 0,
        engines: ENGINES,
        words_wrong_per_mille: None,
    },
];

/// Megabytes as Finder shows them (1,000,000 bytes, rounded).
pub fn mb(bytes: u64) -> u64 {
    bytes.saturating_add(500_000) / 1_000_000
}

/// The listed entry with this ID.
pub fn find(id: &str) -> Option<&'static Entry> {
    LIST.iter().find(|e| e.id == id)
}

/// The listed entry whose file name is `file`.
pub fn by_file(file: &str) -> Option<&'static Entry> {
    LIST.iter().find(|e| e.file == file)
}

/// The default speech model.
pub fn default_model() -> &'static Entry {
    LIST.iter()
        .find(|e| e.kind == Kind::Speech)
        .expect("the list has a speech model")
}

/// The silence detector in `list` that works with `model`.
pub fn silence_for<'a>(list: &'a [Entry], model: &Entry) -> Option<&'a Entry> {
    list.iter()
        .find(|e| e.kind == Kind::SilenceDetector && Some(e.id) == model.silence)
}

/// The speech models in `list` that setup offers, the recommended one first.
pub fn in_setup(list: &[Entry]) -> impl Iterator<Item = &Entry> {
    list.iter().filter(|e| e.kind == Kind::Speech && e.in_setup)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_hex(s: &str, len: usize) -> bool {
        s.len() == len
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    #[test]
    fn every_entry_is_pinned_and_complete() {
        for e in LIST {
            assert!(e.id.parse::<ModelId>().is_ok(), "{}", e.id);
            assert!(is_hex(e.commit, 40), "{}: commit", e.id);
            assert!(is_hex(e.sha256, 64), "{}: sha256", e.id);
            assert!(e.size > 0, "{}", e.id);
            assert!(e.url().starts_with("https://huggingface.co/"), "{}", e.id);
            assert!(e.licence_url.starts_with("https://"), "{}", e.id);
            assert!(!e.licence.is_empty() && !e.engines.is_empty(), "{}", e.id);
            assert!(
                !e.file.contains('/') && !e.file.starts_with('.'),
                "{}",
                e.id
            );
            if e.kind == Kind::Speech {
                // The worker picks the engine by how the name ends.
                let ending = if e.repo == TINY_REPO {
                    "tzf.gz"
                } else {
                    "gguf"
                };
                assert_eq!(e.file, format!("{}.{ending}", e.id));
                assert_eq!(e.on_cpu, e.repo == TINY_REPO, "{}", e.id);
                assert_eq!(e.needs_silence, e.repo == TINY_REPO, "{}", e.id);
                assert!(!e.name.is_empty() && !e.about.is_empty(), "{}", e.id);
                assert_eq!(e.on_cpu, e.graphics_mb == 0, "{}", e.id);
                assert!(!e.languages.is_empty() && e.memory_mb > 0, "{}", e.id);
            }
        }
    }

    #[test]
    fn ids_and_files_are_unique() {
        for (i, a) in LIST.iter().enumerate() {
            for b in &LIST[i + 1..] {
                assert_ne!(a.id, b.id);
                assert_ne!(a.file, b.file);
            }
        }
    }

    #[test]
    fn every_speech_model_has_the_silence_detector_of_its_own_engine() {
        for e in LIST.iter().filter(|e| e.kind == Kind::Speech) {
            let silence = silence_for(LIST, e).expect(e.id);
            assert_eq!(silence.repo == TINY_REPO, e.repo == TINY_REPO, "{}", e.id);
            assert_eq!(silence.engines, e.engines, "{}", e.id);
        }
        let silence = find("silero-vad-v6.2.0").expect("listed");
        assert_eq!(silence.file, "ggml-silero-v6.2.0.bin");
        assert_eq!(silence_for(LIST, silence), None);
    }

    #[test]
    fn setup_offers_four_models_and_the_default_one_first() {
        let names: Vec<_> = in_setup(LIST).map(|e| e.name).collect();
        assert_eq!(
            names,
            [
                "Parakeet Unified",
                "Cohere Transcribe 2 Nano",
                "Granite Speech 5",
                "TinyASR"
            ]
        );
        assert_eq!(in_setup(LIST).next(), Some(default_model()));
    }

    #[test]
    fn sizes_are_rounded() {
        assert_eq!([527_797_280, 731_357_568, 499_999].map(mb), [528, 731, 0]);
    }

    #[test]
    fn lookups() {
        assert_eq!(default_model().id, "parakeet-unified-en-0.6b-Q8_0");
        assert_eq!(
            by_file("parakeet-unified-en-0.6b-Q8_0.gguf"),
            Some(default_model())
        );
        assert!(find("nope").is_none());
        assert_eq!(
            default_model().url(),
            "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/843b1b175ace04f5a89d379c79e2518c0d065b25/parakeet-unified-en-0.6b-Q8_0.gguf"
        );
    }
}
