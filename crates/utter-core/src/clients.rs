//! Client names and their tokens. Each client has one token file,
//! `clients/<name>.token` (mode 0600), holding 64 hex characters.
//!
//! Token files are written under a temporary name and moved into place, so a crash never
//! leaves a half-written token. The daemon checks a presented token against every stored
//! token in constant time.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Serialize, Serializer};
use subtle::ConstantTimeEq;

use crate::paths::UtterHome;

const TOKEN_BYTES: usize = 32;
const TOKEN_SUFFIX: &str = ".token";

/// A client's name: 1 to 32 characters of lower-case letters, digits and `-`, not
/// starting with `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientName(String);

impl ClientName {
    /// Whether this is the `utter` command's own token (also used by utter's window).
    pub fn is_command(&self) -> bool {
        self.0 == "cli"
    }
}

/// The name utter's own dictations are kept and logged under (no token can use it).
pub fn reserved() -> ClientName {
    ClientName(RESERVED.to_owned())
}

/// Why a string is not a valid client name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("client names are 1 to 32 characters of a-z, 0-9 and '-', not starting with '-'")]
pub struct BadClientName;

impl FromStr for ClientName {
    type Err = BadClientName;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let ok_char = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        let valid = (1..=32).contains(&s.len()) && !s.starts_with('-') && s.bytes().all(ok_char);
        if valid {
            Ok(ClientName(s.to_owned()))
        } else {
            Err(BadClientName)
        }
    }
}

impl ClientName {
    /// The name as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ClientName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ClientName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// A client's secret token. Its `Debug` output never shows the value, and it has no
/// `==`, which would not be constant-time; check tokens with [`TokenTable::verify`].
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// The token's value, to hand to the client once.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn generate() -> Result<Token, ClientError> {
        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(|e| ClientError::Random(e.to_string()))?;
        Ok(Token(bytes.iter().map(|b| format!("{b:02x}")).collect()))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(…)")
    }
}

/// A problem managing clients.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The client already has a token.
    #[error("client '{0}' already exists; use `utter clients rotate {0}` for a new token")]
    Exists(ClientName),
    /// The name belongs to utter's menu bar app; no token may use it.
    #[error("the name '{0}' is reserved for utter's menu bar app; pick another name")]
    Reserved(ClientName),
    /// No such client.
    #[error("no client named '{0}'")]
    NotFound(ClientName),
    /// The system's random source failed; no token was made.
    #[error("cannot make a random token: {0}")]
    Random(String),
    /// A file system error.
    #[error("{}: {source}", path.display())]
    Io {
        /// Where it happened.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
}

/// Why a file in the clients folder was not loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The file name is not `<valid-name>.token`.
    BadName,
    /// Other users can read or write it.
    TooOpen,
    /// Not a regular file (for example a link).
    NotAFile,
    /// The content is not 64 hex characters.
    Malformed,
    /// Named after utter's menu bar app (`utter.token`), which never uses a token.
    Reserved,
}

/// The client name of utter's own dictations. No token can authenticate as it.
pub const RESERVED: &str = "utter";

/// The token files in utter's clients folder.
#[derive(Debug, Clone)]
pub struct ClientStore {
    dir: PathBuf,
}

impl ClientStore {
    /// The store for a home folder.
    pub fn new(home: &UtterHome) -> ClientStore {
        ClientStore {
            dir: home.clients_dir(),
        }
    }

