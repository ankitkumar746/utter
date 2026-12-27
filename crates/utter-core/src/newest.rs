//! The newest version of utter there is: one https request to GitHub with macOS's `curl`,
//! made only when the user clicks "Check for Updates" in utter's window. The running utter
//! never does this.
//!
//! As in [`crate::download`]: a fixed address, https only, limits on time and size, and no
//! certificate settings from the environment. It sends nothing about the user, this Mac or
//! this utter. Of the answer only a version made of digits and dots is used.

use std::io::Read;
use std::process::Stdio;

use crate::download::{curl, is_local};

/// GitHub's answer about the newest release of utter.
pub const URL: &str = "https://api.github.com/repos/ankitkumar746/utter/releases/latest";

/// The most that is read of the answer; it holds the release's notes too.
const MAX_BYTES: u64 = 1 << 20;

/// Why the newest version is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    /// GitHub could not be reached.
    NoAnswer,
    /// GitHub answered, but not with a version (no release yet, or too many requests).
    NotSaid,
}

/// Asks `url` ([`URL`], or `http://127.0.0.1:...` in tests) for the newest version.
pub fn ask(url: &str) -> Result<String, Unknown> {
    let mut child = curl()
        .args(args(url))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Unknown::NoAnswer)?;
    let mut answer = Vec::new();
    if let Some(out) = child.stdout.take() {
        // Closing it afterwards ends a curl that still has more.
        let _ = out.take(MAX_BYTES).read_to_end(&mut answer);
    }
    let status = child.wait().map_err(|_| Unknown::NoAnswer)?;
    match status.code() {
        Some(0) => version_in(&answer).ok_or(Unknown::NotSaid),
        // `--fail`: an HTTP error. 63: longer than `--max-filesize`.
        Some(22 | 63) => Err(Unknown::NotSaid),
        _ => Err(Unknown::NoAnswer),
    }
}

/// curl's arguments: one request, which follows no redirect.
fn args(url: &str) -> Vec<String> {
    let protocols = if is_local(url) { "=http" } else { "=https" };
    let most = MAX_BYTES.to_string();
    [
        // `-q` first: ignore any ~/.curlrc.
        "-q",
        "--silent",
        "--fail",
        "--globoff",
        "--proto",
        protocols,
        "--connect-timeout",
        "10",
        "--max-time",
        "20",
        "--max-filesize",
        &most,
        // GitHub wants a name; this one says nothing about utter or this Mac.
        "--user-agent",
        "curl",
        "--",
        url,
    ]
    .map(str::to_owned)
    .into()
}

/// The version in GitHub's answer: its `tag_name`, such as `v1.2.0`. Anything but digits
/// and dots after the `v` is no version.
fn version_in(answer: &[u8]) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_slice(answer).ok()?;
    let tag = answer.get("tag_name")?.as_str()?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    parts(version).map(|_| version.to_owned())
}

/// The numbers of a version: two to four of them.
fn parts(version: &str) -> Option<Vec<u32>> {
    let parts: Vec<u32> = version
        .split('.')
        .map(|p| {
            let digits = (1..=6).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| p.parse().ok()).flatten()
        })
        .collect::<Option<_>>()?;
    (2..=4).contains(&parts.len()).then_some(parts)
}

/// Whether version `new` comes after version `old`.
pub fn is_newer(new: &str, old: &str) -> bool {
    match (parts(new), parts(old)) {
        (Some(mut new), Some(mut old)) => {
            // 1.2 is 1.2.0.
            new.resize(4, 0);
            old.resize(4, 0);
            new > old
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    /// Answers one request with `reply`; the address, and what was asked.
    fn stub(reply: &str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let reply = reply.to_owned();
        let asked = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).expect("request");
            let _ = s.write_all(reply.as_bytes());
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (format!("http://127.0.0.1:{port}/latest"), asked)
    }

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn the_tag_is_the_version_and_the_request_says_nothing_about_the_user() {
        let (url, asked) = stub(&ok(
            r#"{"tag_name": "v1.2.0", "name": "\u001b[31mred", "body": "notes"}"#,
        ));
        assert_eq!(ask(&url), Ok("1.2.0".into()));
        let asked = asked.join().expect("asked").to_lowercase();
        let headers: Vec<&str> = asked
            .lines()
            .skip(1)
            .filter_map(|l| l.split_once(':').map(|(name, _)| name))
            .collect();
        assert_eq!(headers, ["host", "user-agent", "accept"], "{asked}");
        assert!(asked.contains("user-agent: curl\r\n"), "{asked}");
    }

    #[test]
    fn an_answer_without_a_version_is_told_from_no_answer() {
        for reply in [
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
            // Not followed.
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
            ok("<html>"),
            ok(r#"{"tag_name": "nightly"}"#),
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", 2 << 20),
        ] {
            let (url, asked) = stub(&reply);
            assert_eq!(ask(&url), Err(Unknown::NotSaid), "{reply}");
            asked.join().expect("asked");
        }
        let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("addr").port();
        drop(closed);
        assert_eq!(
            ask(&format!("http://127.0.0.1:{port}/latest")),
            Err(Unknown::NoAnswer)
        );
    }

    #[test]
    fn only_digits_and_dots_are_a_version() {
        let tag = |t: &str| version_in(serde_json::json!({ "tag_name": t }).to_string().as_bytes());
        assert_eq!(tag("v1.2.0").as_deref(), Some("1.2.0"));
        assert_eq!(tag("10.0").as_deref(), Some("10.0"));
        for not in [
            "",
            "v",
            "1",
            "v1.2.0-rc1",
            "v1..2",
            "vv1.2",
            "1.2.0\u{202e}",
            "+1.2",
            "1.2.3.4.5",
            "1.9999999",
            " 1.2",
        ] {
            assert_eq!(tag(not), None, "{not:?}");
        }
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(is_newer("1.10.0", "1.9.3"));
        assert!(is_newer("2.0", "1.9.3"));
        for (new, old) in [
            ("1.1.1", "1.1.1"),
            ("1.1", "1.1.0"),
            ("1.1.0", "1.1.1"),
            ("x", "1.0"),
        ] {
            assert!(!is_newer(new, old), "{new} {old}");
        }
    }

    #[test]
    fn curl_is_held_to_one_short_https_request() {
        let args = args(URL);
        assert_eq!(args[0], "-q", "first, so ~/.curlrc is ignored");
        let after = |flag: &str| {
            let at = args.iter().position(|a| a == flag).expect("there");
            args[at + 1].as_str()
        };
        assert_eq!(after("--proto"), "=https");
        assert_eq!(after("--max-time"), "20");
        assert_eq!(after("--"), URL);
        assert!(!args.iter().any(|a| a == "--location"));
        assert!(URL.starts_with("https://api.github.com/"));
    }
}
