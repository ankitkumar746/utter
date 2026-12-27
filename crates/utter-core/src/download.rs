//! `utter models download`: fetches a listed file with macOS's `curl` (spec 17d, M5-a),
//! then checks its size and SHA-256 against the model list before it takes the file's
//! real name. This runs in the `utter` command the user types; the daemon never
//! connects out (spec 13).
//!
//! Safety (security review I8): pinned-commit URL; https only, also after redirects; the
//! size is capped while streaming; the temporary file lives in `models/`; free space is
//! checked first; one download at a time; a file already present is adopted by its hash
//! without downloading; curl runs without the environment settings that change which
//! certificates it trusts. Tests call [`fetch_from`] with a plain
//! `http://127.0.0.1:<port>/` address; they can never change the expected hash.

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
/// Environment settings curl would use to trust other certificates, pick another TLS
/// library, or write session keys; removed for the download. (Proxy settings are kept.)
const CURL_ENV_REMOVED: &[&str] = &[
    "CURL_CA_BUNDLE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_SSL_BACKEND",
    "SSLKEYLOGFILE",
    "CURL_HOME",
];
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
    /// The address is neither https nor a plain local test address.
    #[error("downloads use https only")]
    BadTestBase,
    /// The person stopped it.
    #[error("the download was stopped")]
    Stopped,
    /// Reading or writing files failed.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Makes sure `entry`'s file in `models/` is present and verified, downloading it if
/// needed, and records it in `state/models.json`.
pub fn fetch(
    home: &UtterHome,
    entry: &Entry,
    progress: impl FnMut(Step),
) -> Result<Done, DownloadError> {
    fetch_from(home, entry, &entry.url(), progress)
}

/// [`fetch`] from a given address (the pinned URL, or `http://127.0.0.1:...` in tests).
pub fn fetch_from(
    home: &UtterHome,
    entry: &Entry,
    url: &str,
    mut progress: impl FnMut(Step),
) -> Result<Done, DownloadError> {
    fetch_while(home, entry, url, |step| {
        progress(step);
        true
    })
}

/// [`fetch_from`] for as long as `go_on` says so at each step; a stopped download leaves
/// nothing behind.
pub fn fetch_while(
    home: &UtterHome,
    entry: &Entry,
    url: &str,
    mut go_on: impl FnMut(Step) -> bool,
) -> Result<Done, DownloadError> {
    if !url.starts_with("https://") && !is_local(url) {
        return Err(DownloadError::BadTestBase);
    }
    let models = home.models_dir();
    let _lock = lock(&models)?;
    clear_parts(&models);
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
        let r = verified::hash_file(&dest, |n| {
            go_on(Step::Checking(n));
        })?;
        if r.sha256 == entry.sha256 && r.size == entry.size {
            records.set(r);
            verified::save(&records_path, &records)?;
            return Ok(Done::Adopted);
        }
    }
    check_space(&models, entry.size)?;
    // A name of its own per run: a curl left running by a killed `utter` never shares it.
    let part = models.join(format!(".{}.{}.part", entry.file, std::process::id()));
    let guard = RemoveOnDrop(part.clone());
    let _ = std::fs::remove_file(&part);
    run_curl(url, &part, entry.size, |n| go_on(Step::Receiving(n)))?;
    let mut going = true;
    let mut r = verified::hash_file(&part, |n| going = go_on(Step::Verifying(n)))?;
    if !going {
        return Err(DownloadError::Stopped);
    }
    if r.size != entry.size {
        return Err(DownloadError::WrongSize {
            got: r.size,
            expected: entry.size,
        });
    }
    if r.sha256 != entry.sha256 {
        return Err(DownloadError::WrongHash);
    }
    {
        use std::os::unix::fs::PermissionsExt;
        let file = File::open(&part)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
    }
    std::fs::rename(&part, &dest)?;
    guard.keep();
    entry.file.clone_into(&mut r.file);
    records.set(r);
    verified::save(&records_path, &records)?;
    Ok(Done::Downloaded)
}

