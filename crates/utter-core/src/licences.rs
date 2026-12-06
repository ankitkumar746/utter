//! Which model licences the user has accepted (spec 7: asked once per model), kept in
//! `state/licences.json`.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths::UtterHome;
use crate::statefile::{read_capped, write_atomic};

const MAX_FILE_BYTES: u64 = 16 * 1024;

/// Accepted licences, by model-list ID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    /// IDs whose licence was accepted.
    pub ids: Vec<String>,
}

impl Accepted {
    /// Whether `id`'s licence was accepted.
    pub fn has(&self, id: &str) -> bool {
        self.ids.iter().any(|i| i == id)
    }

    /// Records `id` as accepted.
    pub fn add(&mut self, id: &str) {
        if !self.has(id) {
            self.ids.push(id.to_owned());
            self.ids.sort();
        }
    }
}

/// The acceptance file.
pub fn path(home: &UtterHome) -> PathBuf {
    home.state_dir().join("licences.json")
}

/// Reads acceptances; missing or damaged reads as none.
pub fn load(path: &Path) -> Accepted {
    read_capped(path, MAX_FILE_BYTES)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes acceptances (0600, atomically).
pub fn save(path: &Path, accepted: &Accepted) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(accepted).map_err(io::Error::other)?;
    write_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_once_and_kept() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("licences.json");
        let mut a = load(&p);
        assert!(!a.has("m"));
        a.add("m");
        a.add("m");
        save(&p, &a).expect("save");
        let back = load(&p);
        assert!(back.has("m"));
        assert_eq!(back.ids.len(), 1);
    }
}
