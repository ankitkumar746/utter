//! The layout of utter's home folder (`~/.utter` by default) and its permission checks.
//!
//! Every folder is private to the user (mode 0700). utter refuses to run from a folder
//! that another user owns or that others can read, because the socket, the client tokens
//! and the kept recordings live there.

use std::ffi::OsString;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Environment variable that points utter at a different home folder (tests and
/// development). The contract's socket path is the default, `~/.utter/utter.sock`.
pub const HOME_ENV: &str = "UTTER_HOME";

const SUBFOLDERS: [&str; 6] = ["clients", "models", "history", "feedback", "logs", "state"];

/// utter's home folder and the paths inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UtterHome {
    root: PathBuf,
}

/// A problem with utter's home folder. Messages say how to fix it.
#[derive(Debug, thiserror::Error)]
pub enum HomeError {
    /// Neither `UTTER_HOME` nor `HOME` is set.
    #[error("cannot find your home folder: HOME is not set")]
    NoHome,
    /// `UTTER_HOME` is a relative path.
    #[error("UTTER_HOME must be an absolute path, got {}", .0.display())]
    NotAbsolute(PathBuf),
    /// The home folder does not exist.
    #[error("{} does not exist; run `utter setup`", .0.display())]
    Missing(PathBuf),
    /// Something other than a folder is in the way.
    #[error("{} should be a folder but is not; move it away and run `utter setup`", .0.display())]
    NotADirectory(PathBuf),
    /// The folder belongs to another user.
    #[error("{} belongs to another user; utter only runs from your own folder", .0.display())]
    WrongOwner(PathBuf),
    /// Others can read or enter the folder.
    #[error("{} is open to other users (mode {mode:o}); run `chmod 700 {}`", path.display(), path.display())]
    TooOpen {
        /// The folder.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// A file system error.
    #[error("{}: {source}", path.display())]
    Io {
        /// Where it happened.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
}

impl UtterHome {
    /// The home folder from the environment: `$UTTER_HOME`, else `$HOME/.utter`.
    pub fn resolve() -> Result<UtterHome, HomeError> {
        Self::resolve_from(std::env::var_os(HOME_ENV), std::env::var_os("HOME"))
    }

    /// Same as [`UtterHome::resolve`], with the environment passed in (for tests).
    pub fn resolve_from(
        utter_home: Option<OsString>,
        home: Option<OsString>,
    ) -> Result<UtterHome, HomeError> {
        if let Some(dir) = utter_home.filter(|d| !d.is_empty()) {
            let dir = PathBuf::from(dir);
            if !dir.is_absolute() {
                return Err(HomeError::NotAbsolute(dir));
            }
            return Ok(UtterHome { root: dir });
        }
        match home.filter(|h| !h.is_empty()) {
            Some(h) => Ok(UtterHome {
                root: PathBuf::from(h).join(".utter"),
            }),
            None => Err(HomeError::NoHome),
        }
    }

    /// A home folder at an explicit path.
    pub fn at(root: impl Into<PathBuf>) -> UtterHome {
        UtterHome { root: root.into() }
    }

    /// The home folder itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The API socket.
    pub fn socket(&self) -> PathBuf {
        self.root.join("utter.sock")
    }

    /// The daemon lock file.
    pub fn lock_file(&self) -> PathBuf {
        self.root.join("utter.lock")
    }

    /// The settings file.
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// The user's own word list (see [`crate::words`]).
    pub fn words_file(&self) -> PathBuf {
        self.root.join("words.toml")
    }

    /// One token file per client.
    pub fn clients_dir(&self) -> PathBuf {
        self.root.join("clients")
    }

    /// Downloaded models.
    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    /// Kept recordings ("keep the last N").
    pub fn history_dir(&self) -> PathBuf {
        self.root.join("history")
    }

    /// Recordings the user gave feedback on (later).
    pub fn feedback_dir(&self) -> PathBuf {
        self.root.join("feedback")
    }

    /// Small state files (learned speed, licence acceptances).
    pub fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    /// The log files.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Creates the home folder and its sub-folders with mode 0700 where missing, then
    /// checks them. Existing folders are never loosened or silently tightened: an open
    /// folder is reported so the user can see what was wrong.
    pub fn ensure(&self) -> Result<(), HomeError> {
        for dir in std::iter::once(self.root.clone()).chain(self.subfolders()) {
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(HomeError::Io { path: dir, source }),
            }
        }
        self.check()
    }

    /// Checks that the home folder exists, and that it and every existing sub-folder is
    /// a folder owned by this user with no access for anyone else.
    pub fn check(&self) -> Result<(), HomeError> {
        if !self.root.exists() {
            return Err(HomeError::Missing(self.root.clone()));
        }
        check_private_dir(&self.root)?;
        for dir in self.subfolders() {
            if let Ok(meta) = dir.symlink_metadata() {
                // A link could send recordings or logs outside utter's folder.
                if !meta.is_dir() {
                    return Err(HomeError::NotADirectory(dir));
                }
                check_private_dir(&dir)?;
            }
        }
        Ok(())
    }

    fn subfolders(&self) -> impl Iterator<Item = PathBuf> + '_ {
        SUBFOLDERS.iter().map(|name| self.root.join(name))
    }
}

