//! History: the last N recordings, each a WAV file as received plus a JSON file with the
//! text and metadata. One thread does the writing, so the async runtime never waits for
//! the disk. At most two saves wait; more are skipped and logged. Files are 0600 in a
//! 0700 folder. A save writes the WAV, then the JSON; the JSON's rename commits the
//! entry, so a WAV without its JSON is a half-written entry: ignored, and removed when
//! the thread starts.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utter_core::clients::ClientName;
use utter_core::ids::TranscriptionId;
use utter_core::logfile::{LogEvent, LogLevel};
use utter_core::types::ModelId;

use crate::logger::Logger;

/// Saves that may wait at once.
pub const QUEUE: usize = 2;

/// Layout version of the entries this utter writes. Version 2 added `source`.
pub const SCHEMA: u32 = 2;

/// Largest entry file read back (the text of a 5-minute dictation is far smaller).
const MAX_ENTRY: u64 = 1 << 20;

/// Where a kept recording came from. Only utter's own dictations are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Dictated with the menu bar app's push-to-talk.
    Dictation,
}

/// What is stored beside each recording.
#[derive(Clone, Serialize)]
pub struct HistoryEntry {
    /// Layout version of this file.
    pub schema: u32,
    /// Where the recording came from.
    pub source: Source,
    /// The transcription's ID.
    pub id: TranscriptionId,
    /// When it finished (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    /// Which client asked.
    pub client: ClientName,
    /// The model used.
    pub model: ModelId,
    /// The engine's version.
    pub engine_version: String,
    /// The language reported.
    pub lang: Option<String>,
    /// How many hints were sent (the words are not kept).
    pub hint_count: usize,
    /// Whether silence was trimmed.
    pub trim_silence: bool,
    /// Whether hints were used.
    pub hints_used: bool,
    /// The text as heard.
    pub raw: String,
    /// The text after the user's word list, where that changed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Length of the audio.
    pub audio_ms: u64,
    /// Time taken.
    pub ms: u64,
}

impl std::fmt::Debug for HistoryEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryEntry")
            .field("id", &self.id)
            .field("raw", &format_args!("[{} chars]", self.raw.chars().count()))
            .finish_non_exhaustive()
    }
}

enum Msg {
    Save(Box<HistoryEntry>, Arc<[u8]>),
    SetKeep(u8),
    Flush(mpsc::Sender<()>),
    OnChange(Arc<tokio::sync::Notify>),
}

/// Shows sizes only, never the recording or its text.
impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Msg::Save(entry, wav) => write!(f, "Save({entry:?}, [{} bytes])", wav.len()),
            Msg::SetKeep(n) => write!(f, "SetKeep({n})"),
            Msg::Flush(_) => f.write_str("Flush"),
            Msg::OnChange(_) => f.write_str("OnChange"),
        }
    }
}

/// A handle to the history thread. Cheap to clone.
#[derive(Clone, Debug)]
pub struct History {
    tx: mpsc::Sender<Msg>,
    pending: Arc<AtomicUsize>,
    logger: Logger,
}

impl History {
    /// Starts the history thread without pruning or saving until [`History::set_keep`].
    pub fn start_waiting(dir: PathBuf, logger: Logger) -> History {
        History::spawn(dir, None, logger)
    }

    /// Starts the history thread for `dir`, keeping the last `keep` entries. It first
    /// removes leftovers of interrupted saves and prunes to `keep`.
    pub fn start(dir: PathBuf, keep: u8, logger: Logger) -> History {
        History::spawn(dir, Some(keep), logger)
    }

    fn spawn(dir: PathBuf, keep: Option<u8>, logger: Logger) -> History {
        let (tx, rx) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let worker = Worker {
            dir,
            keep,
            logger: logger.clone(),
            pending: pending.clone(),
        };
        if std::thread::Builder::new()
            .name("utter-history".into())
            .spawn(move || worker.run(rx))
            .is_err()
        {
            logger.log(
                LogLevel::Error,
                LogEvent::SpawnFailed {
                    kind: "history_thread",
                },
            );
        }
        History {
            tx,
            pending,
            logger,
        }
    }

