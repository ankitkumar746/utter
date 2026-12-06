//! `utter models download`: fetches a listed file with macOS's `curl` (spec 17d, M5-a),
//! then checks its size and SHA-256 against the model list before it takes the file's
//! real name. This runs in the `utter` command the user types; the daemon never
//! connects out (spec 13).
//!
//! Safety (security review I8): pinned-commit URL; https only, also after redirects; the
//! size is capped while streaming; the temporary file lives in `models/`; free space is
//! checked first; one download at a time; a file already present is adopted by its hash
//! without downloading. Tests may point the download at `http://127.0.0.1` with
//! [`TEST_BASE_VAR`], never change the expected hash.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::models::Entry;
use crate::paths::UtterHome;
use crate::verified::{self, FileRecord};

/// The system curl (part of macOS).
const CURL: &str = "/usr/bin/curl";
/// Environment variable that points downloads at a local test server.
pub const TEST_BASE_VAR: &str = "UTTER_TEST_DOWNLOAD_BASE";
/// Room left free beyond the file itself.
const SPARE_BYTES: u64 = 200 << 20;

/// What a download did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Done {
    /// Already verified and unchanged; nothing to do.
    AlreadyVerified,
    /// The file was already there with the right hash; recorded without downloading.
    Adopted,
    /// Downloaded and verified.
    Downloaded,
}

/// Progress for the person waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Checking a file already present: bytes hashed so far.
    Checking(u64),
    /// Bytes received so far.
    Receiving(u64),
    /// Checking the received file: bytes hashed so far.
    Verifying(u64),
}

/// Why a download failed. Messages are for people.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// Another `utter models download` holds the lock.
    #[error("another `utter models download` is running; wait for it to finish")]
    Busy,
    /// Not enough free disk space.
    #[error("not enough free disk space: {need_mb} MB needed, {free_mb} MB free")]
    NoSpace {
        /// Needed, in MB.
        need_mb: u64,
        /// Free, in MB.
        free_mb: u64,
    },
    /// curl failed (network, HTTP error, refused redirect, too large).
    #[error("the download failed: {0}")]
    Fetch(String),
    /// The file arrived with the wrong size.
    #[error("the download has the wrong size ({got} bytes, expected {expected}); it was deleted")]
    WrongSize {
        /// Received.
        got: u64,
        /// Listed.
        expected: u64,
    },
    /// The file arrived with the wrong SHA-256.
    #[error("the download does not match utter's checksum; it was deleted")]
    WrongHash,
    /// The test base address is not a local http address.
    #[error("{TEST_BASE_VAR} must start with http://127.0.0.1:")]
    BadTestBase,
    /// Reading or writing files failed.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// The address to fetch `entry` from: its pinned URL, or the local test server.
pub fn source_url(entry: &Entry) -> Result<String, DownloadError> {
    let url = entry.url();
    match std::env::var(TEST_BASE_VAR) {
        Ok(base) if base.starts_with("http://127.0.0.1:") => {
            Ok(url.replacen("https://huggingface.co", base.trim_end_matches('/'), 1))
        }
        Ok(_) => Err(DownloadError::BadTestBase),
        Err(_) => Ok(url),
    }
}

/// Makes sure `entry`'s file in `models/` is present and verified, downloading it if
/// needed, and records it in `state/models.json`.
pub fn fetch(
    home: &UtterHome,
    entry: &Entry,
    progress: impl FnMut(Step),
) -> Result<Done, DownloadError> {
    fetch_from(home, entry, &source_url(entry)?, progress)
}

