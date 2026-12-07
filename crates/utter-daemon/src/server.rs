//! The listener: binds the socket, checks each peer's user, places connections in the
//! pools (spec 17b) and serves HTTP/1.1, one request per connection.

use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Request, Response};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use utter_core::logfile::{LogEvent, LogLevel};

use crate::logger::Logger;
use crate::pools::{Arrival, Pools, Working};

/// Timing and identity rules for connections.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// Time a connection has to send its request line and headers (2 s).
    pub request_window: Duration,
    /// Silence after which a waiting connection may be dropped to make room (1 s).
    pub silent_drop_after: Duration,
    /// The only user ID allowed to connect.
    pub expected_uid: u32,
    /// Time to deliver a reply once it is ready; a client that never reads is then
    /// closed (10 s).
    pub write_window: Duration,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            request_window: Duration::from_secs(2),
            silent_drop_after: Duration::from_secs(1),
            expected_uid: rustix::process::getuid().as_raw(),
            write_window: Duration::from_secs(10),
        }
    }
}

/// One accepted connection, as the request handler sees it.
#[derive(Debug)]
pub struct Conn {
    arrival: Arrival,
    watch: tokio::sync::Mutex<Option<UnixStream>>,
}

impl Conn {
    /// Leaves "arriving" for the working slot; `None` when it is taken.
    pub fn to_working(&self) -> Option<Working> {
        self.arrival.to_working()
    }

    /// Resolves when the client has closed its side. Call only once the request body has
    /// been read in full.
    pub async fn hung_up(&self) {
        let mut watch = self.watch.lock().await;
        let Some(stream) = watch.as_mut() else {
            return std::future::pending().await;
        };
        let mut scratch = [0u8; 64];
        loop {
            if stream.readable().await.is_err() {
                return;
            }
            match stream.try_read(&mut scratch) {
                // End of stream: the client closed its side.
                Ok(0) => return,
                // Bytes after a complete request are not used (one request per
                // connection); keep watching.
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return,
            }
        }
    }
}

/// The request handler.
pub type Handler = Arc<
    dyn Fn(
            Request<Incoming>,
            Arc<Conn>,
        ) -> Pin<Box<dyn Future<Output = Response<Full<Bytes>>> + Send>>
        + Send
        + Sync,
>;

/// Marks a response the server must not send: the connection is closed instead.
#[derive(Debug, Clone, Copy)]
pub struct Silent;

impl std::fmt::Display for Silent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("closed without a response")
    }
}

impl std::error::Error for Silent {}

/// A "response" that closes the connection without sending anything.
pub fn close_silently() -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(Bytes::new()));
    r.extensions_mut().insert(Silent);
    r
}

/// Binds the socket at `path` with mode 0600. The caller has set umask 077 first.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Accepts and serves connections until `stop` turns true. `spawn_lock` is held during
/// each accept; the supervisor holds it while starting a worker, so no worker can inherit
/// a connection before its close-on-exec flag is set.
pub async fn serve(
    listener: UnixListener,
    opts: ServerOptions,
    pools: Pools,
    handler: Handler,
    logger: Option<Logger>,
    spawn_lock: Arc<Mutex<()>>,
    stop: watch::Receiver<bool>,
) {
    let mut stop = stop;
    let refuse = |reason: &'static str| {
        if let Some(log) = &logger {
            log.log(LogLevel::Warn, LogEvent::ConnectionRefused { reason });
        }
    };
    loop {
        let accepted = tokio::select! {
            accepted = accept(&listener, &spawn_lock) => accepted,
            _ = stop.wait_for(|stopped| *stopped) => return,
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(_) => {
                // Out of descriptors or similar: wait a moment rather than spin.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        match stream.peer_cred() {
            Ok(cred) if cred.uid() == opts.expected_uid => {}
            _ => {
                refuse("other_user");
                continue;
            }
        }
        let Some((arrival, evicted)) = pools.arrive() else {
            refuse("full");
            continue;
        };
        let watch = watch_copy(&stream).ok();
        let conn = Arc::new(Conn {
            arrival,
            watch: tokio::sync::Mutex::new(watch),
        });
        tokio::spawn(serve_connection(
            stream,
            conn,
            evicted,
            handler.clone(),
            opts.request_window,
            opts.write_window,
        ));
    }
}

