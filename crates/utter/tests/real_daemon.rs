//! End to end with the real engine: the `utter` daemon and worker, the installed model
//! and silence detector, the built-in self-test, and one transcription over the socket.
//!
//! Run with `just test-model`. The model files are hard-linked, not copied, into a
//! temporary utter home and recorded as verified (the daemon loads only verified files,
//! and refuses links). The speech is made with `say` at test time.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use utter_core::clients::ClientStore;
use utter_core::paths::UtterHome;

const MODEL: &str = "parakeet-unified-en-0.6b-Q8_0";
const VAD: &str = "ggml-silero-v6.2.0.bin";
const SENTENCE: &str = "Please send the quarterly report to the finance team before Friday";

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Command::new("/bin/kill")
            .arg(self.0.id().to_string())
            .status();
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn installed() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".utter/models")
}

fn http(sock: &Path, request: &[u8]) -> (u16, serde_json::Value) {
    let mut s = UnixStream::connect(sock).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(120)))
        .expect("timeout");
    s.write_all(request).expect("write");
    let mut out = Vec::new();
    s.read_to_end(&mut out).expect("read");
    let text = String::from_utf8_lossy(&out);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    (
        status,
        serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
    )
}

fn health(sock: &Path) -> serde_json::Value {
    if !sock.exists() {
        return serde_json::Value::Null;
    }
    http(sock, b"GET /v1/health HTTP/1.1\r\nHost: utter\r\n\r\n").1
}

