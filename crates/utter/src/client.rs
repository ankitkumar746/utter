//! The CLI as a client of the running utter: one HTTP/1.1 request per connection over
//! the unix socket, blocking, with the `cli` client's token (spec 5).

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use utter_core::clients::{ClientName, ClientStore};
use utter_core::paths::UtterHome;

/// The largest reply the CLI reads (a transcript of 5 minutes is a few kB).
const MAX_REPLY: u64 = 1 << 20;
/// Time for health, status and other quick requests.
pub const QUICK: Duration = Duration::from_secs(5);

/// A reply: status code and JSON body (`Null` when the body is not JSON).
#[derive(Debug)]
pub struct Reply {
    /// HTTP status.
    pub status: u16,
    /// The body as JSON.
    pub body: serde_json::Value,
    /// `Retry-After`, in seconds, when present.
    pub retry_after: Option<u64>,
}

/// Why a request got no reply.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Nothing listens on the socket.
    #[error("utter is not running; start it with `utter start`")]
    NotRunning,
    /// No reply in time.
    #[error("utter did not answer in time; see `utter log` for what it is doing")]
    TimedOut,
    /// The reply could not be read.
    #[error("utter's reply could not be read ({0}); try again, and see `utter log` if it repeats")]
    BadReply(&'static str),
    /// The socket belongs to another user: nothing is sent to it.
    #[error(
        "{0} is not utter's: it belongs to another user, so nothing was sent; run `utter doctor`"
    )]
    NotOurs(String),
    /// Other I/O failures.
    #[error("{0}")]
    Io(#[from] io::Error),
}

/// Talks to the utter of one home.
pub struct Client {
    socket: PathBuf,
    token: Option<String>,
}

impl Client {
    /// The client for `home`, with the `cli` token if there is one.
    pub fn for_home(home: &UtterHome) -> Client {
        let cli: ClientName = "cli".parse().expect("valid name");
        Client {
            socket: home.socket(),
            token: ClientStore::new(home)
                .read(&cli)
                .map(|t| t.as_str().to_owned()),
        }
    }

    /// A client with a given token (or none).
    pub fn with_token(socket: PathBuf, token: Option<String>) -> Client {
        Client { socket, token }
    }

    /// Whether the `cli` token was found.
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// `GET path`.
    pub fn get(&self, path: &str, timeout: Duration) -> Result<Reply, ClientError> {
        self.send("GET", path, None, timeout)
    }

    /// `POST /v1/transcribe` with the WAV and the options.
    pub fn transcribe(
        &self,
        wav: &[u8],
        options: &serde_json::Value,
        timeout: Duration,
    ) -> Result<Reply, ClientError> {
        let boundary = format!("utter-{:016x}", random_u64());
        let mut body = Vec::with_capacity(wav.len() + 512);
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )?;
        body.extend_from_slice(wav);
        write!(
            body,
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\nContent-Type: application/json\r\n\r\n{options}\r\n--{boundary}--\r\n"
        )?;
        self.send(
            "POST",
            "/v1/transcribe",
            Some((&format!("multipart/form-data; boundary={boundary}"), &body)),
            timeout,
        )
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        timeout: Duration,
    ) -> Result<Reply, ClientError> {
        let mut stream = UnixStream::connect(&self.socket).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => ClientError::NotRunning,
            _ => ClientError::Io(e),
        })?;
        // The token and audio go only to a process of this user (as the daemon checks
        // its callers): a socket swapped in by someone else gets nothing.
        if !crate::peer::is_me(&stream) {
            return Err(ClientError::NotOurs(self.socket.display().to_string()));
        }
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(QUICK.max(timeout)))?;
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: utter\r\nConnection: close\r\n");
        if let Some(token) = &self.token {
            head.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        match body {
            Some((kind, bytes)) => {
                head.push_str(&format!(
                    "Content-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
                    bytes.len()
                ));
                stream.write_all(head.as_bytes())?;
                // utter may answer early (401, 429, 503) and stop reading: its reply
                // still comes, so a failed write is not the end.
                let _ = stream.write_all(bytes);
            }
            None => {
                head.push_str("\r\n");
                stream.write_all(head.as_bytes())?;
            }
        }
        let mut raw = Vec::new();
        match stream.take(MAX_REPLY).read_to_end(&mut raw) {
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(ClientError::TimedOut);
            }
            Err(e) if raw.is_empty() => return Err(e.into()),
            Err(_) => {}
        }
        parse(&raw)
    }
}