/// [`fetch`] from a given address (the pinned URL, or `http://127.0.0.1:...` in tests).
pub fn fetch_from(
    home: &UtterHome,
    entry: &Entry,
    url: &str,
    mut progress: impl FnMut(Step),
) -> Result<Done, DownloadError> {
    if !url.starts_with("https://") && !url.starts_with("http://127.0.0.1:") {
        return Err(DownloadError::BadTestBase);
    }
    let models = home.models_dir();
    let _lock = lock(&models)?;
    let records_path = verified::path(home);
    let dest = models.join(entry.file);
    let mut records = verified::load(&records_path);
    if let Some(r) = records.get(entry.file)
        && r.sha256 == entry.sha256
        && verified::still_matches(r, &dest)
    {
        return Ok(Done::AlreadyVerified);
    }
    if dest.symlink_metadata().is_ok_and(|m| m.is_file()) {
        let r = verified::hash_file(&dest, |n| progress(Step::Checking(n)))?;
        if r.sha256 == entry.sha256 && r.size == entry.size {
            records.set(r);
            verified::save(&records_path, &records)?;
            return Ok(Done::Adopted);
        }
    }
    check_space(&models, entry.size)?;
    let part = models.join(format!(".{}.part", entry.file));
    let guard = RemoveOnDrop(part.clone());
    let _ = std::fs::remove_file(&part);
    run_curl(url, &part, entry.size, |n| {
        progress(Step::Receiving(n));
    })?;
    let mut r = verified::hash_file(&part, |n| progress(Step::Verifying(n)))?;
    if r.size != entry.size {
        return Err(DownloadError::WrongSize {
            got: r.size,
            expected: entry.size,
        });
    }
    if r.sha256 != entry.sha256 {
        return Err(DownloadError::WrongHash);
    }
    std::fs::rename(&part, &dest)?;
    guard.keep();
    entry.file.clone_into(&mut r.file);
    records.set(r);
    verified::save(&records_path, &records)?;
    Ok(Done::Downloaded)
}

/// Forgets `entry`'s file and deletes it.
pub fn remove(home: &UtterHome, entry: &Entry) -> io::Result<()> {
    let models = home.models_dir();
    let _lock = lock(&models).map_err(|_| io::Error::other("a download is running"))?;
    let records_path = verified::path(home);
    let mut records = verified::load(&records_path);
    records.remove(entry.file);
    verified::save(&records_path, &records)?;
    match std::fs::remove_file(models.join(entry.file)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether `entry`'s file is verified and unchanged.
pub fn is_verified(home: &UtterHome, entry: &Entry) -> bool {
    record(home, entry).is_some()
}

/// The record for `entry`'s file if it is verified and unchanged.
pub fn record(home: &UtterHome, entry: &Entry) -> Option<FileRecord> {
    verified::load(&verified::path(home))
        .get(entry.file)
        .filter(|r| {
            r.sha256 == entry.sha256
                && verified::still_matches(r, &home.models_dir().join(entry.file))
        })
        .cloned()
}

fn lock(models: &Path) -> Result<File, DownloadError> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(models.join(".download.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(DownloadError::Busy),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn check_space(dir: &Path, size: u64) -> Result<(), DownloadError> {
    let st = rustix::fs::statvfs(dir).map_err(io::Error::from)?;
    let free = st.f_bavail.saturating_mul(st.f_frsize);
    let need = size.saturating_add(SPARE_BYTES);
    if free < need {
        return Err(DownloadError::NoSpace {
            need_mb: need >> 20,
            free_mb: free >> 20,
        });
    }
    Ok(())
}

/// Runs curl into `part`, reporting its size as it grows and ending it if it passes
/// `size` (curl's own cap needs the server to announce the length).
fn run_curl(
    url: &str,
    part: &Path,
    size: u64,
    mut progress: impl FnMut(u64),
) -> Result<(), DownloadError> {
    let local = url.starts_with("http://127.0.0.1:");
    let protocols = if local { "=http" } else { "=https" };
    let mut child = Command::new(CURL)
        // `-q` first: ignore any ~/.curlrc.
        .args(["-q", "--silent", "--show-error", "--fail", "--location"])
        .args([
            "--max-redirs",
            "5",
            "--proto",
            protocols,
            "--proto-redir",
            protocols,
        ])
        .args([
            "--connect-timeout",
            "30",
            "--speed-limit",
            "1024",
            "--speed-time",
            "60",
        ])
        .arg("--max-filesize")
        .arg(size.to_string())
        .arg("--output")
        .arg(part)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let got = part.metadata().map_or(0, |m| m.len());
        progress(got);
        if got > size {
            let _ = child.kill();
            let _ = child.wait();
            return Err(DownloadError::WrongSize {
                got,
                expected: size,
            });
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let mut message = String::new();
        if let Some(mut err) = child.stderr.take() {
            use io::Read;
            let _ = (&mut err).take(2048).read_to_string(&mut message);
        }
        let message = message
            .trim()
            .trim_start_matches("curl: ")
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>();
        return Err(DownloadError::Fetch(if message.is_empty() {
            format!("curl ended with {status}")
        } else {
            message
        }));
    }
    progress(part.metadata().map_or(0, |m| m.len()));
    Ok(())
}

/// Deletes a file when dropped, unless kept.
struct RemoveOnDrop(PathBuf);

impl RemoveOnDrop {
    fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
