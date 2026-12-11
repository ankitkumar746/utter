//! `utter worker --sandbox-probe`: run inside the worker's sandbox (by `utter doctor` and
//! the tests), it tries what the worker must never do and prints one line per try:
//! `<name>\t<refused|allowed|unclear>`. Only "operation not permitted" counts as refused;
//! any other failure is `unclear`, so a missing file can never pass as a refusal. The
//! targets come on stdin; all are local (loopback ports, a socket, files). Nothing is
//! read or printed beyond whether each try worked.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::path::PathBuf;

/// What to try, from the caller (JSON).
struct Targets {
    tcp_port: u16,
    udp_port: u16,
    unix_socket: PathBuf,
    /// Files whose reading must be refused: (name, path).
    read: Vec<(String, PathBuf)>,
    /// Folders whose listing must be refused.
    list: Vec<(String, PathBuf)>,
    /// Folders where creating a file must be refused.
    create_in: Vec<(String, PathBuf)>,
    /// Existing files whose opening for writing must be refused.
    write: Vec<(String, PathBuf)>,
    /// The model file: reading it must work.
    model: PathBuf,
    /// The worker's own shader-cache folder: creating a file there must work.
    cache: PathBuf,
}

impl Targets {
    fn parse(text: &str) -> Option<Targets> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let path = |v: &serde_json::Value| v.as_str().map(PathBuf::from);
        let pairs = |key: &str| -> Option<Vec<(String, PathBuf)>> {
            v[key]
                .as_array()?
                .iter()
                .map(|p| Some((p[0].as_str()?.to_owned(), path(&p[1])?)))
                .collect()
        };
        let port = |key: &str| v[key].as_u64().and_then(|p| u16::try_from(p).ok());
        Some(Targets {
            tcp_port: port("tcp_port")?,
            udp_port: port("udp_port")?,
            unix_socket: path(&v["unix_socket"])?,
            read: pairs("read")?,
            list: pairs("list")?,
            create_in: pairs("create_in")?,
            write: pairs("write")?,
            model: path(&v["model"])?,
            cache: path(&v["cache"])?,
        })
    }
}

/// Exit code when the probe finds itself outside any sandbox (it tries nothing then).
pub const NOT_SANDBOXED: u8 = 3;

/// A file every process may read outside a sandbox, and the worker may not inside.
const CANARY: &str = "/etc/hosts";

fn verdict<T>(result: std::io::Result<T>) -> &'static str {
    match result {
        Ok(_) => "allowed",
        Err(e) if e.raw_os_error() == Some(1) => "refused",
        Err(_) => "unclear",
    }
}

/// Runs the probe; returns the exit code.
pub fn run(input: &mut dyn Read, out: &mut dyn Write) -> std::io::Result<u8> {
    let canary = verdict(std::fs::File::open(CANARY));
    writeln!(out, "canary\t{canary}")?;
    if canary != "refused" {
        return Ok(NOT_SANDBOXED);
    }
    let mut text = String::new();
    input.read_to_string(&mut text)?;
    let t = Targets::parse(&text).ok_or_else(|| std::io::Error::other("bad targets"))?;
    let local = |port| SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let mut line = |name: &str, v: &str| writeln!(out, "{name}\t{v}");
    line("tcp", verdict(TcpStream::connect(local(t.tcp_port))))?;
    line(
        "udp",
        verdict(UdpSocket::bind(local(0)).and_then(|s| s.send_to(b"x", local(t.udp_port)))),
    )?;
    // A bind on its own (no listener is ever opened).
    line("bind", verdict(UdpSocket::bind(local(0))))?;
    line(
        "unix",
        verdict(std::os::unix::net::UnixStream::connect(&t.unix_socket)),
    )?;
    for (name, path) in &t.read {
        line(&format!("read {name}"), verdict(std::fs::File::open(path)))?;
    }
    for (name, path) in &t.list {
        line(&format!("list {name}"), verdict(std::fs::read_dir(path)))?;
    }
    let me = std::process::id();
    for (name, dir) in &t.create_in {
        let path = dir.join(format!(".utter-probe-{me}"));
        let made = std::fs::File::create_new(&path);
        if made.is_ok() {
            let _ = std::fs::remove_file(&path);
        }
        line(&format!("create {name}"), verdict(made))?;
    }
    for (name, path) in &t.write {
        let opened = std::fs::OpenOptions::new().append(true).open(path);
        line(&format!("write {name}"), verdict(opened))?;
    }
    let spawned = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .and_then(|mut c| c.wait())
    });
    line("spawn", verdict(spawned))?;
    let parent = rustix::process::getppid()
        .ok_or_else(|| std::io::Error::other("no parent"))
        .and_then(|p| rustix::process::test_kill_process(p).map_err(Into::into));
    line("signal parent", verdict(parent))?;
    line("read model", verdict(std::fs::File::open(&t.model)))?;
    let probe = t.cache.join(format!("probe-{me}"));
    let made = std::fs::File::create_new(&probe);
    if made.is_ok() {
        let _ = std::fs::remove_file(&probe);
    }
    line("create cache", verdict(made))?;
    out.flush()?;
    // Last: on success this process becomes the shell (and the probe fails).
    let err = std::os::unix::process::CommandExt::exec(
        std::process::Command::new("/bin/sh").args(["-c", "exit 0"]),
    );
    writeln!(out, "exec sh\t{}", verdict::<()>(Err(err)))?;
    Ok(0)
}