/// Forgets `entry`'s file and deletes it, with any partial downloads. Returns whether
/// there was a file.
pub fn remove(home: &UtterHome, entry: &Entry) -> Result<bool, DownloadError> {
    let models = home.models_dir();
    if !models.is_dir() {
        return Ok(false);
    }
    let _lock = lock(&models)?;
    clear_parts(&models);
    let records_path = verified::path(home);
    let mut records = verified::load(&records_path);
    if records.get(entry.file).is_some() {
        records.remove(entry.file);
        verified::save(&records_path, &records)?;
    }
    match std::fs::remove_file(models.join(entry.file)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Holds the models lock until dropped, so nothing downloads or removes a model
/// meanwhile (`utter models use` takes it while it checks and switches).
pub fn hold(home: &UtterHome) -> Result<File, DownloadError> {
    lock(&home.models_dir())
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

/// Whether `url` is a plain local test address: `http://127.0.0.1:<port>/...`.
pub(crate) fn is_local(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(port, _)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

/// Deletes partial downloads left by an interrupted run (hidden `.<file>.<n>.part`).
fn clear_parts(models: &Path) {
    let Ok(entries) = std::fs::read_dir(models) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|n| n.starts_with('.') && n.ends_with(".part"))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn lock(models: &Path) -> Result<File, DownloadError> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(models.join(".download.lock"))?;
    // A process that another thread is starting holds a copy of the lock until it
    // execs, so a lock just let go can still look held for a moment: retry for 0.5 s.
    for _ in 0..25 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    Err(DownloadError::Busy)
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

/// curl's arguments: https only (also after redirects), at most `size` bytes.
fn curl_args(url: &str, part: &Path, size: u64) -> Vec<std::ffi::OsString> {
    let protocols = if is_local(url) { "=http" } else { "=https" };
    let mut args: Vec<std::ffi::OsString> = [
        // `-q` first: ignore any ~/.curlrc.
        "-q",
        "--silent",
        "--show-error",
        "--fail",
        "--location",
        "--globoff",
        "--max-redirs",
        "5",
        "--proto",
        protocols,
        "--proto-redir",
        protocols,
        "--connect-timeout",
        "30",
        "--speed-limit",
        "1024",
        "--speed-time",
        "60",
        "--max-time",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    // An hour, plus a second per 200 kB: a server trickling just above the speed floor
    // cannot hold the download (and its lock) for days.
    args.push((3600 + size / 200_000).to_string().into());
    args.push("--max-filesize".into());
    args.push(size.to_string().into());
    args.push("--output".into());
    args.push(part.into());
    args.push("--".into());
    args.push(url.into());
    args
}

/// macOS's curl, without the environment settings in [`CURL_ENV_REMOVED`].
pub(crate) fn curl() -> Command {
    let mut command = Command::new(CURL);
    for name in CURL_ENV_REMOVED {
        command.env_remove(name);
    }
    command.stdin(Stdio::null());
    command
}

/// Runs curl into `part`, reporting its size as it grows, and ending it when `go_on` says
/// no or it passes `size` (a backstop to curl's own `--max-filesize`).
fn run_curl(
    url: &str,
    part: &Path,
    size: u64,
    mut go_on: impl FnMut(u64) -> bool,
) -> Result<(), DownloadError> {
    let mut child = curl()
        .args(curl_args(url, part, size))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let got = part.metadata().map_or(0, |m| m.len());
        let going = go_on(got);
        if got > size || !going {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if going {
                DownloadError::WrongSize {
                    got,
                    expected: size,
                }
            } else {
                DownloadError::Stopped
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
        let message = clean_message(&message);
        return Err(DownloadError::Fetch(if message.is_empty() {
            format!("curl ended with {status}")
        } else {
            message
        }));
    }
    if !go_on(part.metadata().map_or(0, |m| m.len())) {
        return Err(DownloadError::Stopped);
    }
    Ok(())
}

/// curl's message for people: without curl's prefix, control characters (terminal
/// escapes) or Unicode direction overrides, which could disguise the text.
fn clean_message(message: &str) -> String {
    message
        .trim()
        .trim_start_matches("curl: ")
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_held_for_a_moment_is_waited_for() {
        // Another thread starting a process can hold a copy of the lock for a moment
        // (between fork and exec), right after the real holder let go.
        let dir = tempfile::tempdir().expect("dir");
        let first = lock(dir.path()).expect("first");
        let held = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(first);
        });
        lock(dir.path()).expect("waits briefly instead of failing");
        held.join().expect("join");
    }

    #[test]
    fn a_lock_held_for_long_is_busy() {
        let dir = tempfile::tempdir().expect("dir");
        let _first = lock(dir.path()).expect("first");
        assert!(matches!(lock(dir.path()), Err(DownloadError::Busy)));
    }

    #[test]
    fn curl_is_held_to_https_and_the_size() {
        let args = curl_args(
            "https://huggingface.co/r/m/resolve/c/f",
            Path::new("/m/.f.1.part"),
            731,
        );
        let args: Vec<&str> = args.iter().map(|a| a.to_str().expect("utf8")).collect();
        let after = |flag: &str| {
            let at = args.iter().position(|a| *a == flag).expect(flag);
            args[at + 1]
        };
        assert_eq!(args[0], "-q", "first, so ~/.curlrc is ignored");
        assert_eq!(after("--proto"), "=https");
        assert_eq!(after("--proto-redir"), "=https");
        assert_eq!(after("--max-filesize"), "731");
        assert_eq!(after("--output"), "/m/.f.1.part");
        assert!(args.contains(&"--globoff") && args.contains(&"--fail"));
        assert_eq!(after("--max-time"), "3600", "an hour at least");
        let big = curl_args("https://h/x", Path::new("/p"), 731_357_568);
        let big: Vec<&str> = big.iter().map(|a| a.to_str().expect("utf8")).collect();
        let at = big
            .iter()
            .position(|a| *a == "--max-time")
            .expect("max-time");
        assert_eq!(big[at + 1], "7256", "plus a second per 200 kB");
        assert_eq!(
            &args[args.len() - 2..],
            &["--", "https://huggingface.co/r/m/resolve/c/f"]
        );
    }

    #[test]
    fn curl_messages_lose_control_and_direction_characters() {
        assert_eq!(
            clean_message("curl: (6) bad\u{1b}[31m host\u{202e}gnp.exe\n"),
            "(6) bad[31m hostgnp.exe"
        );
    }

    #[test]
    fn only_plain_local_addresses_count_as_local() {
        assert!(is_local("http://127.0.0.1:8080/x"));
        for not in [
            "http://127.0.0.1:x@evil/x",
            "http://127.0.0.1:80@evil.example/x",
            "http://127.0.0.1:/x",
            "http://127.0.0.1:80",
            "https://127.0.0.1:80/x",
        ] {
            assert!(!is_local(not), "{not}");
        }
    }
}