    /// Creates a client and returns its new token.
    pub fn add(&self, name: &ClientName) -> Result<Token, ClientError> {
        refuse_reserved(name)?;
        let _changing = self.lock_for_change()?;
        let token = Token::generate()?;
        let tmp = self.write_temp(name, &token)?;
        let path = self.path_of(name);
        // A hard link fails if the target exists, so two `add`s can never overwrite.
        let linked = std::fs::hard_link(&tmp.0, &path);
        drop(tmp);
        match linked {
            Ok(()) => Ok(token),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Err(ClientError::Exists(name.clone()))
            }
            Err(source) => Err(ClientError::Io { path, source }),
        }
    }

    /// Replaces a client's token and returns the new one. The old token stops working
    /// once the daemon reloads its clients.
    pub fn rotate(&self, name: &ClientName) -> Result<Token, ClientError> {
        self.rotate_taking(name).map(|(token, _)| token)
    }

    /// Like [`ClientStore::rotate`], also returning the token it replaced (read under
    /// the same lock, so it is the one that stops working), if it was readable.
    pub fn rotate_taking(&self, name: &ClientName) -> Result<(Token, Option<Token>), ClientError> {
        refuse_reserved(name)?;
        let _changing = self.lock_for_change()?;
        let path = self.path_of(name);
        if !path.exists() {
            return Err(ClientError::NotFound(name.clone()));
        }
        let old = read_token_file(&path).ok().map(Token);
        let token = Token::generate()?;
        let tmp = self.write_temp(name, &token)?;
        std::fs::rename(&tmp.0, &path).map_err(|source| ClientError::Io {
            path: path.clone(),
            source,
        })?;
        tmp.keep();
        Ok((token, old))
    }

    /// Deletes a client's token.
    pub fn revoke(&self, name: &ClientName) -> Result<(), ClientError> {
        self.revoke_taking(name).map(|_| ())
    }

    /// Like [`ClientStore::revoke`], also returning the deleted token (read under the
    /// same lock), if it was readable.
    pub fn revoke_taking(&self, name: &ClientName) -> Result<Option<Token>, ClientError> {
        let _changing = self.lock_for_change()?;
        let path = self.path_of(name);
        let old = read_token_file(&path).ok().map(Token);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(old),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err(ClientError::NotFound(name.clone()))
            }
            Err(source) => Err(ClientError::Io { path, source }),
        }
    }

    /// The names of all clients with a token file, sorted.
    pub fn list(&self) -> Result<Vec<ClientName>, ClientError> {
        let mut names: Vec<ClientName> =
            self.entries()?.into_iter().filter_map(|(_, n)| n).collect();
        names.sort();
        Ok(names)
    }

    /// Loads every valid token for the daemon. Files that are not valid are skipped
    /// and listed in [`TokenTable::skipped`].
    pub fn load_all(&self) -> Result<TokenTable, ClientError> {
        let mut table = TokenTable::default();
        for (path, name) in self.entries()? {
            let Some(name) = name else {
                table.skipped.push((path, SkipReason::BadName));
                continue;
            };
            if name.as_str() == RESERVED {
                table.skipped.push((path, SkipReason::Reserved));
                continue;
            }
            match read_token_file(&path) {
                Ok(token) => table.tokens.push((name, token.into_bytes())),
                Err(reason) => table.skipped.push((path, reason)),
            }
        }
        Ok(table)
    }

    /// Reads one client's token, as the daemon would (no links, private, well-formed).
    /// `None` when it is missing or not usable.
    pub fn read(&self, name: &ClientName) -> Option<Token> {
        read_token_file(&self.path_of(name)).ok().map(Token)
    }

    /// The file holding a client's token.
    pub fn token_path(&self, name: &ClientName) -> PathBuf {
        self.path_of(name)
    }

    /// Waits for, then holds until dropped, the lock that makes add, rotate and revoke
    /// run one at a time (so a revoke can never be undone by a rotate running at the same
    /// moment). The daemon only reads and does not take it.
    fn lock_for_change(&self) -> Result<File, ClientError> {
        let io_err = |source| ClientError::Io {
            path: self.dir.clone(),
            source,
        };
        let dir = File::open(&self.dir).map_err(io_err)?;
        dir.lock().map_err(io_err)?;
        Ok(dir)
    }

    fn path_of(&self, name: &ClientName) -> PathBuf {
        self.dir.join(format!("{name}{TOKEN_SUFFIX}"))
    }

    /// Temporary token files left behind by a crash (they hold working tokens). For
    /// `utter doctor` to report.
    pub fn leftovers(&self) -> Result<Vec<PathBuf>, ClientError> {
        let io_err = |source| ClientError::Io {
            path: self.dir.clone(),
            source,
        };
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir).map_err(io_err)? {
            let entry = entry.map_err(io_err)?;
            if entry.file_name().to_str().is_some_and(is_temp_name) {
                out.push(entry.path());
            }
        }
        out.sort();
        Ok(out)
    }

    /// Removes [`leftovers`](Self::leftovers), holding the change lock so a temporary
    /// file that an `add` or `rotate` is still writing is never taken. Returns how many
    /// were removed.
    pub fn remove_leftovers(&self) -> Result<usize, ClientError> {
        let _changing = self.lock_for_change()?;
        let left = self.leftovers()?;
        for path in &left {
            std::fs::remove_file(path).map_err(|source| ClientError::Io {
                path: path.clone(),
                source,
            })?;
        }
        Ok(left.len())
    }

    fn write_temp(&self, name: &ClientName, token: &Token) -> Result<TempFile, ClientError> {
        let mut suffix = [0u8; 6];
        getrandom::fill(&mut suffix).map_err(|e| ClientError::Random(e.to_string()))?;
        let suffix: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        let tmp = self.dir.join(format!(".{name}.tmp-{suffix}"));
        let io_err = |source| ClientError::Io {
            path: tmp.clone(),
            source,
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io_err)?;
        let guard = TempFile(tmp.clone());
        file.write_all(token.as_str().as_bytes()).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
        Ok(guard)
    }

    /// Every non-hidden file in the folder, with its client name when the file name is
    /// `<valid-name>.token`.
    fn entries(&self) -> Result<Vec<(PathBuf, Option<ClientName>)>, ClientError> {
        let io_err = |source| ClientError::Io {
            path: self.dir.clone(),
            source,
        };
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir).map_err(io_err)? {
            let entry = entry.map_err(io_err)?;
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                out.push((entry.path(), None));
                continue;
            };
            if file_name.starts_with('.') {
                continue;
            }
            let name = file_name
                .strip_suffix(TOKEN_SUFFIX)
                .and_then(|n| n.parse().ok());
            out.push((entry.path(), name));
        }
        Ok(out)
    }
}

