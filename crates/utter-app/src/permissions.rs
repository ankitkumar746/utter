//! `~/.utter/state/permissions.json`: what macOS has granted the running utter
//! (microphone, Input Monitoring, Accessibility for posting ⌘V). Only the menu bar app can
//! ask macOS, so it writes the file at start and on every change; `utter doctor` and
//! `utter setup` read it, and trust it only for the daemon running now (same pid and
//! build). Anything else reads as unknown.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file's name in `state/`.
pub const FILE: &str = "permissions.json";

/// Read at most this much: the file is a few hundred bytes.
const MAX_BYTES: u64 = 4096;

/// One permission's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    /// macOS has not asked yet.
    NotAsked,
    /// Refused in System Settings.
    Denied,
    /// Blocked by a device policy.
    Restricted,
    /// Granted.
    Allowed,
    /// Not known (no running utter, or it could not tell).
    Unknown,
}

/// What the running utter has been granted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    /// The utter process that wrote the file.
    pub pid: u32,
    /// Its build, so a file from another build is not trusted.
    pub build: String,
    /// Recording from the microphone.
    pub microphone: Grant,
    /// Seeing the trigger key (Input Monitoring).
    pub input_monitoring: Grant,
    /// Pressing ⌘V for you (Accessibility).
    pub post_events: Grant,
}

impl Permissions {
    /// All unknown, for when there is nothing to trust.
    pub fn unknown(pid: u32, build: &str) -> Permissions {
        Permissions {
            pid,
            build: build.to_owned(),
            microphone: Grant::Unknown,
            input_monitoring: Grant::Unknown,
            post_events: Grant::Unknown,
        }
    }
}

/// The file in `state_dir`.
pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE)
}

/// Writes the file atomically, mode 0600.
pub fn write(state_dir: &Path, p: &Permissions) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(p).map_err(std::io::Error::other)?;
    utter_core::statefile::write_atomic(&path(state_dir), &bytes)
}

/// The grants of the daemon running now: `pid` and `build` must match the file's, or
/// every grant is unknown. A missing, linked, oversized or garbled file is unknown too;
/// its text is never shown.
pub fn read(state_dir: &Path, pid: u32, build: &str) -> Permissions {
    utter_core::statefile::read_capped(&path(state_dir), MAX_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Permissions>(&bytes).ok())
        .filter(|p| p.pid == pid && p.build == build)
        .unwrap_or_else(|| Permissions::unknown(pid, build))
}

/// The file a short-lived utter.app writes for `utter setup` (see [`write_check`]).
pub const CHECK_FILE: &str = "permissions-check.json";

#[derive(Serialize, Deserialize)]
struct Check {
    nonce: String,
    grants: Permissions,
}

/// Writes what a fresh utter.app sees, tagged with setup's `nonce` (0600, atomic).
pub fn write_check(state_dir: &Path, nonce: &str, p: &Permissions) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(&Check {
        nonce: nonce.to_owned(),
        grants: p.clone(),
    })
    .map_err(std::io::Error::other)?;
    utter_core::statefile::write_atomic(&state_dir.join(CHECK_FILE), &bytes)
}

/// Setup's check result, only if it carries `nonce`; the file is removed once read.
pub fn read_check(state_dir: &Path, nonce: &str) -> Option<Permissions> {
    let path = state_dir.join(CHECK_FILE);
    let check = utter_core::statefile::read_capped(&path, MAX_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Check>(&bytes).ok())
        .filter(|c| c.nonce == nonce)?;
    let _ = std::fs::remove_file(&path);
    Some(check.grants)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn sample() -> Permissions {
        Permissions {
            pid: 42,
            build: "b1".into(),
            microphone: Grant::Allowed,
            input_monitoring: Grant::Denied,
            post_events: Grant::NotAsked,
        }
    }

    #[test]
    fn a_written_file_reads_back_for_the_same_daemon_only() {
        let dir = tempfile::tempdir().expect("dir");
        write(dir.path(), &sample()).expect("write");
        assert_eq!(read(dir.path(), 42, "b1"), sample());
        let mode = std::fs::metadata(path(dir.path()))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            read(dir.path(), 43, "b1"),
            Permissions::unknown(43, "b1"),
            "other pid"
        );
        assert_eq!(
            read(dir.path(), 42, "b2"),
            Permissions::unknown(42, "b2"),
            "other build"
        );
    }

    #[test]
    fn missing_garbled_or_linked_files_are_unknown() {
        let dir = tempfile::tempdir().expect("dir");
        assert_eq!(read(dir.path(), 42, "b1"), Permissions::unknown(42, "b1"));
        std::fs::write(path(dir.path()), "not json").expect("garbage");
        assert_eq!(read(dir.path(), 42, "b1"), Permissions::unknown(42, "b1"));
        std::fs::remove_file(path(dir.path())).expect("rm");
        let real = dir.path().join("real.json");
        std::fs::write(&real, serde_json::to_vec(&sample()).expect("json")).expect("real");
        std::os::unix::fs::symlink(&real, path(dir.path())).expect("link");
        assert_eq!(
            read(dir.path(), 42, "b1"),
            Permissions::unknown(42, "b1"),
            "a link"
        );
    }

    #[test]
    fn grants_have_stable_names() {
        let json = serde_json::to_value(sample()).expect("json");
        assert_eq!(json["microphone"], "allowed");
        assert_eq!(json["input_monitoring"], "denied");
        assert_eq!(json["post_events"], "not_asked");
    }

    #[test]
    fn an_oversized_file_is_unknown() {
        let dir = tempfile::tempdir().expect("dir");
        let mut json = serde_json::to_vec(&sample()).expect("json");
        json.extend(std::iter::repeat_n(b' ', MAX_BYTES as usize));
        std::fs::write(path(dir.path()), json).expect("big");
        assert_eq!(read(dir.path(), 42, "b1"), Permissions::unknown(42, "b1"));
    }

    #[test]
    fn a_setup_check_is_read_only_with_its_nonce() {
        let dir = tempfile::tempdir().expect("dir");
        write_check(dir.path(), "n1", &sample()).expect("write");
        assert_eq!(read_check(dir.path(), "n2"), None, "another setup's");
        assert_eq!(read_check(dir.path(), "n1"), Some(sample()));
        assert_eq!(read_check(dir.path(), "n1"), None, "read once: removed");
    }
}