fn check_private_dir(dir: &Path) -> Result<(), HomeError> {
    let meta = std::fs::metadata(dir).map_err(|source| HomeError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if !meta.is_dir() {
        return Err(HomeError::NotADirectory(dir.to_path_buf()));
    }
    if meta.uid() != rustix::process::getuid().as_raw() {
        return Err(HomeError::WrongOwner(dir.to_path_buf()));
    }
    let mode = meta.mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(HomeError::TooOpen {
            path: dir.to_path_buf(),
            mode,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    fn fresh() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = UtterHome::at(dir.path().join(".utter"));
        (dir, home)
    }

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn ensure_creates_folders_0700() {
        let (_d, home) = fresh();
        home.ensure().expect("ensure");
        for p in [
            home.root().to_path_buf(),
            home.clients_dir(),
            home.models_dir(),
            home.history_dir(),
            home.feedback_dir(),
            home.logs_dir(),
            home.state_dir(),
        ] {
            assert!(p.is_dir(), "{}", p.display());
            assert_eq!(mode(&p), 0o700, "{}", p.display());
        }
    }

    #[test]
    fn check_passes_on_fresh_home() {
        let (_d, home) = fresh();
        home.ensure().expect("ensure");
        home.check().expect("check");
    }

    #[test]
    fn ensure_is_repeatable() {
        let (_d, home) = fresh();
        home.ensure().expect("first");
        home.ensure().expect("second");
    }

    #[test]
    fn check_rejects_group_readable_root() {
        let (_d, home) = fresh();
        home.ensure().expect("ensure");
        std::fs::set_permissions(home.root(), std::fs::Permissions::from_mode(0o750))
            .expect("chmod");
        match home.check() {
            Err(HomeError::TooOpen { mode, .. }) => assert_eq!(mode, 0o750),
            other => panic!("expected TooOpen, got {other:?}"),
        }
    }

    #[test]
    fn check_rejects_open_subfolder() {
        let (_d, home) = fresh();
        home.ensure().expect("ensure");
        std::fs::set_permissions(home.clients_dir(), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert!(matches!(home.check(), Err(HomeError::TooOpen { .. })));
    }

    #[test]
    fn ensure_does_not_loosen_or_hide_an_open_root() {
        let (_d, home) = fresh();
        std::fs::create_dir(home.root()).expect("mkdir");
        std::fs::set_permissions(home.root(), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert!(matches!(home.ensure(), Err(HomeError::TooOpen { .. })));
    }

    #[test]
    fn check_rejects_file_where_folder_expected() {
        let (_d, home) = fresh();
        home.ensure().expect("ensure");
        std::fs::remove_dir(home.logs_dir()).expect("rmdir");
        std::fs::write(home.logs_dir(), b"").expect("file");
        assert!(matches!(home.check(), Err(HomeError::NotADirectory(_))));
    }

    #[test]
    fn check_reports_missing_root() {
        let (_d, home) = fresh();
        assert!(matches!(home.check(), Err(HomeError::Missing(_))));
    }

    #[test]
    fn utter_home_env_overrides_default() {
        let home = UtterHome::resolve_from(
            Some(OsString::from("/x/custom")),
            Some(OsString::from("/Users/a")),
        )
        .expect("resolve");
        assert_eq!(home.root(), std::path::Path::new("/x/custom"));
    }

    #[test]
    fn default_is_dot_utter_in_home() {
        let home =
            UtterHome::resolve_from(None, Some(OsString::from("/Users/a"))).expect("resolve");
        assert_eq!(home.root(), std::path::Path::new("/Users/a/.utter"));
        assert_eq!(
            home.socket(),
            std::path::Path::new("/Users/a/.utter/utter.sock")
        );
        assert_eq!(
            home.lock_file(),
            std::path::Path::new("/Users/a/.utter/utter.lock")
        );
        assert_eq!(
            home.config_file(),
            std::path::Path::new("/Users/a/.utter/config.toml")
        );
    }

    #[test]
    fn empty_or_missing_home_is_an_error() {
        assert!(matches!(
            UtterHome::resolve_from(None, None),
            Err(HomeError::NoHome)
        ));
        assert!(matches!(
            UtterHome::resolve_from(Some(OsString::new()), None),
            Err(HomeError::NoHome)
        ));
    }

    #[test]
    fn relative_utter_home_is_rejected() {
        assert!(matches!(
            UtterHome::resolve_from(Some(OsString::from("rel/dir")), None),
            Err(HomeError::NotAbsolute(_))
        ));
    }

    #[test]
    fn errors_say_how_to_fix() {
        let e = HomeError::TooOpen {
            path: "/a/.utter".into(),
            mode: 0o755,
        };
        assert!(e.to_string().contains("chmod 700 /a/.utter"), "{e}");
    }

    #[test]
    fn symlinked_subfolder_is_refused() {
        let (d, home) = fresh();
        home.ensure().expect("ensure");
        let elsewhere = d.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("elsewhere");
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        std::fs::remove_dir(home.history_dir()).expect("rm");
        std::os::unix::fs::symlink(&elsewhere, home.history_dir()).expect("symlink");
        assert!(home.check().is_err());
    }
}
