//! A utter daemon of its own in a temporary home, with the installed model hard-linked
//! in. It keeps no recordings (`keep_recordings = 0`, and `"keep": false` per request) and
//! shows no notifications.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use utter_core::clients::ClientStore;
use utter_core::paths::UtterHome;
use utter_core::{models, verified};

const PREFIX: &str = "utter-golden-";
/// Written into every temporary root this program makes; only such roots are swept.
const MARKER: &str = ".utter-golden-home";

pub struct Daemon {
    child: Child,
    pub home: UtterHome,
    token: String,
    _tmp: tempfile::TempDir,
}

/// What `/v1/transcribe` answered.
pub struct Reply {
    pub text: String,
    pub ms: u64,
    pub audio_ms: u64,
    pub speech_ms: Option<u64>,
    pub hints_used: bool,
}

pub fn real_home() -> PathBuf {
    std::env::var_os("UTTER_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".utter"),
        PathBuf::from,
    )
}

/// One golden run (or `serve`) at a time on this Mac: two would load two models. Held
/// until the returned file is dropped.
pub fn run_lock(dir: &Path) -> Result<File, String> {
    let path = dir.join("utter-golden.lock");
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err("another golden run is in progress; wait for it to finish".into())
        }
        Err(std::fs::TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}

/// Removes temporary roots left by a golden run that was killed, stopping a daemon still
/// running in one. Call it only while holding [`run_lock`], so no live run is touched.
/// Only folders named like ours, owned by this user, holding our marker, are touched.
pub fn sweep_stale(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let uid = rustix::process::getuid().as_raw();
    'roots: for e in entries.flatten() {
        let ours = e.file_name().to_str().is_some_and(|n| {
            n.strip_prefix(PREFIX).is_some_and(|rest| {
                rest.len() == 6 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        });
        let path = e.path();
        let is_our_dir =
            std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && m.uid() == uid);
        if !ours || !is_our_dir || !path.join(MARKER).is_file() {
            continue;
        }
        let home = UtterHome::at(path.join("h"));
        if home.root().exists() && utter_core::lock::DaemonLock::acquire(&home).is_err() {
            // An orphaned daemon: its run was killed. Stop it, then wait for its lock.
            if let Some(pid) = std::fs::read_to_string(home.lock_file())
                .ok()
                .and_then(|t| t.trim().parse::<u32>().ok())
            {
                let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
            }
            let until = Instant::now() + Duration::from_secs(20);
            while utter_core::lock::DaemonLock::acquire(&home).is_err() {
                if Instant::now() > until {
                    // Still running: leave it rather than pull its files away.
                    eprintln!("golden: a stale utter in {} did not stop", path.display());
                    continue 'roots;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

/// Whether the user's own utter has a model loaded now (two would not fit in 8 GB).
pub fn real_utter_holds_a_model() -> bool {
    let sock = real_home().join("utter.sock");
    if !sock.exists() {
        return false;
    }
    http(
        &sock,
        b"GET /v1/health HTTP/1.1\r\nHost: utter\r\n\r\n",
        Duration::from_secs(3),
    )
    .is_ok_and(|(_, body)| body["models"][0]["loaded"] == true)
}

impl Daemon {
    /// Starts utter with `model_id` and waits for its self-test to pass.
    pub fn start(utter: &Path, model_id: &str, use_hints: bool) -> Result<Daemon, String> {
        let entry = models::find(model_id).ok_or_else(|| format!("unknown model {model_id}"))?;
        let installed = real_home().join("models");
        let tmp = tempfile::Builder::new()
            .prefix(PREFIX)
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .map_err(|e| e.to_string())?;
        std::fs::write(tmp.path().join(MARKER), b"").map_err(|e| e.to_string())?;
        let home = UtterHome::at(tmp.path().join("h"));
        home.ensure().map_err(|e| e.to_string())?;
        let silence = models::silence_for(models::LIST, entry);
        for name in std::iter::once(entry.file).chain(silence.map(|e| e.file)) {
            let from = installed.join(name);
            if !from.exists() {
                return Err(format!(
                    "{} is not downloaded; `utter models download {}`",
                    name,
                    models::by_file(name).map_or(name, |e| e.id)
                ));
            }
            let to = home.models_dir().join(name);
            std::fs::hard_link(&from, &to).map_err(|e| {
                format!("linking {name} (must be on the same disk as ~/.utter): {e}")
            })?;
            verify(&home, &to)?;
        }
        std::fs::write(
            home.config_file(),
            format!(
                "model = \"{model_id}\"\nkeep_recordings = 0\nuse_hints = {use_hints}\nnotifications = false\n"
            ),
        )
        .map_err(|e| e.to_string())?;
        let token = ClientStore::new(&home)
            .add(&"golden".parse().expect("name"))
            .map_err(|e| e.to_string())?
            .as_str()
            .to_owned();
        let stderr = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(tmp.path().join("stderr.log"))
            .map_err(|e| e.to_string())?;
        let child = Command::new(utter)
            .arg("daemon")
            .env("UTTER_HOME", home.root())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .map_err(|e| format!("starting {}: {e}", utter.display()))?;
        let d = Daemon {
            child,
            home,
            token,
            _tmp: tmp,
        };
        d.wait_ready(use_hints)?;
        Ok(d)
    }

    fn wait_ready(&self, use_hints: bool) -> Result<(), String> {
        let started = Instant::now();
        loop {
            let log =
                std::fs::read_to_string(self.home.logs_dir().join("utter.log")).unwrap_or_default();
            if let Some(line) = log.lines().find(|l| l.contains("\"self_test_done\"")) {
                if !line.contains("\"result\":\"passed\"") {
                    return Err(format!("the self-test did not pass: {line}"));
                }
                let h = self.health();
                if h["state"] == "ready" && (!use_hints || h["models"][0]["hints"] == true) {
                    return Ok(());
                }
            }
            if started.elapsed() > Duration::from_secs(240) {
                return Err(format!(
                    "utter was not ready within 240 s: {}",
                    self.health()
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn health(&self) -> serde_json::Value {
        http(
            &self.home.socket(),
            b"GET /v1/health HTTP/1.1\r\nHost: utter\r\n\r\n",
            Duration::from_secs(3),
        )
        .map_or(serde_json::Value::Null, |(_, b)| b)
    }

    /// The graphics memory the model holds now.
    pub fn graphics_mb(&self) -> Option<u64> {
        let request = format!(
            "GET /v1/status HTTP/1.1\r\nHost: utter\r\nAuthorization: Bearer {}\r\n\r\n",
            self.token
        );
        let (_, body) = http(
            &self.home.socket(),
            request.as_bytes(),
            Duration::from_secs(3),
        )
        .ok()?;
        body["memory"]["graphics_mb"].as_u64()
    }

    /// Sends one clip. An error never includes the text utter wrote.
    pub fn transcribe(&self, wav: &[u8], hints: &[String]) -> Result<Reply, String> {
        let options = serde_json::json!({"keep": false, "hints": hints});
        let boundary = "utterGoldenBoundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(wav);
        body.extend_from_slice(
            format!(
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\nContent-Type: application/json\r\n\r\n{options}\r\n--{boundary}--\r\n"
            )
            .as_bytes(),
        );
        let mut req = format!(
            "POST /v1/transcribe HTTP/1.1\r\nHost: utter\r\nAuthorization: Bearer {}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.token,
            body.len()
        )
        .into_bytes();
        req.extend_from_slice(&body);
        let (status, r) = http(&self.home.socket(), &req, Duration::from_secs(600))?;
        if status != 200 {
            return Err(format!("utter answered {status} ({})", r["error"]));
        }
        let text = r["text"]
            .as_str()
            .ok_or("utter answered 200 without text")?
            .to_owned();
        let n = |k: &str| r[k].as_u64().unwrap_or(0);
        Ok(Reply {
            text,
            ms: n("ms"),
            audio_ms: n("audio_ms"),
            speech_ms: r["speech_ms"].as_u64(),
            hints_used: r["hints_used"] == true,
        })
    }

    /// The worker's peak memory since it started, from the last `transcribe_done` line.
    pub fn last_peak_mb(&self) -> Option<u64> {
        let log = std::fs::read_to_string(self.home.logs_dir().join("utter.log")).ok()?;
        log.lines()
            .rev()
            .find(|l| l.contains("\"transcribe_done\""))
            .and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .and_then(|v| v["peak_mb"].as_u64())
    }

    /// Files in the history folder (there must be none: nothing is kept).
    pub fn kept_files(&self) -> usize {
        std::fs::read_dir(self.home.history_dir()).map_or(0, |d| d.flatten().count())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Command::new("/bin/kill")
            .arg(self.child.id().to_string())
            .status();
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Records `file` as verified after checking its hash, as `utter models download` does.
fn verify(home: &UtterHome, file: &Path) -> Result<(), String> {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let entry = models::by_file(name).ok_or_else(|| format!("{name} is not a listed file"))?;
    let record = verified::hash_file(file, |_| {}).map_err(|e| e.to_string())?;
    if record.sha256 != entry.sha256 {
        return Err(format!(
            "{name} does not match its listed checksum; `utter doctor`"
        ));
    }
    let path = verified::path(home);
    let mut all = verified::load(&path);
    all.set(record);
    verified::save(&path, &all).map_err(|e| e.to_string())
}

fn http(
    sock: &Path,
    request: &[u8],
    timeout: Duration,
) -> Result<(u16, serde_json::Value), String> {
    let mut s = UnixStream::connect(sock).map_err(|e| format!("connecting: {e}"))?;
    s.set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    s.write_all(request).map_err(|e| format!("sending: {e}"))?;
    let mut out = Vec::new();
    s.read_to_end(&mut out)
        .map_err(|e| format!("reading: {e}"))?;
    let text = String::from_utf8_lossy(&out);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    Ok((
        status,
        serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(dir: &Path, name: &str, marker: bool) -> PathBuf {
        let p = dir.join(name);
        std::fs::create_dir_all(p.join("h")).expect("mkdir");
        if marker {
            std::fs::write(p.join(MARKER), b"").expect("marker");
        }
        p
    }

    #[test]
    fn the_sweep_removes_only_our_marked_roots() {
        let dir = tempfile::tempdir().expect("dir");
        let stale = root(dir.path(), "utter-golden-Ab12Cd", true);
        let no_home = dir.path().join("utter-golden-Ee34Ff");
        std::fs::create_dir(&no_home).expect("mkdir");
        std::fs::write(no_home.join(MARKER), b"").expect("marker");
        let unmarked = root(dir.path(), "utter-golden-Zz99Yy", false);
        let staged = root(dir.path(), "utter-golden-recordings", true);
        let other = root(dir.path(), "something-else", true);
        sweep_stale(dir.path());
        assert!(!stale.exists(), "a marked, unlocked root of ours goes");
        assert!(
            !no_home.exists(),
            "one killed before its home existed goes too"
        );
        assert!(unmarked.exists(), "no marker: not ours");
        assert!(staged.exists(), "a name not shaped like ours stays");
        assert!(other.exists());
    }

    #[test]
    fn only_one_run_at_a_time() {
        let dir = tempfile::tempdir().expect("dir");
        let first = run_lock(dir.path()).expect("first");
        assert!(run_lock(dir.path()).is_err_and(|e| e.contains("in progress")));
        drop(first);
        run_lock(dir.path()).expect("free again");
    }
}
