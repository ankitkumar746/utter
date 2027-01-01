//! `utter models download` against a local HTTP server: good, truncated, oversized and
//! wrong files, redirects, an existing file to adopt, and the one-at-a-time lock.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use utter_core::download::{
    Done, DownloadError, Step, fetch_from, fetch_while, is_verified, remove,
};
use utter_core::models::{Entry, Kind};
use utter_core::paths::UtterHome;

const BODY: &[u8] = b"pretend this is a speech model";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn sha(bytes: &[u8]) -> String {
    use std::process::Command;
    let dir = tempfile::tempdir().expect("dir");
    let p = dir.path().join("b");
    std::fs::write(&p, bytes).expect("write");
    let out = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(&p)
        .output()
        .expect("shasum");
    String::from_utf8(out.stdout).expect("utf8")[..64].to_owned()
}

fn entry(path: &'static str, sha256: &'static str) -> Entry {
    Entry {
        id: "test-model",
        kind: Kind::Speech,
        name: "Test",
        about: "Test",
        file: "test-model.gguf",
        repo: "r/m",
        commit: COMMIT,
        path,
        size: BODY.len() as u64,
        sha256,
        licence: "Test",
        licence_url: "https://example.com",
        languages: &["en"],
        hints: false,
        live: false,
        silence: None,
        needs_silence: false,
        on_cpu: false,
        in_setup: true,
        memory_mb: 1,
        graphics_mb: 0,
        engines: &["e"],
        words_wrong_per_mille: None,
    }
}

/// Serves a few paths; counts requests.
struct Server {
    base: String,
    hits: Arc<AtomicUsize>,
    /// Bytes the endless route managed to send.
    endless_sent: Arc<AtomicU64>,
}

fn server() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!(
        "http://127.0.0.1:{}",
        listener.local_addr().expect("addr").port()
    );
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let endless_sent = Arc::new(AtomicU64::new(0));
    let sent = endless_sent.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split_whitespace().nth(1).unwrap_or("").to_owned();
            let name = path.rsplit('/').next().unwrap_or("").to_owned();
            let ok = |s: &mut std::net::TcpStream, body: &[u8], len: Option<usize>| {
                let head = match len {
                    Some(l) => format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {l}\r\nConnection: close\r\n\r\n"
                    ),
                    None => "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_owned(),
                };
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body);
            };
            match name.as_str() {
                "good" => ok(&mut s, BODY, Some(BODY.len())),
                "short" => ok(&mut s, &BODY[..10], Some(BODY.len())),
                "long-unannounced" => ok(&mut s, &[b'x'; 4096], None),
                "long-announced" => ok(&mut s, &[b'x'; 4096], Some(4096)),
                "wrong" => ok(&mut s, &vec![b'y'; BODY.len()], Some(BODY.len())),
                "endless" => {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                    let chunk = [b'z'; 16 * 1024];
                    while s.write_all(&chunk).is_ok() {
                        sent.fetch_add(chunk.len() as u64, Ordering::SeqCst);
                    }
                }
                "stuck" => {
                    ok(&mut s, &BODY[..10], Some(BODY.len()));
                    // Until curl is gone.
                    let _ = s.read(&mut buf);
                }
                "redirect-ftp" => {
                    let _ = s.write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: ftp://127.0.0.1:9/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                "redirect" => {
                    let target = path.replace("redirect", "good");
                    let _ = s.write_all(
                        format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .as_bytes(),
                    );
                }
                _ => {
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        }
    });
    Server {
        base,
        hits,
        endless_sent,
    }
}

fn home() -> (tempfile::TempDir, UtterHome) {
    let dir = tempfile::tempdir().expect("dir");
    let home = UtterHome::at(dir.path().join("h"));
    home.ensure().expect("home");
    (dir, home)
}

fn url(s: &Server, e: &Entry) -> String {
    e.url().replacen("https://huggingface.co", &s.base, 1)
}

fn leftovers(home: &UtterHome) -> Vec<String> {
    std::fs::read_dir(home.models_dir())
        .expect("models")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n != ".download.lock")
        .collect()
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

#[test]
fn good_download_is_verified_and_named() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    let mut steps = Vec::new();
    let done = fetch_from(&home, &e, &url(&srv, &e), |s| steps.push(s)).expect("fetch");
    assert_eq!(done, Done::Downloaded);
    assert_eq!(
        std::fs::read(home.models_dir().join(e.file)).expect("file"),
        BODY
    );
    assert!(is_verified(&home, &e));
    assert_eq!(leftovers(&home), vec![e.file.to_owned()], "no .part left");
    assert_eq!(
        fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("again"),
        Done::AlreadyVerified
    );
    assert_eq!(srv.hits.load(Ordering::SeqCst), 1, "not fetched twice");
}

#[test]
fn an_existing_file_is_adopted_without_downloading() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    std::fs::write(home.models_dir().join(e.file), BODY).expect("place");
    assert_eq!(
        fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("adopt"),
        Done::Adopted
    );
    assert_eq!(srv.hits.load(Ordering::SeqCst), 0);
    assert!(is_verified(&home, &e));
}

#[test]
fn a_changed_file_is_no_longer_verified_and_is_replaced() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("fetch");
    std::fs::write(home.models_dir().join(e.file), b"tampered").expect("tamper");
    assert!(!is_verified(&home, &e));
    assert_eq!(
        fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("again"),
        Done::Downloaded
    );
    assert!(is_verified(&home, &e));
}