fn refuse_reserved(name: &ClientName) -> Result<(), ClientError> {
    if name.as_str() == RESERVED {
        return Err(ClientError::Reserved(name.clone()));
    }
    Ok(())
}

/// A temporary file that is removed when dropped, unless kept.
#[derive(Debug)]
struct TempFile(PathBuf);

impl TempFile {
    /// The file has been renamed into place; nothing to remove.
    fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether a file name is one of `write_temp`'s: `.<client>.tmp-<12 hex>`.
fn is_temp_name(file_name: &str) -> bool {
    let Some((client, suffix)) = file_name
        .strip_prefix('.')
        .and_then(|rest| rest.rsplit_once(".tmp-"))
    else {
        return false;
    };
    client.parse::<ClientName>().is_ok()
        && suffix.len() == 12
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Reads one token file safely: the file is opened without following links and
/// without blocking (so a link or a FIFO swapped in cannot redirect or hang the read),
/// checked through the open handle, and read up to just past a token's length. One
/// trailing newline from a hand edit is allowed.
fn read_token_file(path: &Path) -> Result<String, SkipReason> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, Mode::empty()).map_err(|_| SkipReason::NotAFile)?;
    let file = std::fs::File::from(fd);
    let meta = file.metadata().map_err(|_| SkipReason::NotAFile)?;
    if !meta.is_file() {
        return Err(SkipReason::NotAFile);
    }
    if meta.mode() & 0o077 != 0 {
        return Err(SkipReason::TooOpen);
    }
    let mut text = String::new();
    file.take(TOKEN_BYTES as u64 * 2 + 2)
        .read_to_string(&mut text)
        .map_err(|_| SkipReason::Malformed)?;
    let token = text.strip_suffix('\n').unwrap_or(&text);
    let valid = token.len() == TOKEN_BYTES * 2
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if valid {
        Ok(token.to_owned())
    } else {
        Err(SkipReason::Malformed)
    }
}

/// Client tokens held by the daemon.
#[derive(Default, Clone)]
pub struct TokenTable {
    tokens: Vec<(ClientName, Vec<u8>)>,
    skipped: Vec<(PathBuf, SkipReason)>,
}