    /// Queues a save. Never blocks. Skipped (and logged) when two saves already wait.
    pub fn save(&self, entry: HistoryEntry, wav: Arc<[u8]>) {
        let taken = self
            .pending
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < QUEUE).then_some(n + 1)
            });
        if taken.is_err() {
            self.logger
                .log(LogLevel::Warn, LogEvent::HistorySkipped { id: entry.id });
            return;
        }
        if let Err(mpsc::SendError(Msg::Save(entry, _))) =
            self.tx.send(Msg::Save(Box::new(entry), wav))
        {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            self.logger.log(
                LogLevel::Warn,
                LogEvent::HistoryWriteFailed {
                    id: entry.id,
                    kind: "history_thread",
                },
            );
        }
    }

    /// Changes how many entries are kept, pruning at once.
    pub fn set_keep(&self, keep: u8) {
        let _ = self.tx.send(Msg::SetKeep(keep));
    }

    /// Wakes `changed` after every save or prune, so "Copy last transcript" follows.
    pub fn on_change(&self, changed: Arc<tokio::sync::Notify>) {
        let _ = self.tx.send(Msg::OnChange(changed));
    }

    /// Waits until everything queued before this call is done. Blocking.
    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Msg::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
    }
}

/// The IDs of complete entries, oldest first.
pub fn list(dir: &Path) -> io::Result<Vec<TranscriptionId>> {
    let mut ids = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ids),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let name = entry?.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".json"))
            .and_then(|n| n.parse::<TranscriptionId>().ok())
        {
            ids.push(id);
        }
    }
    ids.sort();
    Ok(ids)
}

/// The parts of an entry file read back. Anything else in the file is ignored.
#[derive(Deserialize)]
struct Stamp {
    schema: u32,
    source: Option<Source>,
    #[serde(default)]
    raw: String,
    text: Option<String>,
}

/// Reads an entry file through [`utter_core::statefile::read_capped`] (no links, no
/// blocking, capped). `None` when it is unreadable or not an entry.
fn stamp(path: &Path) -> Option<Stamp> {
    read_stamp(path).ok().flatten()
}

/// Like [`stamp`], telling "not an entry" (`Ok(None)`: not JSON of an entry, too large,
/// or a link or other non-file) apart from "cannot read it now" (`Err`).
fn read_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    if std::fs::symlink_metadata(path)?.is_symlink() {
        return Ok(None);
    }
    match utter_core::statefile::read_capped(path, MAX_ENTRY) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Ok(None),
        Err(e) => Err(e),
    }
}

fn is_own_dictation(stamp: Option<&Stamp>) -> bool {
    stamp.is_some_and(|s| s.schema == SCHEMA && s.source == Some(Source::Dictation))
}

/// The text of the dictation `id` as it was typed, if it is kept and has any.
pub fn dictation_text(dir: &Path, id: &TranscriptionId) -> Option<String> {
    let found = stamp(&dir.join(format!("{id}.json")));
    is_own_dictation(found.as_ref())
        .then(|| found.map(|s| s.text.unwrap_or(s.raw)))
        .flatten()
        .filter(|text| !text.is_empty())
}

/// The newest `max` dictations that have a text, newest first, read from disk each time
/// (never cached: saves are asynchronous and `utter history clear` is another process).
pub fn recent_dictations(dir: &Path, max: usize) -> io::Result<Vec<(TranscriptionId, String)>> {
    let ids = list(dir)?.into_iter().rev();
    Ok(ids
        .filter_map(|id| dictation_text(dir, &id).map(|text| (id, text)))
        .take(max)
        .collect())
}

/// The text of the newest dictation that has any.
pub fn last_dictation_text(dir: &Path) -> io::Result<Option<String>> {
    Ok(recent_dictations(dir, 1)?.pop().map(|(_, text)| text))
}