/// Accepts one connection while holding `spawn_lock`, so that the close-on-exec flag is
/// set (inside the accept call) before any worker can be spawned.
async fn accept(listener: &UnixListener, spawn_lock: &Mutex<()>) -> io::Result<UnixStream> {
    std::future::poll_fn(|cx| {
        let _held = spawn_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        listener.poll_accept(cx).map_ok(|(stream, _)| stream)
    })
    .await
}

/// A second handle on the same socket, used only to notice the client hanging up.
fn watch_copy(stream: &UnixStream) -> io::Result<UnixStream> {
    let fd = rustix::io::fcntl_dupfd_cloexec(stream, 0)?;
    let copy = std::os::unix::net::UnixStream::from(fd);
    copy.set_nonblocking(true)?;
    UnixStream::from_std(copy)
}

async fn serve_connection(
    stream: UnixStream,
    conn: Arc<Conn>,
    evicted: crate::pools::Evicted,
    handler: Handler,
    request_window: Duration,
    write_window: Duration,
) {
    // Set when the reply is ready; from then the client has `write_window` to take it.
    let replied = Arc::new(tokio::sync::Notify::new());
    let ready = replied.clone();
    let service = hyper::service::service_fn(move |req| {
        let conn = conn.clone();
        let handler = handler.clone();
        let ready = ready.clone();
        async move {
            conn.arrival.spoke();
            let response = handler(req, conn).await;
            ready.notify_one();
            if response.extensions().get::<Silent>().is_some() {
                return Err(Silent);
            }
            Ok(response)
        }
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .keep_alive(false)
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(request_window)
        .max_buf_size(64 * 1024);
    let connection = builder.serve_connection(hyper_util::rt::TokioIo::new(stream), service);
    tokio::select! {
        _ = connection => {}
        Ok(()) = evicted => {}
        () = async {
            replied.notified().await;
            tokio::time::sleep(write_window).await;
        } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::Instant;

    struct Running {
        _tmp: tempfile::TempDir,
        path: std::path::PathBuf,
        stop: watch::Sender<bool>,
        hung_up: Arc<AtomicBool>,
    }

    fn handler(hung_up: Arc<AtomicBool>) -> Handler {
        Arc::new(move |req: Request<Incoming>, conn: Arc<Conn>| {
            let hung_up = hung_up.clone();
            Box::pin(async move {
                let path = req.uri().path().to_owned();
                let reply = |code: u16| {
                    Response::builder()
                        .status(code)
                        .body(Full::new(Bytes::from("x")))
                        .unwrap_or_default()
                };
                match path.as_str() {
                    "/work" => match conn.to_working() {
                        Some(_w) => {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            reply(200)
                        }
                        None => reply(429),
                    },
                    "/big" => Response::builder()
                        .status(200)
                        .body(Full::new(Bytes::from(vec![b'x'; 8 << 20])))
                        .unwrap_or_default(),
                    "/wait-hangup" => {
                        use http_body_util::BodyExt;
                        let _ = req.into_body().collect().await;
                        struct Flag(Arc<AtomicBool>);
                        impl Drop for Flag {
                            fn drop(&mut self) {
                                self.0.store(true, Ordering::SeqCst);
                            }
                        }
                        let _flag = Flag(hung_up);
                        tokio::select! {
                            () = conn.hung_up() => reply(499),
                            () = tokio::time::sleep(Duration::from_secs(5)) => reply(200),
                        }
                    }
                    _ => reply(200),
                }
            })
        })
    }

    async fn start(arriving: usize, opts: ServerOptions) -> Running {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("s.sock");
        let listener = bind(&path).expect("bind");
        let (stop, rx) = watch::channel(false);
        let hung_up = Arc::new(AtomicBool::new(false));
        let pools = Pools::new(arriving, opts.silent_drop_after);
        tokio::spawn(serve(
            listener,
            opts,
            pools,
            handler(hung_up.clone()),
            None,
            Arc::new(Mutex::new(())),
            rx,
        ));
        Running {
            _tmp: tmp,
            path,
            stop,
            hung_up,
        }
    }

    fn opts() -> ServerOptions {
        ServerOptions {
            request_window: Duration::from_secs(5),
            silent_drop_after: Duration::from_millis(100),
            ..ServerOptions::default()
        }
    }

    async fn request(path: &std::path::Path, line: &str) -> String {
        let mut s = UnixStream::connect(path).await.expect("connect");
        let _ = s
            .write_all(format!("{line}\r\nHost: x\r\nContent-Length: 0\r\n\r\n").as_bytes())
            .await;
        read_all(&mut s).await
    }

    async fn read_all(s: &mut UnixStream) -> String {
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(8), s.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    /// A client that asks and then never reads cannot hold its connection open.
    #[tokio::test]
    async fn a_reply_nobody_reads_is_dropped_after_the_write_window() {
        let r = start(
            3,
            ServerOptions {
                write_window: Duration::from_millis(300),
                ..opts()
            },
        )
        .await;
        let mut s = UnixStream::connect(&r.path).await.expect("connect");
        s.write_all(b"GET /big HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n")
            .await
            .expect("send");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let got = read_all(&mut s).await;
        assert!(
            got.len() < 8 << 20,
            "the reply was cut off: {} bytes",
            got.len()
        );
        let _ = r.stop.send(true);
    }

    #[tokio::test]
    async fn serves_one_request_per_connection() {
        let r = start(3, opts()).await;
        let reply = request(&r.path, "GET /v1/health HTTP/1.1").await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        let _ = r.stop.send(true);
    }

    #[tokio::test]
    async fn socket_is_0600() {
        let r = start(3, opts()).await;
        let mode = std::fs::metadata(&r.path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[tokio::test]
    async fn foreign_uid_closed_without_response() {
        let mut o = opts();
        o.expected_uid = rustix::process::getuid().as_raw() + 1;
        let r = start(3, o).await;
        let reply = request(&r.path, "GET /v1/health HTTP/1.1").await;
        assert_eq!(reply, "");
    }

    #[tokio::test]
    async fn silent_connection_closed_at_window() {
        let mut o = opts();
        o.request_window = Duration::from_millis(300);
        let r = start(3, o).await;
        let mut s = UnixStream::connect(&r.path).await.expect("connect");
        let started = Instant::now();
        let _ = read_all(&mut s).await;
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(250) && took < Duration::from_secs(3),
            "{took:?}"
        );
    }

    #[tokio::test]
    async fn health_gets_in_while_full_of_silent() {
        let r = start(3, opts()).await;
        let mut silent = Vec::new();
        for _ in 0..3 {
            silent.push(UnixStream::connect(&r.path).await.expect("connect"));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        let reply = request(&r.path, "GET /v1/health HTTP/1.1").await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply:?}");
        let gone = read_all(&mut silent[0]).await;
        assert_eq!(gone, "", "the oldest silent connection was dropped");
    }

    #[tokio::test]
    async fn full_of_young_connections_refuses_new() {
        let mut o = opts();
        o.silent_drop_after = Duration::from_secs(30);
        let r = start(2, o).await;
        let a = UnixStream::connect(&r.path).await.expect("a");
        let _b = UnixStream::connect(&r.path).await.expect("b");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(request(&r.path, "GET /v1/health HTTP/1.1").await, "");
        drop(a);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            request(&r.path, "GET /v1/health HTTP/1.1")
                .await
                .starts_with("HTTP/1.1 200")
        );
    }

    #[tokio::test]
    async fn second_working_gets_429() {
        let r = start(3, opts()).await;
        let first = tokio::spawn({
            let p = r.path.clone();
            async move { request(&p, "POST /work HTTP/1.1").await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let second = request(&r.path, "POST /work HTTP/1.1").await;
        assert!(second.starts_with("HTTP/1.1 429"), "{second}");
        assert!(first.await.expect("join").starts_with("HTTP/1.1 200"));
    }

    #[tokio::test]
    async fn disconnect_detected_mid_job() {
        let r = start(3, opts()).await;
        let mut s = UnixStream::connect(&r.path).await.expect("connect");
        s.write_all(b"POST /wait-hangup HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabc")
            .await
            .expect("send");
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(s);
        let until = Instant::now() + Duration::from_secs(2);
        while !r.hung_up.load(Ordering::SeqCst) {
            assert!(Instant::now() < until, "hang-up not noticed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn stop_ends_accepting() {
        let r = start(3, opts()).await;
        let _ = r.stop.send(true);
        tokio::time::sleep(Duration::from_millis(100)).await;
        match UnixStream::connect(&r.path).await {
            Err(_) => {}
            Ok(mut s) => {
                let _ = s
                    .write_all(b"GET /v1/health HTTP/1.1\r\nHost: x\r\n\r\n")
                    .await;
                assert_eq!(read_all(&mut s).await, "");
            }
        }
    }
}