impl fmt::Debug for TokenTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenTable")
            .field(
                "clients",
                &self
                    .tokens
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("skipped", &self.skipped)
            .finish()
    }
}

impl TokenTable {
    /// The client that owns `presented`, if any. Every stored token is compared, in
    /// constant time, whatever the outcome.
    pub fn verify(&self, presented: &str) -> Option<ClientName> {
        let presented = presented.as_bytes();
        let mut found = None;
        for (name, token) in &self.tokens {
            if bool::from(token.as_slice().ct_eq(presented)) {
                found = Some(name.clone());
            }
        }
        found
    }

    /// How many clients have a token.
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    /// Whether no client has a token.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Files that were not loaded, and why.
    pub fn skipped(&self) -> &[(PathBuf, SkipReason)] {
        &self.skipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::UtterHome;
    use std::os::unix::fs::PermissionsExt;

    fn store() -> (tempfile::TempDir, UtterHome, ClientStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = UtterHome::at(dir.path().join(".utter"));
        home.ensure().expect("ensure");
        let store = ClientStore::new(&home);
        (dir, home, store)
    }

    fn name(s: &str) -> ClientName {
        s.parse().expect("valid name")
    }

    #[test]
    fn the_name_utter_is_refused_by_add_and_rotate() {
        let (_d, home, store) = store();
        assert!(matches!(
            store.add(&name("utter")),
            Err(ClientError::Reserved(_))
        ));
        assert!(!home.clients_dir().join("utter.token").exists());
        assert!(matches!(
            store.rotate(&name("utter")),
            Err(ClientError::Reserved(_))
        ));
    }

    #[test]
    fn a_hand_made_utter_token_never_authenticates_and_can_be_revoked() {
        let (_d, home, store) = store();
        let path = home.clients_dir().join("utter.token");
        std::fs::write(&path, "b".repeat(64)).expect("plant");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let table = store.load_all().expect("load");
        assert_eq!(table.verify(&"b".repeat(64)), None);
        assert_eq!(table.skipped(), &[(path.clone(), SkipReason::Reserved)]);
        store.revoke(&name("utter")).expect("revoke still works");
        assert!(!path.exists());
    }

    #[test]
    fn name_rules() {
        for ok in ["switchboard", "cli", "a", "my-app-2", "0x", &"a".repeat(32)] {
            assert!(ok.parse::<ClientName>().is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "Switchboard",
            "a_b",
            "a.b",
            "../x",
            "a b",
            &"a".repeat(33),
        ] {
            assert!(bad.parse::<ClientName>().is_err(), "{bad}");
        }
    }

    #[test]
    fn add_writes_0600_file_with_64_hex_chars() {
        let (_d, home, store) = store();
        let token = store.add(&name("switchboard")).expect("add");
        let path = home.clients_dir().join("switchboard.token");
        let content = std::fs::read_to_string(&path).expect("read");
        assert_eq!(content, token.as_str());
        assert_eq!(content.len(), 64);
        assert!(
            content
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{content}"
        );
        assert_eq!(
            std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn add_leaves_no_temporary_files() {
        let (_d, home, store) = store();
        store.add(&name("a")).expect("add");
        store.rotate(&name("a")).expect("rotate");
        let names: Vec<_> = std::fs::read_dir(home.clients_dir())
            .expect("dir")
            .map(|e| e.expect("entry").file_name().into_string().expect("utf8"))
            .collect();
        assert_eq!(names, vec!["a.token".to_owned()]);
    }

    #[test]
    fn add_twice_is_exists() {
        let (_d, _h, store) = store();
        store.add(&name("cli")).expect("first");
        assert!(matches!(
            store.add(&name("cli")),
            Err(ClientError::Exists(_))
        ));
    }

    #[test]
    fn rotate_changes_token_and_old_one_fails_verify() {
        let (_d, _h, store) = store();
        let old = store.add(&name("cli")).expect("add");
        let new = store.rotate(&name("cli")).expect("rotate");
        assert_ne!(old.as_str(), new.as_str());
        let table = store.load_all().expect("load");
        assert_eq!(table.verify(old.as_str()), None);
        assert_eq!(table.verify(new.as_str()), Some(name("cli")));
    }

    #[test]
    fn rotate_or_revoke_unknown_is_not_found() {
        let (_d, _h, store) = store();
        assert!(matches!(
            store.rotate(&name("nope")),
            Err(ClientError::NotFound(_))
        ));
        assert!(matches!(
            store.revoke(&name("nope")),
            Err(ClientError::NotFound(_))
        ));
    }

    #[test]
    fn revoke_then_verify_fails() {
        let (_d, _h, store) = store();
        let token = store.add(&name("cli")).expect("add");
        store.revoke(&name("cli")).expect("revoke");
        assert_eq!(store.load_all().expect("load").verify(token.as_str()), None);
    }

    #[test]
    fn list_is_sorted() {
        let (_d, _h, store) = store();
        for n in ["zeta", "alpha", "mid"] {
            store.add(&name(n)).expect("add");
        }
        assert_eq!(
            store.list().expect("list"),
            vec![name("alpha"), name("mid"), name("zeta")]
        );
    }

    #[test]
    fn verify_matches_right_client_among_three() {
        let (_d, _h, store) = store();
        store.add(&name("a")).expect("a");
        let b = store.add(&name("b")).expect("b");
        store.add(&name("c")).expect("c");
        assert_eq!(
            store.load_all().expect("load").verify(b.as_str()),
            Some(name("b"))
        );
    }

    #[test]
    fn verify_rejects_prefix_and_empty() {
        let (_d, _h, store) = store();
        let t = store.add(&name("a")).expect("a");
        let table = store.load_all().expect("load");
        assert_eq!(table.verify(""), None);
        assert_eq!(table.verify(&t.as_str()[..63]), None);
        assert_eq!(table.verify(&format!("{}0", t.as_str())), None);
        assert_eq!(table.verify(&t.as_str().to_uppercase()), None);
    }

    #[test]
    fn token_debug_does_not_show_value() {
        let (_d, _h, store) = store();
        let t = store.add(&name("a")).expect("a");
        let shown = format!("{t:?}");
        assert!(!shown.contains(t.as_str()), "{shown}");
        assert_eq!(shown, "Token(…)");
    }

    #[test]
    fn load_all_skips_world_readable_token_file() {
        let (_d, home, store) = store();
        store.add(&name("good")).expect("good");
        let t = store.add(&name("open")).expect("open");
        let path = home.clients_dir().join("open.token");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let table = store.load_all().expect("load");
        assert_eq!(table.verify(t.as_str()), None);
        assert_eq!(table.skipped().len(), 1);
        assert_eq!(table.skipped()[0].0, path);
    }

    #[test]
    fn revoke_and_rotate_give_back_the_token_they_replaced() {
        let (_d, _home, store) = store();
        let first = store.add(&name("app")).expect("add");
        let (second, old) = store.rotate_taking(&name("app")).expect("rotate");
        assert_eq!(old.expect("old").as_str(), first.as_str());
        let gone = store.revoke_taking(&name("app")).expect("revoke");
        assert_eq!(gone.expect("old").as_str(), second.as_str());
    }

    #[test]
    fn read_gives_back_the_token_add_made() {
        let (_d, _home, store) = store();
        let token = store.add(&name("cli")).expect("add");
        let back = store.read(&name("cli")).expect("read");
        assert_eq!(back.as_str(), token.as_str());
        assert!(store.read(&name("nobody")).is_none());
    }

    #[test]
    fn changes_wait_for_each_other() {
        let (_d, home, store) = store();
        store.add(&name("cli")).expect("add");
        let held = std::fs::File::open(home.clients_dir()).expect("open dir");
        held.lock().expect("hold the clients lock");
        let worker = {
            let store = store.clone();
            std::thread::spawn(move || store.revoke(&name("cli")))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            home.clients_dir().join("cli.token").exists(),
            "revoke must wait for the lock"
        );
        drop(held);
        worker.join().expect("join").expect("revoke");
        assert!(!home.clients_dir().join("cli.token").exists());
        assert!(matches!(
            store.rotate(&name("cli")),
            Err(ClientError::NotFound(_))
        ));
    }

    #[test]
    fn removing_leftovers_waits_for_a_change_in_progress() {
        let (_d, home, store) = store();
        let dir = home.clients_dir();
        std::fs::write(dir.join(".cli.tmp-0123456789ab"), "x").expect("leftover");
        let held = std::fs::File::open(&dir).expect("open dir");
        held.lock().expect("an add is writing its temporary file");
        let worker = {
            let store = store.clone();
            std::thread::spawn(move || store.remove_leftovers())
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            dir.join(".cli.tmp-0123456789ab").exists(),
            "must wait for the lock"
        );
        drop(held);
        let removed = worker.join().expect("join").expect("remove");
        assert_eq!(removed, 1);
        assert!(store.leftovers().expect("list").is_empty());
    }

    #[test]
    fn temp_guard_removes_file_unless_kept() {
        let (_d, home, _store) = store();
        let path = home.clients_dir().join(".x.tmp-000000000000");
        std::fs::write(&path, "t").expect("write");
        drop(TempFile(path.clone()));
        assert!(!path.exists(), "dropped guard removes the file");
        std::fs::write(&path, "t").expect("write");
        TempFile(path.clone()).keep();
        assert!(path.exists(), "kept guard leaves the file");
    }

    #[test]
    fn leftovers_lists_only_stale_token_temp_files() {
        let (_d, home, store) = store();
        let dir = home.clients_dir();
        std::fs::write(dir.join(".cli.tmp-0123456789ab"), "x").expect("leftover");
        std::fs::write(dir.join(".DS_Store"), "x").expect("unrelated");
        store.add(&name("real")).expect("add");
        let found: Vec<_> = store
            .leftovers()
            .expect("leftovers")
            .iter()
            .map(|p| p.file_name().expect("name").to_owned())
            .collect();
        assert_eq!(
            found,
            vec![std::ffi::OsString::from(".cli.tmp-0123456789ab")]
        );
    }

    #[test]
    fn hand_edited_token_with_one_trailing_newline_is_accepted() {
        let (_d, home, store) = store();
        let path = home.clients_dir().join("edited.token");
        let token = "ab".repeat(32);
        std::fs::write(&path, format!("{token}\n")).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert_eq!(
            store.load_all().expect("load").verify(&token),
            Some(name("edited"))
        );
    }

    #[test]
    fn fifo_symlink_and_huge_token_files_are_skipped() {
        let (_d, home, store) = store();
        let dir = home.clients_dir();
        let status = std::process::Command::new("mkfifo")
            .arg(dir.join("pipe.token"))
            .status()
            .expect("mkfifo");
        assert!(status.success());
        let good = store.add(&name("real")).expect("real");
        std::os::unix::fs::symlink(dir.join("real.token"), dir.join("link.token"))
            .expect("symlink");
        std::fs::write(dir.join("huge.token"), "a".repeat(1_000_000)).expect("huge");
        std::fs::set_permissions(
            dir.join("huge.token"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("chmod");
        let table = store
            .load_all()
            .expect("load returns, does not hang on the FIFO");
        assert_eq!(table.verify(good.as_str()), Some(name("real")));
        let mut reasons: Vec<_> = table
            .skipped()
            .iter()
            .map(|(p, r)| (p.file_name().expect("name").to_owned(), *r))
            .collect();
        reasons.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            reasons,
            vec![
                ("huge.token".into(), SkipReason::Malformed),
                ("link.token".into(), SkipReason::NotAFile),
                ("pipe.token".into(), SkipReason::NotAFile),
            ]
        );
    }

    #[test]
    fn load_all_skips_stray_and_malformed_files() {
        let (_d, home, store) = store();
        let dir = home.clients_dir();
        std::fs::write(dir.join("notes.txt"), b"x").expect("stray");
        std::fs::write(dir.join("Bad_Name.token"), "0".repeat(64)).expect("bad name");
        std::fs::write(dir.join("short.token"), "abc").expect("short");
        for f in ["notes.txt", "Bad_Name.token", "short.token"] {
            std::fs::set_permissions(dir.join(f), std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let table = store.load_all().expect("load");
        assert_eq!(table.verify("abc"), None);
        assert_eq!(table.skipped().len(), 3);
    }
}