/// Deletes every entry that is not one of utter's own dictations of this layout
/// (requests from other apps kept by older versions, unreadable or unknown entries),
/// the JSON first. The caller holds the folder's lock. Returns how many were deleted.
fn remove_foreign(dir: &Path) -> usize {
    let Ok(ids) = list(dir) else { return 0 };
    let mut removed = 0;
    for id in ids {
        let json = dir.join(format!("{id}.json"));
        // Only a file that was read and is not a dictation is deleted; one that cannot
        // be read now (no permission, I/O error) is left for the next start.
        let Ok(found) = read_stamp(&json) else {
            continue;
        };
        if !is_own_dictation(found.as_ref()) && std::fs::remove_file(&json).is_ok() {
            let _ = std::fs::remove_file(dir.join(format!("{id}.wav")));
            removed += 1;
        }
    }
    removed
}

/// Waits for, then holds until dropped, the history folder's lock. The history thread
/// takes it for each save and prune, `utter history clear` for the clear, so the two
/// never interleave. A link in place of the folder is refused.
pub fn lock(dir: &Path) -> io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = std::fs::File::from(rustix::fs::open(dir, flags, Mode::empty())?);
    file.lock()?;
    Ok(file)
}

/// Deletes every entry (the JSON first, as in pruning) and leftovers of interrupted
/// saves, under the folder's lock. Other files are left. Returns how many entries were
/// deleted; a missing folder has none.
pub fn clear(dir: &Path) -> io::Result<usize> {
    let _held = match lock(dir) {
        Ok(held) => held,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let ids = list(dir)?;
    for id in &ids {
        remove_if_there(&dir.join(format!("{id}.json")))?;
        remove_if_there(&dir.join(format!("{id}.wav")))?;
    }
    clean_leftovers(dir);
    Ok(ids.len())
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes temporary files and recordings without their JSON (interrupted saves).
fn clean_leftovers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let temp = name.starts_with('.') && name.ends_with(".tmp");
        let orphan = name
            .strip_suffix(".wav")
            .filter(|id| id.parse::<TranscriptionId>().is_ok())
            .is_some_and(|id| !dir.join(format!("{id}.json")).exists());
        if temp || orphan {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

struct Worker {
    dir: PathBuf,
    /// `None` until the settings are known: nothing is pruned or saved before then.
    keep: Option<u8>,
    logger: Logger,
    pending: Arc<AtomicUsize>,
}

impl Worker {
    fn run(mut self, rx: mpsc::Receiver<Msg>) {
        match self.ensure_dir().and_then(|()| lock(&self.dir)) {
            Ok(_held) => {
                let removed = remove_foreign(&self.dir);
                if removed > 0 {
                    self.logger
                        .log(LogLevel::Info, LogEvent::HistoryCleared { count: removed });
                }
                clean_leftovers(&self.dir);
                self.prune();
            }
            Err(e) => self.logger.log(
                LogLevel::Warn,
                LogEvent::SpawnFailed {
                    kind: kind_name(e.kind()),
                },
            ),
        }
        let mut on_change: Option<Arc<tokio::sync::Notify>> = None;
        for msg in rx {
            match msg {
                Msg::Save(entry, wav) => {
                    if self.keep.is_some_and(|k| k > 0) {
                        let held = self.ensure_dir().and_then(|()| lock(&self.dir));
                        if let Err(e) = held.and_then(|_held| {
                            let written = self.write(&entry, &wav);
                            self.prune();
                            written
                        }) {
                            self.logger.log(
                                LogLevel::Warn,
                                LogEvent::HistoryWriteFailed {
                                    id: entry.id.clone(),
                                    kind: kind_name(e.kind()),
                                },
                            );
                        }
                    }
                    self.pending.fetch_sub(1, Ordering::SeqCst);
                    if let Some(changed) = &on_change {
                        changed.notify_one();
                    }
                }
                Msg::SetKeep(keep) => {
                    self.keep = Some(keep);
                    if let Ok(_held) = self.ensure_dir().and_then(|()| lock(&self.dir)) {
                        self.prune();
                    }
                    if let Some(changed) = &on_change {
                        changed.notify_one();
                    }
                }
                Msg::Flush(done) => {
                    let _ = done.send(());
                }
                Msg::OnChange(changed) => on_change = Some(changed),
            }
        }
    }

    fn write(&self, entry: &HistoryEntry, wav: &[u8]) -> io::Result<()> {
        self.ensure_dir()?;
        let json = serde_json::to_vec_pretty(entry).map_err(io::Error::other)?;
        let wav_name = format!("{}.wav", entry.id);
        self.put(&wav_name, wav)?;
        self.put(&format!("{}.json", entry.id), &json)
            .inspect_err(|_| {
                // Without its JSON the recording would sit outside "keep the last N".
                let _ = std::fs::remove_file(self.dir.join(&wav_name));
            })
    }

    fn ensure_dir(&self) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(0o700).create(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        // Never write through a link: recordings must stay inside utter's folder.
        let meta = std::fs::symlink_metadata(&self.dir)?;
        if meta.is_dir() {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::NotADirectory))
        }
    }

    /// Writes `name` through a temporary file and a rename, mode 0600.
    fn put(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = self.dir.join(format!(".{name}.tmp"));
        let written = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .open(&tmp)?;
            file.write_all(bytes)?;
            file.sync_data()?;
            std::fs::rename(&tmp, self.dir.join(name))
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }

    /// Deletes the oldest entries beyond `keep`: the JSON first, so an interruption
    /// leaves only a recording that the next start removes.
    fn prune(&self) {
        let Ok(ids) = list(&self.dir) else { return };
        let Some(keep) = self.keep else {
            return;
        };
        let excess = ids.len().saturating_sub(usize::from(keep));
        for id in ids.iter().take(excess) {
            let _ = std::fs::remove_file(self.dir.join(format!("{id}.json")));
            let _ = std::fs::remove_file(self.dir.join(format!("{id}.wav")));
        }
    }
}

/// A fixed name for an I/O error kind, for the log.
pub fn kind_name(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::StorageFull => "storage_full",
        io::ErrorKind::ReadOnlyFilesystem => "read_only",
        io::ErrorKind::AlreadyExists => "already_exists",
        io::ErrorKind::QuotaExceeded => "quota_exceeded",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use utter_core::ids::id_from_parts;
    use utter_core::logfile::LogWriter;

    struct Setup {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
        logs: PathBuf,
        logger: Logger,
    }

    fn setup() -> Setup {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("history");
        let logs = tmp.path().join("logs");
        std::fs::create_dir(&logs).expect("logs");
        let logger =
            Logger::start(LogWriter::open(&logs, 2, 1_000_000, LogLevel::Debug).expect("open"));
        Setup {
            _tmp: tmp,
            dir,
            logs,
            logger,
        }
    }

    fn entry(n: u64) -> HistoryEntry {
        HistoryEntry {
            schema: SCHEMA,
            source: Source::Dictation,
            id: id_from_parts(1_000 + n, [n as u8; 10]),
            time: OffsetDateTime::UNIX_EPOCH,
            client: "cli".parse().expect("name"),
            model: "m-1".parse().expect("model"),
            engine_version: "none".into(),
            lang: Some("en".into()),
            hint_count: 2,
            trim_silence: true,
            hints_used: false,
            raw: format!("text {n}"),
            text: None,
            audio_ms: 1000,
            ms: 50,
        }
    }

    fn wav(len: usize) -> Arc<[u8]> {
        vec![7u8; len].into()
    }

    fn log_text(s: &Setup) -> String {
        s.logger.flush();
        std::fs::read_to_string(s.logs.join("utter.log")).unwrap_or_default()
    }

    #[test]
    fn keeps_last_n() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        for n in 0..5 {
            h.save(entry(n), wav(10));
            h.flush();
        }
        let ids = list(&s.dir).expect("list");
        assert_eq!(ids, (2..5).map(|n| entry(n).id).collect::<Vec<_>>());
        let json =
            std::fs::read_to_string(s.dir.join(format!("{}.json", entry(4).id))).expect("json");
        let v: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(v["raw"], "text 4");
        assert_eq!(v["hint_count"], 2);
        assert_eq!(v["schema"], 2);
        assert_eq!(v["source"], "dictation");
        assert_eq!(
            std::fs::read(s.dir.join(format!("{}.wav", entry(4).id))).expect("wav"),
            vec![7u8; 10]
        );
    }

    #[test]
    fn a_save_waits_for_the_folder_lock() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        h.flush();
        let held = lock(&s.dir).expect("lock");
        h.save(entry(1), wav(10));
        std::thread::sleep(Duration::from_millis(200));
        assert!(list(&s.dir).expect("list").is_empty(), "the save waits");
        drop(held);
        h.flush();
        assert_eq!(list(&s.dir).expect("list"), vec![entry(1).id]);
    }

    #[test]
    fn clear_removes_entries_and_leftovers_only() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        for n in 0..2 {
            h.save(entry(n), wav(10));
        }
        h.flush();
        std::fs::write(s.dir.join(".x.wav.tmp"), b"t").expect("tmp");
        std::fs::write(s.dir.join("notes.txt"), b"mine").expect("other");
        assert_eq!(clear(&s.dir).expect("clear"), 2);
        let left: Vec<_> = std::fs::read_dir(&s.dir)
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("notes.txt")]);
        assert_eq!(clear(&s.dir.join("missing")).expect("none"), 0);
    }

    #[test]
    fn clear_refuses_a_linked_folder() {
        let s = setup();
        let real = s._tmp.path().join("elsewhere");
        std::fs::create_dir(&real).expect("dir");
        std::fs::write(real.join(format!("{}.json", entry(1).id)), b"{}").expect("json");
        std::os::unix::fs::symlink(&real, &s.dir).expect("link");
        assert!(clear(&s.dir).is_err());
        assert!(real.join(format!("{}.json", entry(1).id)).exists());
    }

    #[test]
    fn keep_zero_stores_nothing() {
        let s = setup();
        let h = History::start(s.dir.clone(), 0, s.logger.clone());
        h.save(entry(1), wav(10));
        h.flush();
        assert!(list(&s.dir).unwrap_or_default().is_empty());
        let files = std::fs::read_dir(&s.dir).map(|d| d.count()).unwrap_or(0);
        assert_eq!(files, 0);
    }

    #[test]
    fn lowering_keep_prunes_at_once() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        for n in 0..3 {
            h.save(entry(n), wav(10));
            h.flush();
        }
        h.set_keep(1);
        h.flush();
        assert_eq!(list(&s.dir).expect("list"), vec![entry(2).id]);
        h.set_keep(0);
        h.flush();
        assert_eq!(std::fs::read_dir(&s.dir).expect("dir").count(), 0);
    }

    #[test]
    fn files_are_0600_dir_0700() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        h.save(entry(1), wav(10));
        h.flush();
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&s.dir), 0o700);
        for f in std::fs::read_dir(&s.dir).expect("dir") {
            assert_eq!(mode(&f.expect("entry").path()), 0o600);
        }
    }

    #[test]
    fn half_written_entry_ignored_and_cleaned_at_start() {
        let s = setup();
        std::fs::create_dir(&s.dir).expect("dir");
        std::fs::set_permissions(&s.dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let half = entry(1).id;
        std::fs::write(s.dir.join(format!("{half}.wav")), b"x").expect("wav only");
        std::fs::write(s.dir.join(format!(".{half}.json.tmp")), b"x").expect("temp");
        std::fs::write(s.dir.join("notes.txt"), b"x").expect("unrelated");
        assert!(list(&s.dir).expect("list").is_empty());
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        h.flush();
        let mut left: Vec<String> = std::fs::read_dir(&s.dir)
            .expect("dir")
            .map(|e| e.expect("e").file_name().into_string().expect("utf8"))
            .collect();
        left.sort();
        assert_eq!(left, vec!["notes.txt".to_string()]);
    }

    #[test]
    fn unwritable_dir_logs_and_carries_on() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        h.flush();
        std::fs::set_permissions(&s.dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        h.save(entry(1), wav(10));
        h.flush();
        assert!(
            log_text(&s).contains("history_write_failed"),
            "{}",
            log_text(&s)
        );
        std::fs::set_permissions(&s.dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        h.save(entry(2), wav(10));
        h.flush();
        assert_eq!(list(&s.dir).expect("list"), vec![entry(2).id]);
    }

    #[test]
    fn queue_full_skips_and_logs() {
        let s = setup();
        let h = History::start(s.dir.clone(), 10, s.logger.clone());
        for n in 0..50 {
            h.save(entry(n), wav(1_000_000));
        }
        h.flush();
        assert!(log_text(&s).contains("history_skipped"), "{}", log_text(&s));
        assert!(list(&s.dir).expect("list").len() <= 10);
    }

    #[test]
    fn entry_debug_hides_text() {
        assert!(!format!("{:?}", entry(1)).contains("text 1"));
        let msg = Msg::Save(Box::new(entry(1)), vec![0x41u8; 8].into());
        let shown = format!("{msg:?}");
        assert!(
            shown.contains("[8 bytes]") && !shown.contains("65, 65"),
            "{shown}"
        );
    }

    #[test]
    fn waits_for_keep_before_pruning() {
        let s = setup();
        std::fs::create_dir(&s.dir).expect("dir");
        std::fs::set_permissions(&s.dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        for n in 0..6 {
            let id = entry(n).id;
            std::fs::write(s.dir.join(format!("{id}.wav")), b"w").expect("wav");
            put_json(&s.dir, &id, &dictation_json("x"));
        }
        let h = History::start_waiting(s.dir.clone(), s.logger.clone());
        h.save(entry(10), wav(8));
        h.flush();
        assert_eq!(
            list(&s.dir).expect("list").len(),
            6,
            "no prune, no save yet"
        );
        h.set_keep(4);
        h.flush();
        assert_eq!(list(&s.dir).expect("list").len(), 4);
    }

    #[test]
    fn failed_json_write_removes_the_wav() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        h.flush();
        let e = entry(1);
        let id = e.id.clone();
        std::fs::create_dir(s.dir.join(format!(".{id}.json.tmp"))).expect("block json");
        h.save(e, wav(8));
        h.flush();
        assert!(!s.dir.join(format!("{id}.wav")).exists(), "orphan wav left");
        assert!(log_text(&s).contains("history_write_failed"));
    }

    #[test]
    fn symlinked_folder_is_not_written_through() {
        let s = setup();
        let elsewhere = s._tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("elsewhere");
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        std::os::unix::fs::symlink(&elsewhere, &s.dir).expect("symlink");
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        h.save(entry(1), wav(8));
        h.flush();
        assert_eq!(std::fs::read_dir(&elsewhere).expect("read").count(), 0);
        assert!(log_text(&s).contains("history_write_failed"));
    }

    fn private_dir(s: &Setup) {
        std::fs::create_dir(&s.dir).expect("dir");
        std::fs::set_permissions(&s.dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    }

    fn put_json(dir: &Path, id: &TranscriptionId, json: &str) {
        std::fs::write(dir.join(format!("{id}.json")), json).expect("json");
        std::fs::write(dir.join(format!("{id}.wav")), b"w").expect("wav");
    }

    #[test]
    fn the_corrected_text_is_the_one_read_back() {
        let s = setup();
        let h = History::start(s.dir.clone(), 3, s.logger.clone());
        let mut e = entry(1);
        e.text = Some("corrected 1".into());
        h.save(e, wav(10));
        h.save(entry(2), wav(10));
        h.flush();
        let texts: Vec<_> = recent_dictations(&s.dir, 9)
            .expect("read")
            .into_iter()
            .map(|(_, t)| t)
            .collect();
        assert_eq!(texts, ["text 2", "corrected 1"]);
    }

    fn dictation_json(raw: &str) -> String {
        serde_json::json!({"schema": 2, "source": "dictation", "raw": raw}).to_string()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut left: Vec<String> = std::fs::read_dir(dir)
            .expect("dir")
            .map(|e| e.expect("e").file_name().into_string().expect("utf8"))
            .collect();
        left.sort();
        left
    }

    #[test]
    fn entries_from_other_apps_are_removed_at_start() {
        let s = setup();
        private_dir(&s);
        let (api, newer_api, junk, future, mine) = (
            entry(1).id,
            entry(2).id,
            entry(3).id,
            entry(4).id,
            entry(5).id,
        );
        put_json(&s.dir, &api, r#"{"schema":1,"raw":"from an app"}"#);
        put_json(
            &s.dir,
            &newer_api,
            r#"{"schema":2,"source":"api","raw":"x"}"#,
        );
        put_json(&s.dir, &junk, "not json");
        put_json(
            &s.dir,
            &future,
            r#"{"schema":3,"source":"dictation","raw":"x"}"#,
        );
        put_json(&s.dir, &mine, &dictation_json("mine"));
        std::fs::write(s.dir.join("notes.txt"), b"x").expect("unrelated");
        let h = History::start_waiting(s.dir.clone(), s.logger.clone());
        h.flush();
        assert_eq!(
            names(&s.dir),
            vec![
                format!("{mine}.json"),
                format!("{mine}.wav"),
                "notes.txt".into()
            ]
        );
        let log = log_text(&s);
        assert!(
            log.contains("history_cleared") && log.contains("\"count\":4"),
            "{log}"
        );
        assert!(!log.contains("from an app"), "no text in the log");
    }

    #[test]
    fn an_entry_that_cannot_be_read_now_is_kept() {
        let s = setup();
        private_dir(&s);
        let id = entry(1).id;
        put_json(&s.dir, &id, &dictation_json("mine"));
        let json = s.dir.join(format!("{id}.json"));
        std::fs::set_permissions(&json, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let h = History::start_waiting(s.dir.clone(), s.logger.clone());
        h.flush();
        std::fs::set_permissions(&json, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert_eq!(
            list(&s.dir).expect("list"),
            vec![id],
            "a read error is not a verdict"
        );
    }

    #[test]
    fn clearing_other_apps_entries_is_quiet_when_there_are_none() {
        let s = setup();
        private_dir(&s);
        put_json(&s.dir, &entry(1).id, &dictation_json("mine"));
        let h = History::start_waiting(s.dir.clone(), s.logger.clone());
        h.flush();
        assert_eq!(list(&s.dir).expect("list"), vec![entry(1).id]);
        assert!(!log_text(&s).contains("history_cleared"));
    }

    #[test]
    fn last_dictation_text_is_the_newest_with_text() {
        let s = setup();
        private_dir(&s);
        put_json(&s.dir, &entry(1).id, &dictation_json("older"));
        put_json(&s.dir, &entry(2).id, &dictation_json("newest with text"));
        put_json(&s.dir, &entry(3).id, &dictation_json(""));
        put_json(&s.dir, &entry(4).id, r#"{"schema":1,"raw":"an app's"}"#);
        assert_eq!(
            last_dictation_text(&s.dir).expect("read").as_deref(),
            Some("newest with text")
        );
    }

    #[test]
    fn recent_dictations_are_the_newest_first() {
        let s = setup();
        private_dir(&s);
        for n in 1..=4 {
            put_json(&s.dir, &entry(n).id, &dictation_json(&format!("text {n}")));
        }
        put_json(&s.dir, &entry(5).id, r#"{"schema":1,"raw":"an app's"}"#);
        let recent = recent_dictations(&s.dir, 2).expect("read");
        assert_eq!(
            recent,
            [
                (entry(4).id, "text 4".to_owned()),
                (entry(3).id, "text 3".to_owned())
            ]
        );
        assert_eq!(
            dictation_text(&s.dir, &entry(1).id).as_deref(),
            Some("text 1")
        );
        assert_eq!(dictation_text(&s.dir, &entry(5).id), None);
        assert_eq!(dictation_text(&s.dir, &entry(9).id), None);
    }

    #[test]
    fn last_dictation_text_is_none_without_entries() {
        let s = setup();
        assert_eq!(last_dictation_text(&s.dir).expect("missing dir"), None);
        private_dir(&s);
        assert_eq!(last_dictation_text(&s.dir).expect("empty dir"), None);
    }
}