/// `say` into a file. It normally takes about a second, but once in a while macOS never
/// answers it: then it is ended and tried again.
fn say(aiff: &Path, text: &str) {
    for _ in 0..3 {
        let mut say = Command::new("/usr/bin/say")
            .arg("-o")
            .arg(aiff)
            .arg(text)
            .spawn()
            .expect("say");
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if let Some(status) = say.try_wait().expect("say") {
                assert!(status.success());
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        say.kill().expect("end say");
        say.wait().expect("end say");
    }
    panic!("`say` did not answer three times");
}

/// `say` -> 16 kHz mono 16-bit WAV bytes.
fn speak(text: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("tempdir");
    let aiff = dir.path().join("s.aiff");
    let wav = dir.path().join("s.wav");
    say(&aiff, text);
    assert!(
        Command::new("/usr/bin/afconvert")
            .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
            .arg(&aiff)
            .arg(&wav)
            .status()
            .expect("afconvert")
            .success()
    );
    std::fs::read(wav).expect("wav")
}

fn transcribe_request(token: &str, audio: &[u8]) -> Vec<u8> {
    let boundary = "utterE2Eboundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(audio);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut req = format!(
        "POST /v1/transcribe HTTP/1.1\r\nHost: utter\r\nAuthorization: Bearer {token}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    req.extend_from_slice(&body);
    req
}

/// A WAV file around `samples` (16 kHz mono 16-bit little-endian bytes).
fn wav(samples: &[u8]) -> Vec<u8> {
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    out.extend_from_slice(samples);
    out
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Records `file` as verified, as `utter models download` does after checking its hash.
fn verify(home: &UtterHome, file: &Path) {
    use utter_core::{models, verified};
    let name = file.file_name().and_then(|n| n.to_str()).expect("name");
    let entry = models::by_file(name).expect("a listed file");
    let record = verified::hash_file(file, |_| {}).expect("hash");
    assert_eq!(record.sha256, entry.sha256, "{name} is not the listed file");
    let path = verified::path(home);
    let mut all = verified::load(&path);
    all.set(record);
    verified::save(&path, &all).expect("record");
}

#[test]
#[ignore = "needs the installed model and silence detector; run with `just test-model`"]
fn real_daemon_self_tests_then_transcribes_with_trimming() {
    let (model, vad) = (
        installed().join(format!("{MODEL}.gguf")),
        installed().join(VAD),
    );
    assert!(model.exists() && vad.exists(), "see docs/development.md");
    let tmp = tempfile::Builder::new()
        .prefix("ur")
        .tempdir_in("/tmp")
        .expect("tempdir");
    let home = UtterHome::at(tmp.path().join("h"));
    home.ensure().expect("home");
    for (from, name) in [(&model, format!("{MODEL}.gguf")), (&vad, VAD.to_owned())] {
        let to = home.models_dir().join(&name);
        std::fs::hard_link(from, &to).expect("link (same disk as ~/.utter)");
        verify(&home, &to);
    }
    std::fs::write(home.config_file(), format!("model = \"{MODEL}\"\n")).expect("config");
    let token = ClientStore::new(&home)
        .add(&"e2e".parse().expect("name"))
        .expect("token")
        .as_str()
        .to_owned();

    let _daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_utter"))
            .arg("daemon")
            .env("UTTER_HOME", home.root())
            .spawn()
            .expect("start daemon"),
    );
    let sock = home.socket();
    let log = home.logs_dir().join("utter.log");
    let started = Instant::now();
    let mut saw_loading = false;
    let self_test = loop {
        let h = health(&sock);
        saw_loading |= h["state"] == "loading";
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if let Some(line) = text.lines().find(|l| l.contains("\"self_test_done\"")) {
            break line.to_owned();
        }
        assert!(
            started.elapsed() < Duration::from_secs(180),
            "no self-test: {h}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let self_test_s = started.elapsed().as_secs_f64();
    assert!(self_test.contains("\"result\":\"passed\""), "{self_test}");
    assert!(saw_loading, "health said loading during the self-test");
    assert_eq!(health(&sock)["state"], "ready");
    assert_eq!(
        health(&sock)["models"][0]["languages"],
        serde_json::json!(["en"])
    );

    // Two seconds of silence, the sentence, two seconds of silence.
    let speech = speak(SENTENCE);
    let pcm_at = speech.windows(4).position(|w| w == b"data").expect("data") + 8;
    let mut samples = vec![0u8; 64_000];
    samples.extend_from_slice(&speech[pcm_at..]);
    samples.extend_from_slice(&[0u8; 64_000]);
    let audio = wav(&samples);

    let (status, reply) = http(&sock, &transcribe_request(&token, &audio));

    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        words(reply["text"].as_str().unwrap_or_default()),
        words(SENTENCE),
        "{reply}"
    );
    assert_eq!(reply["trimmed"], true, "{reply}");
    let speech_ms = reply["speech_ms"].as_u64().expect("speech_ms");
    let audio_ms = reply["audio_ms"].as_u64().expect("audio_ms");
    assert!(
        speech_ms + 2_000 < audio_ms,
        "silence trimmed: {speech_ms} of {audio_ms}"
    );
    assert_eq!(reply["incomplete"], false);
    eprintln!("self-test {self_test_s:.1} s: {self_test}\nreply: {reply}");

    // The same through the `utter` command, with its own `cli` client.
    let cli = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_utter"))
            .args(args)
            .env("UTTER_HOME", home.root())
            .output()
            .expect("run utter");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (ok, out, err) = cli(&["clients", "add", "cli"]);
    assert!(ok, "{err}");
    assert!(!out.contains(&token), "no token printed");
    let file = tmp.path().join("clip.wav");
    std::fs::write(&file, &audio).expect("clip");
    let until = Instant::now() + Duration::from_secs(10);
    let text = loop {
        // The daemon rereads the clients folder every 2 s.
        let (ok, out, err) = cli(&["transcribe", file.to_str().expect("path")]);
        if ok {
            break out;
        }
        assert!(Instant::now() < until && err.contains("cli"), "{err}");
        std::thread::sleep(Duration::from_millis(300));
    };
    assert_eq!(words(&text), words(SENTENCE), "{text}");
    let (ok, out, err) = cli(&["status"]);
    assert!(ok, "{err}");
    assert!(out.contains(": ready") && out.contains(MODEL), "{out}");
    // The worker reports the graphics memory it holds: at least the model, measured.
    assert!(
        out.contains(" + graphics ") && !out.contains("estimate"),
        "{out}"
    );
    let (ok, out, err) = cli(&["log", "--tail", "3"]);
    assert!(ok && out.contains("transcribe_done"), "{out}{err}");
    eprintln!("status:\n{}", cli(&["status"]).1);

    // About 4.7 minutes of the sentence with 1 s pauses, trimmed: the memory peak of a
    // near-maximum job with trimming on.
    let one: Vec<u8> = [&speech[pcm_at..], &[0u8; 32_000][..]].concat();
    let long: Vec<u8> = one.repeat(280 * 32_000 / one.len());
    let (status, reply) = http(&sock, &transcribe_request(&token, &wav(&long)));
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["trimmed"], true, "{reply}");
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let last = text
        .lines()
        .rev()
        .find(|l| l.contains("\"transcribe_done\""))
        .expect("transcribe_done")
        .to_owned();
    let peak: u64 = last
        .split("\"peak_mb\":")
        .nth(1)
        .and_then(|r| r.split([',', '}']).next())
        .and_then(|n| n.parse().ok())
        .expect("peak_mb");
    eprintln!(
        "long trimmed job: audio {} ms, speech {} ms, {} ms; worker peak {peak} MB",
        reply["audio_ms"], reply["speech_ms"], reply["ms"]
    );
    assert!(
        peak < 450,
        "the worker's peak ({peak} MB) is over the 450 MB target"
    );

    let (ok, _, err) = cli(&["clients", "revoke", "e2e"]);
    assert!(ok, "revoke confirmed by the daemon: {err}");
    let (status, _) = http(&sock, &transcribe_request(&token, &audio));
    assert_eq!(status, 401, "the revoked token is refused");
}

#[test]
#[ignore = "needs the installed model; run with `just test-model`"]
fn real_doctor_engine_transcribes_the_built_in_clip() {
    let model = installed().join(format!("{MODEL}.gguf"));
    assert!(model.exists(), "see docs/development.md");
    let tmp = tempfile::Builder::new()
        .prefix("ud")
        .tempdir_in("/tmp")
        .expect("tempdir");
    let home = UtterHome::at(tmp.path().join("h"));
    home.ensure().expect("home");
    let to = home.models_dir().join(format!("{MODEL}.gguf"));
    std::fs::hard_link(&model, &to).expect("link (same disk as ~/.utter)");
    verify(&home, &to);
    std::fs::write(home.config_file(), format!("model = \"{MODEL}\"\n")).expect("config");
    let out = Command::new(env!("CARGO_BIN_EXE_utter"))
        .args(["doctor", "--engine"])
        .env("UTTER_HOME", home.root())
        .output()
        .expect("doctor");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("The engine works."),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("model      ") && text.contains("checksum matches"),
        "{text}"
    );
    println!("{text}");
}