#[test]
fn bad_downloads_fail_and_leave_nothing() {
    let srv = server();
    let (_d, home) = home();
    let good_sha = leak(sha(BODY));
    for (path, what) in [
        ("short", "truncated"),
        ("long-unannounced", "too long, no length"),
        ("long-announced", "too long, announced"),
        ("wrong", "wrong hash"),
        ("missing", "404"),
    ] {
        let e = entry(path, good_sha);
        let r = fetch_from(&home, &e, &url(&srv, &e), |_| {});
        assert!(r.is_err(), "{what}: {r:?}");
        if path == "wrong" {
            assert!(matches!(r, Err(DownloadError::WrongHash)), "{r:?}");
        }
        assert!(
            leftovers(&home).is_empty(),
            "{what}: {:?}",
            leftovers(&home)
        );
        assert!(!is_verified(&home, &e));
    }
}

#[test]
fn redirects_are_followed_on_the_same_protocol() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("redirect", leak(sha(BODY)));
    assert_eq!(
        fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("fetch"),
        Done::Downloaded
    );
}

#[test]
fn only_https_or_the_local_test_server() {
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    for bad in [
        "http://example.com/x",
        "file:///etc/passwd",
        "ftp://127.0.0.1/x",
    ] {
        assert!(
            matches!(
                fetch_from(&home, &e, bad, |_| {}),
                Err(DownloadError::BadTestBase)
            ),
            "{bad}"
        );
    }
}

#[test]
fn one_download_at_a_time() {
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    let held = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.models_dir().join(".download.lock"))
        .expect("lock file");
    held.lock().expect("hold");
    assert!(matches!(
        fetch_from(&home, &e, "http://127.0.0.1:9/x", |_| {}),
        Err(DownloadError::Busy)
    ));
}

#[test]
fn remove_deletes_the_file_and_the_record() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("fetch");
    remove(&home, &e).expect("remove");
    assert!(!is_verified(&home, &e));
    assert!(!home.models_dir().join(e.file).exists());
    remove(&home, &e).expect("removing again is fine");
}

#[test]
fn an_endless_download_is_cut_at_the_listed_size() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("endless", leak(sha(BODY)));
    let started = Instant::now();
    let r = fetch_from(&home, &e, &url(&srv, &e), |_| {});
    assert!(r.is_err(), "{r:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "stopped promptly"
    );
    std::thread::sleep(Duration::from_millis(200));
    let sent = srv.endless_sent.load(Ordering::SeqCst);
    assert!(sent < 32 << 20, "the server was cut off: {sent} bytes");
    assert!(leftovers(&home).is_empty(), "{:?}", leftovers(&home));
}

#[test]
fn a_stopped_download_ends_at_once_and_leaves_nothing() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("stuck", leak(sha(BODY)));
    let started = Instant::now();
    let r = fetch_while(&home, &e, &url(&srv, &e), |step| {
        !matches!(step, Step::Receiving(_))
    });
    assert!(matches!(r, Err(DownloadError::Stopped)), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(leftovers(&home).is_empty(), "{:?}", leftovers(&home));
    // And one that had all its bytes already.
    let e = entry("good", leak(sha(BODY)));
    let r = fetch_while(&home, &e, &url(&srv, &e), |step| {
        !matches!(step, Step::Verifying(_))
    });
    assert!(matches!(r, Err(DownloadError::Stopped)), "{r:?}");
    assert!(!is_verified(&home, &e));
    assert!(leftovers(&home).is_empty(), "{:?}", leftovers(&home));
}

#[test]
fn a_redirect_to_another_protocol_is_refused() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("redirect-ftp", leak(sha(BODY)));
    match fetch_from(&home, &e, &url(&srv, &e), |_| {}) {
        Err(DownloadError::Fetch(m)) => assert!(m.contains("disabled"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_a_plain_local_test_address() {
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    for bad in [
        "http://127.0.0.1:x@localhost:9/x",
        "http://127.0.0.1:9@example.com/x",
        "http://127.0.0.1:/x",
    ] {
        assert!(
            matches!(
                fetch_from(&home, &e, bad, |_| {}),
                Err(DownloadError::BadTestBase)
            ),
            "{bad}"
        );
    }
}

#[test]
fn leftover_partial_downloads_are_cleared() {
    let srv = server();
    let (_d, home) = home();
    let stale = home.models_dir().join(".other-model.gguf.12345.part");
    std::fs::write(&stale, b"half").expect("stale");
    let e = entry("missing", leak(sha(BODY)));
    assert!(fetch_from(&home, &e, &url(&srv, &e), |_| {}).is_err());
    assert!(!stale.exists(), "cleared even when the download fails");

    std::fs::write(&stale, b"half").expect("stale");
    remove(&home, &e).expect("remove");
    assert!(!stale.exists(), "cleared by remove too");
}

#[test]
fn downloaded_models_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let srv = server();
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("fetch");
    let mode = std::fs::metadata(home.models_dir().join(e.file))
        .expect("file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn removing_from_a_home_without_models_is_not_a_busy_error() {
    let dir = tempfile::tempdir().expect("dir");
    let home = UtterHome::at(dir.path().join("none"));
    let e = entry("good", "x");
    let r = remove(&home, &e);
    assert!(
        !matches!(r, Err(DownloadError::Busy)),
        "a missing folder is not a running download: {r:?}"
    );
}

#[test]
fn a_record_with_another_hash_is_not_verified() {
    let srv = server();
    let (_d, home) = home();
    let e = entry("good", leak(sha(BODY)));
    fetch_from(&home, &e, &url(&srv, &e), |_| {}).expect("fetch");
    let other = Entry {
        sha256: "0000000000000000000000000000000000000000000000000000000000000000",
        ..e
    };
    assert!(!is_verified(&home, &other));
}
