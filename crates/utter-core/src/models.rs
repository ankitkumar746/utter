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
    /// Languages (speech models).
    pub languages: &'static [&'static str],
    /// Whether it uses vocabulary hints.
    pub hints: bool,
    /// Memory in use while this model is loaded, in MB, rounded up: the graphics
    /// memory it holds (macOS counts it as wired, not in the worker's footprint) plus the
    /// worker's peak footprint. Measured 2026-12-06 (blueprints research note).
    pub memory_mb: u32,
    /// The part of `memory_mb` the graphics processor holds while loaded (wired memory,
    /// not in the worker's footprint), in MB. Measured 2026-12-06.
    pub graphics_mb: u32,
    /// Engine versions it was tested with (`utter_engine::ENGINE_VERSION`).
    pub engines: &'static [&'static str],
    /// Words wrong per thousand on the public golden clips (`just golden`; 14 is 1.4%),
    /// with the first engine in `engines`; `None` until measured. Measured 2026-12-07.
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
const ENGINES: &[&str] = &["transcribe-cpp 0.5.1"];
const VAD_COMMIT: &str = "9ffd54a1e1ee413ddf265af9913beaf518d1639b";

/// Every listed file. The first speech model is the default.
pub const LIST: &[Entry] = &[
    Entry {
        id: "parakeet-unified-en-0.6b-Q8_0",
        kind: Kind::Speech,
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
        memory_mb: 1000,
        graphics_mb: 740,
        engines: ENGINES,
        words_wrong_per_mille: Some(14),
    },
    Entry {
        id: "parakeet-unified-en-0.6b-Q4_K_M",
        kind: Kind::Speech,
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
        memory_mb: 720,
        graphics_mb: 460,
        engines: ENGINES,
        words_wrong_per_mille: Some(13),
    },
    Entry {
        id: "silero-vad-v6.2.0",
        kind: Kind::SilenceDetector,
        file: "ggml-silero-v6.2.0.bin",
        repo: "ggml-org/whisper-vad",
        commit: VAD_COMMIT,
        path: "ggml-silero-v6.2.0.bin",
        size: 885_098,
        sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
        licence: "MIT",
        licence_url: "https://github.com/snakers4/silero-vad/blob/master/LICENSE",
        languages: &[],
        hints: false,
        memory_mb: 0,
        graphics_mb: 0,
        engines: ENGINES,
        words_wrong_per_mille: None,
    },
];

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

/// The silence detector.
pub fn silence_detector() -> &'static Entry {
    LIST.iter()
        .find(|e| e.kind == Kind::SilenceDetector)
        .expect("the list has a silence detector")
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
                assert_eq!(
                    e.file,
                    format!("{}.gguf", e.id),
                    "speech files are <id>.gguf"
                );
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
    fn lookups() {
        assert_eq!(default_model().id, "parakeet-unified-en-0.6b-Q8_0");
        assert_eq!(silence_detector().file, "ggml-silero-v6.2.0.bin");
        assert_eq!(find("silero-vad-v6.2.0"), Some(silence_detector()));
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
