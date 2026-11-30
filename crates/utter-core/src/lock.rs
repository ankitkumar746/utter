//! One daemon at a time: an exclusive lock on utter's home folder itself.
//!
//! The lock is held for the daemon's whole life and released by the operating system
//! when the process ends, even if it is killed, so nothing left behind ever blocks a new
//! daemon. Locking the folder rather than a file means deleting a file cannot defeat it.
//! `utter.lock` only records the running daemon's process ID. The socket file is only
//! removed while holding the lock, so a second daemon can never delete the socket of one
//! that is running.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;

use crate::paths::UtterHome;

/// Proof that this process is the only utter daemon for a home folder.
#[derive(Debug)]
pub struct DaemonLock {
    _home: File,
}

/// Why the lock could not be taken.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another daemon holds the lock.
    #[error("utter is already running{}", pid.map(|p| format!(" (process {p})")).unwrap_or_default())]
    AlreadyRunning {
        /// The other daemon's process ID, if it could be read.
        pid: Option<u32>,
    },
    /// A file system error.
    #[error("cannot use the lock file: {0}")]
    Io(#[from] io::Error),
}

impl DaemonLock {
    /// Takes the exclusive lock and records this process's ID in the lock file.
    pub fn acquire(home: &UtterHome) -> Result<DaemonLock, LockError> {
        let dir = File::open(home.root())?;
        match dir.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(LockError::AlreadyRunning {
                    pid: read_lock_pid(home),
                });
            }
            Err(TryLockError::Error(e)) => return Err(LockError::Io(e)),
        }
        // A link here would make the truncate below empty some other file. Holding the
        // folder lock, a link can be removed safely (only the link goes).
        let path = home.lock_file();
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            std::fs::remove_file(&path)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&path)?;
        writeln!(file, "{}", std::process::id())?;
        file.sync_data()?;
        Ok(DaemonLock { _home: dir })
    }

    /// Removes a socket file left behind by a daemon that did not shut down cleanly.
    pub fn remove_stale_socket(&self, home: &UtterHome) -> io::Result<()> {
        match std::fs::remove_file(home.socket()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The process ID recorded in the lock file, if any. It names the running daemon only
/// while the lock is held; after a crash it is the ID of the dead process.
pub fn read_lock_pid(home: &UtterHome) -> Option<u32> {
    let mut text = String::new();
    File::open(home.lock_file())
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::UtterHome;

    fn fresh() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = UtterHome::at(dir.path().join(".utter"));
        home.ensure().expect("ensure");
        (dir, home)
    }

    #[test]
    fn second_lock_fails_with_first_pid() {
        let (_d, home) = fresh();
        let _first = DaemonLock::acquire(&home).expect("first");
        match DaemonLock::acquire(&home) {
            Err(LockError::AlreadyRunning { pid }) => assert_eq!(pid, Some(std::process::id())),
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
    }

    #[test]
    fn deleting_the_lock_file_does_not_let_a_second_daemon_in() {
        let (_d, home) = fresh();
        let _first = DaemonLock::acquire(&home).expect("first");
        std::fs::remove_file(home.lock_file()).expect("someone deletes the lock file");
        assert!(matches!(
            DaemonLock::acquire(&home),
            Err(LockError::AlreadyRunning { .. })
        ));
    }

    #[test]
    fn lock_released_on_drop() {
        let (_d, home) = fresh();
        drop(DaemonLock::acquire(&home).expect("first"));
        DaemonLock::acquire(&home).expect("again");
    }

    #[test]
    fn pid_is_readable_while_held() {
        let (_d, home) = fresh();
        let _lock = DaemonLock::acquire(&home).expect("lock");
        assert_eq!(read_lock_pid(&home), Some(std::process::id()));
    }

    #[test]
    fn stale_socket_removed_only_with_lock() {
        let (_d, home) = fresh();
        std::fs::write(home.socket(), b"").expect("fake socket");
        let lock = DaemonLock::acquire(&home).expect("lock");
        lock.remove_stale_socket(&home).expect("remove");
        assert!(!home.socket().exists());
        lock.remove_stale_socket(&home)
            .expect("removing nothing is fine");
    }

    #[test]
    fn stale_lock_file_from_killed_daemon_is_not_a_block() {
        let (_d, home) = fresh();
        std::fs::write(home.lock_file(), b"999999\n").expect("leftover");
        let _lock = DaemonLock::acquire(&home).expect("acquire over leftover file");
        assert_eq!(read_lock_pid(&home), Some(std::process::id()));
    }

    #[test]
    fn lock_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, home) = fresh();
        let _lock = DaemonLock::acquire(&home).expect("lock");
        let mode = std::fs::metadata(home.lock_file())
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn lock_file_link_is_not_followed() {
        let (d, home) = fresh();
        let victim = d.path().join("victim.txt");
        std::fs::write(&victim, "keep me").expect("victim");
        std::os::unix::fs::symlink(&victim, home.lock_file()).expect("symlink");
        let _ = DaemonLock::acquire(&home);
        assert_eq!(std::fs::read_to_string(&victim).expect("read"), "keep me");
    }
}