/// Parses a whole HTTP/1.1 reply (the server closes after it).
fn parse(raw: &[u8]) -> Result<Reply, ClientError> {
    if raw.is_empty() {
        return Err(ClientError::BadReply(
            "utter closed the connection without a reply",
        ));
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(ClientError::BadReply("no header end"))?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| ClientError::BadReply("head"))?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|c| c.parse().ok())
        .ok_or(ClientError::BadReply("status line"))?;
    let mut length = None;
    let mut chunked = false;
    let mut retry_after = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("retry-after") {
            retry_after = value.parse().ok();
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.parse::<usize>().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.eq_ignore_ascii_case("chunked")
        {
            chunked = true;
        }
    }
    let rest = &raw[split + 4..];
    let body = if chunked {
        dechunk(rest).ok_or(ClientError::BadReply("chunked body"))?
    } else {
        match length {
            Some(n) => rest
                .get(..n)
                .ok_or(ClientError::BadReply("short body"))?
                .to_vec(),
            None => rest.to_vec(),
        }
    };
    Ok(Reply {
        status,
        body: serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        retry_after,
    })
}

fn dechunk(mut rest: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = rest.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&rest[..end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        rest = &rest[end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size + 2..)?;
    }
}

fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    /// A fake utter: answers each connection with the reply `answer` gives for the
    /// request text, and keeps the requests.
    pub struct FakeUtter {
        pub _dir: tempfile::TempDir,
        pub socket: PathBuf,
        pub requests: Arc<Mutex<Vec<String>>>,
    }

    pub fn fake_utter(answer: impl Fn(&str) -> String + Send + 'static) -> FakeUtter {
        let dir = tempfile::Builder::new()
            .prefix("uc")
            .tempdir_in("/tmp")
            .expect("dir");
        let socket = dir.path().join("utter.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 65536];
                // Read the head, then as much body as Content-Length says.
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let reply = answer(&text);
                seen.lock().expect("lock").push(text);
                let _ = s.write_all(reply.as_bytes());
            }
        });
        FakeUtter {
            _dir: dir,
            socket,
            requests,
        }
    }

    /// An HTTP reply with a JSON body.
    pub fn json_reply(status: u16, body: &serde_json::Value) -> String {
        let body = body.to_string();
        format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn get_sends_the_token_and_reads_json() {
        let f = fake_utter(|_| json_reply(200, &serde_json::json!({"state": "ready"})));
        let c = Client::with_token(f.socket.clone(), Some("ab".repeat(32)));
        let r = c.get("/v1/status", QUICK).expect("reply");
        assert_eq!(r.status, 200);
        assert_eq!(r.body["state"], "ready");
        let req = f.requests.lock().expect("lock")[0].clone();
        assert!(req.starts_with("GET /v1/status HTTP/1.1\r\n"), "{req}");
        assert!(req.contains(&format!("Authorization: Bearer {}", "ab".repeat(32))));
    }

    #[test]
    fn chunked_replies_are_read() {
        let f = fake_utter(|_| {
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n"
                .to_owned()
        });
        let c = Client::with_token(f.socket.clone(), None);
        assert_eq!(c.get("/x", QUICK).expect("reply").body["a"], 1);
    }

    #[test]
    fn an_empty_reply_says_what_to_do() {
        let f = fake_utter(|_| String::new());
        let c = Client::with_token(f.socket.clone(), None);
        let e = c.get("/v1/health", QUICK).expect_err("empty");
        assert!(
            e.to_string().contains("without a reply") && e.to_string().contains("utter log"),
            "{e}"
        );
    }

    #[test]
    fn our_own_socket_passes_the_owner_check() {
        let f = fake_utter(|_| json_reply(200, &serde_json::json!({})));
        let s = UnixStream::connect(&f.socket).expect("connect");
        assert!(crate::peer::is_me(&s));
    }

    #[test]
    fn nothing_listening_is_not_running() {
        let dir = tempfile::tempdir().expect("dir");
        let c = Client::with_token(dir.path().join("none.sock"), None);
        assert!(matches!(
            c.get("/v1/health", QUICK),
            Err(ClientError::NotRunning)
        ));
    }

    #[test]
    fn transcribe_sends_multipart_audio_and_options() {
        let f = fake_utter(|_| json_reply(200, &serde_json::json!({"text": "hi"})));
        let c = Client::with_token(f.socket.clone(), Some("t".into()));
        let r = c
            .transcribe(b"RIFFdata", &serde_json::json!({"lang": "en"}), QUICK)
            .expect("reply");
        assert_eq!(r.body["text"], "hi");
        let req = f.requests.lock().expect("lock")[0].clone();
        assert!(req.contains("Content-Type: multipart/form-data; boundary=utter-"));
        assert!(req.contains("name=\"audio\"") && req.contains("RIFFdata"));
        assert!(req.contains("name=\"options\"") && req.contains("{\"lang\":\"en\"}"));
    }
}
