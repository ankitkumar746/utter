//! What utter has verified in `models/`: for each file, its size, modification time,
//! inode and SHA-256 at the moment it was checked (`state/models.json`). Before a load,
//! the cheap part (size, modification time, inode) is compared again; the hash is
//! computed only when a file is verified.

use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths::UtterHome;
use crate::statefile::{read_capped, write_atomic};

/// The records file is small; anything larger is not ours.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// One verified file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// The file's name in `models/`.
    pub file: String,
    /// Size in bytes.
    pub size: u64,
    /// Modification time, seconds and nanoseconds.
    pub mtime: i64,
    /// Nanoseconds part of the modification time.
    pub mtime_nsec: i64,
    /// Inode number.
    pub ino: u64,
    /// SHA-256, lower-case hex.
    pub sha256: String,
}

/// All verified files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verified {
    /// One record per file name.
    pub files: Vec<FileRecord>,
}

impl Verified {
    /// The record for `file`, if verified.
    pub fn get(&self, file: &str) -> Option<&FileRecord> {
        self.files.iter().find(|r| r.file == file)
    }

    /// Adds or replaces the record for its file.
    pub fn set(&mut self, record: FileRecord) {
        self.remove(&record.file);
        self.files.push(record);
        self.files.sort_by(|a, b| a.file.cmp(&b.file));
    }

    /// Forgets `file`.
    pub fn remove(&mut self, file: &str) {
        self.files.retain(|r| r.file != file);
    }
}

/// The records file.
pub fn path(home: &UtterHome) -> PathBuf {
    home.state_dir().join("models.json")
}

/// Reads the records; a missing, unreadable or damaged file reads as none verified.
pub fn load(path: &Path) -> Verified {
    read_capped(path, MAX_FILE_BYTES)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes the records (0600, through a temporary file and a rename).
pub fn save(path: &Path, verified: &Verified) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(verified).map_err(io::Error::other)?;
    write_atomic(path, &bytes)
}

/// A verified file's cheap signature, handed to the worker so it can check the file it
/// opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCheck {
    /// Size in bytes.
    pub size: u64,
    /// Modification time, seconds.
    pub mtime: i64,
    /// Nanoseconds part of the modification time.
    pub mtime_nsec: i64,
    /// Inode number.
    pub ino: u64,
}

impl FileCheck {
    /// The signature in a verification record.
    pub fn of(record: &FileRecord) -> FileCheck {
        FileCheck {
            size: record.size,
            mtime: record.mtime,
            mtime_nsec: record.mtime_nsec,
            ino: record.ino,
        }
    }
}

/// Opens `path` (not following a link) and keeps it open only if it is a regular file
/// matching `check`. Reading the open file then reads exactly what was checked, even if
/// the name is replaced afterwards.
pub fn open_checked(path: &Path, check: &FileCheck) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let m = file.metadata()?;
    let same = m.is_file()
        && m.size() == check.size
        && m.mtime() == check.mtime
        && m.mtime_nsec() == check.mtime_nsec
        && m.ino() == check.ino;
    if same {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file changed since utter checked it",
        ))
    }
}

/// Whether the file at `path` is still the one `record` describes: a regular file (not a
/// link) with the same size, modification time and inode.
pub fn still_matches(record: &FileRecord, path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        m.file_type().is_file()
            && m.size() == record.size
            && m.mtime() == record.mtime
            && m.mtime_nsec() == record.mtime_nsec
            && m.ino() == record.ino
    })
}

/// The SHA-256 of a regular file (links are not followed), read in 1 MiB pieces;
/// `progress` gets the bytes read so far. Returns the hash and a record of the file as
/// it was when hashing started.
pub fn hash_file(path: &Path, mut progress: impl FnMut(u64)) -> io::Result<FileRecord> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(done);
    }
    Ok(FileRecord {
        file: name.to_owned(),
        size: meta.size(),
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        ino: meta.ino(),
        sha256: hex(&hasher.finalize()),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_of_a_known_text() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("abc.bin");
        std::fs::write(&p, b"abc").expect("write");
        let mut seen = 0;
        let r = hash_file(&p, |n| seen = n).expect("hash");
        assert_eq!(
            r.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!((r.file.as_str(), r.size, seen), ("abc.bin", 3, 3));
    }

    #[test]
    fn links_are_not_hashed() {
        let dir = tempfile::tempdir().expect("dir");
        let real = dir.path().join("real");
        std::fs::write(&real, b"abc").expect("write");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        assert!(hash_file(&link, |_| {}).is_err());
    }

    #[test]
    fn a_changed_replaced_or_linked_file_no_longer_matches() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, b"model").expect("write");
        let r = hash_file(&p, |_| {}).expect("hash");
        assert!(still_matches(&r, &p));
        std::fs::write(&p, b"other").expect("rewrite");
        let touched = std::fs::File::options().write(true).open(&p).expect("open");
        touched
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .expect("touch");
        assert!(!still_matches(&r, &p), "same size, new time");
        let r = hash_file(&p, |_| {}).expect("hash");
        let other = dir.path().join("new");
        std::fs::write(&other, b"other").expect("write");
        std::fs::rename(&other, &p).expect("replace");
        assert!(!still_matches(&r, &p), "new inode");
        std::fs::remove_file(&p).expect("rm");
        std::os::unix::fs::symlink(dir.path().join("x"), &p).expect("link");
        assert!(!still_matches(&r, &p), "a link");
        std::fs::remove_file(&p).expect("rm");
        assert!(!still_matches(&r, &p), "missing");
    }

    #[test]
    fn another_file_with_the_same_size_and_time_does_not_match() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, b"model").expect("write");
        let r = hash_file(&p, |_| {}).expect("hash");
        let other = dir.path().join("other");
        std::fs::write(&other, b"evil!").expect("write");
        let meta = std::fs::metadata(&p).expect("meta");
        let time = rustix::fs::Timestamps {
            last_access: rustix::fs::Timespec {
                tv_sec: meta.atime(),
                tv_nsec: meta.atime_nsec() as _,
            },
            last_modification: rustix::fs::Timespec {
                tv_sec: meta.mtime(),
                tv_nsec: meta.mtime_nsec() as _,
            },
        };
        rustix::fs::utimensat(rustix::fs::CWD, &other, &time, rustix::fs::AtFlags::empty())
            .expect("set time");
        std::fs::rename(&other, &p).expect("swap in");
        let now = std::fs::metadata(&p).expect("meta");
        assert_eq!(
            (now.size(), now.mtime(), now.mtime_nsec()),
            (r.size, r.mtime, r.mtime_nsec)
        );
        assert!(!still_matches(&r, &p), "only the inode tells them apart");
    }

    #[test]
    fn open_checked_opens_only_the_recorded_file() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("m.gguf");
        std::fs::write(&p, b"model").expect("write");
        let r = hash_file(&p, |_| {}).expect("hash");
        let check = FileCheck::of(&r);
        let file = open_checked(&p, &check).expect("the recorded file opens");
        assert_eq!(file.metadata().expect("meta").len(), 5);

        std::fs::write(&p, b"model, changed").expect("change");
        assert!(
            open_checked(&p, &check).is_err(),
            "a changed file is refused"
        );

        let link = dir.path().join("link.gguf");
        std::os::unix::fs::symlink(&p, &link).expect("link");
        let r = hash_file(&p, |_| {}).expect("hash");
        assert!(
            open_checked(&link, &FileCheck::of(&r)).is_err(),
            "a link is refused"
        );
    }

    #[test]
    fn records_round_trip_and_damage_reads_as_empty() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("models.json");
        let mut v = Verified::default();
        let rec = |name: &str| FileRecord {
            file: name.into(),
            size: 1,
            mtime: 2,
            mtime_nsec: 3,
            ino: 4,
            sha256: "ab".into(),
        };
        v.set(rec("b"));
        v.set(rec("a"));
        v.set(rec("a"));
        assert_eq!(v.files.len(), 2);
        save(&file, &v).expect("save");
        assert_eq!(load(&file), v);
        v.remove("a");
        assert!(v.get("a").is_none() && v.get("b").is_some());
        std::fs::write(&file, b"{not json").expect("damage");
        assert_eq!(load(&file), Verified::default());
        assert_eq!(load(&dir.path().join("missing")), Verified::default());
    }
}
