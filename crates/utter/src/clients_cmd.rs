//! `utter clients add | list | revoke | rotate`: per-app tokens (spec 13, contract).
//!
//! Tokens are never printed: an app reads its own token file. After `revoke` or `rotate`
//! the command waits until the running utter refuses the old token (it rereads the
//! clients folder every 2 s), and fails if it does not (security review I3).

use std::time::{Duration, Instant};

use utter_core::clients::{ClientName, ClientStore, Token};
use utter_core::paths::UtterHome;

use crate::client::{Client, ClientError, QUICK};
use crate::cmd::{CmdError, Out};

/// How long `revoke` and `rotate` wait for utter to drop the old token.
const CONFIRM_WITHIN: Duration = Duration::from_secs(6);

fn name(text: &str) -> Result<ClientName, CmdError> {
    text.parse().map_err(|_| {
        CmdError(format!(
            "'{text}' is not a valid client name: lower-case letters, digits and `-`, up to 32 characters"
        ))
    })
}

/// `utter clients add <name>`.
pub fn add(home: &UtterHome, text: &str, io: &mut Out<'_>) -> Result<(), CmdError> {
    let name = name(text)?;
    home.ensure()?;
    let store = ClientStore::new(home);
    let token = store.add(&name)?;
    writeln!(
        io.out,
        "Client '{name}' added. Its token is in {} (readable only by you).",
        store.token_path(&name).display()
    )?;
    writeln!(
        io.out,
        "The app reads that file and sends `Authorization: Bearer <token>`; see docs/integration.md."
    )?;
    // The running utter rereads the folder every 2 s; say when the token works.
    match wait_for(home, &token, |status| status != 401) {
        Waited::Done => writeln!(io.err, "utter accepts the new token.")?,
        Waited::NotRunning => {}
        Waited::Unconfirmed => writeln!(
            io.err,
            "utter has not picked up the new token yet; it normally does within 2 seconds (see `utter log`)."
        )?,
    }
    Ok(())
}

/// How a wait on the running utter ended.
enum Waited {
    /// It answered as hoped.
    Done,
    /// utter is not running (no socket and no live process in its lock file).
    NotRunning,
    /// It did not, within [`CONFIRM_WITHIN`].
    Unconfirmed,
}

/// Asks `/v1/status` with `token` until `wanted(status)` or the time is up.
fn wait_for(home: &UtterHome, token: &Token, wanted: impl Fn(u16) -> bool) -> Waited {
    let client = Client::with_token(home.socket(), Some(token.as_str().to_owned()));
    let until = Instant::now() + CONFIRM_WITHIN;
    loop {
        match client.get("/v1/status", QUICK) {
            Ok(reply) if wanted(reply.status) => return Waited::Done,
            // A refused connect alone is not proof: utter may be starting, or too busy
            // to accept. Its lock file names the running daemon.
            Err(ClientError::NotRunning) if !daemon_alive(home) => return Waited::NotRunning,
            _ if Instant::now() >= until => return Waited::Unconfirmed,
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Whether the process named in utter's lock file is alive.
fn daemon_alive(home: &UtterHome) -> bool {
    let Ok(text) = utter_core::statefile::read_capped(&home.lock_file(), 64) else {
        return false;
    };
    String::from_utf8_lossy(&text)
        .trim()
        .parse::<i32>()
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// `utter clients list [--json]`.
pub fn list(home: &UtterHome, io: &mut Out<'_>, json: bool) -> Result<(), CmdError> {
    let names = if home.clients_dir().is_dir() {
        ClientStore::new(home).list()?
    } else {
        Vec::new()
    };
    if json {
        let items: Vec<_> = names
            .iter()
            .map(|n| serde_json::json!({"name": n.as_str()}))
            .collect();
        writeln!(io.out, "{}", serde_json::json!({ "clients": items }))?;
        return Ok(());
    }
    if names.is_empty() {
        writeln!(
            io.out,
            "No clients yet; add one with `utter clients add <name>`."
        )?;
    }
    for n in names {
        let note = if n.as_str() == "cli" {
            "  (the `utter` command itself)"
        } else {
            ""
        };
        writeln!(io.out, "{n}{note}")?;
    }
    Ok(())
}

/// `utter clients revoke <name> [--force]`.
pub fn revoke(home: &UtterHome, text: &str, force: bool, io: &mut Out<'_>) -> Result<(), CmdError> {
    let name = name(text)?;
    if name.as_str() == "cli" && !force {
        return Err(CmdError(
            "'cli' is the `utter` command's own client; without it `utter status` and `utter transcribe` stop working. Add --force to revoke it anyway"
                .into(),
        ));
    }
    let store = ClientStore::new(home);
    let old = store.revoke_taking(&name)?;
    writeln!(io.out, "Client '{name}' revoked.")?;
    confirm_refused(home, old, io)
}

/// `utter clients rotate <name>`.
pub fn rotate(home: &UtterHome, text: &str, io: &mut Out<'_>) -> Result<(), CmdError> {
    let name = name(text)?;
    let store = ClientStore::new(home);
    let (_, old) = store.rotate_taking(&name)?;
    writeln!(
        io.out,
        "Client '{name}' has a new token in {}; the app must read it again.",
        store.token_path(&name).display()
    )?;
    confirm_refused(home, old, io)
}

/// Waits until the running utter refuses `old`, and says which way it ended. Nothing
/// to wait for when utter is not running (it reads the folder when it starts) or the old
/// token was unreadable.
fn confirm_refused(home: &UtterHome, old: Option<Token>, io: &mut Out<'_>) -> Result<(), CmdError> {
    let Some(old) = old else {
        writeln!(
            io.err,
            "The old token file was not readable, so there is nothing to check."
        )?;
        return Ok(());
    };
    match wait_for(home, &old, |status| status == 401) {
        Waited::Done => writeln!(io.err, "utter no longer accepts the old token.")?,
        Waited::NotRunning => writeln!(
            io.err,
            "utter is not running; it will not accept the old token."
        )?,
        Waited::Unconfirmed if daemon_alive(home) && !home.socket().exists() => {
            return Err(CmdError(
                "utter is running but could not reach it to confirm the old token is refused; run `utter restart` to make sure".into(),
            ));
        }
        Waited::Unconfirmed => {
            return Err(CmdError(
                "utter still accepts the old token, or could not reach it to check; run `utter restart` to make sure it is refused".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{fake_utter, json_reply};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn run(f: impl FnOnce(&mut Out<'_>) -> Result<(), CmdError>) -> (String, Result<(), CmdError>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = f(&mut Out {
            out: &mut out,
            err: &mut err,
        });
        (String::from_utf8(out).expect("utf8"), r)
    }

    fn home() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::Builder::new()
            .prefix("uk")
            .tempdir_in("/tmp")
            .expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        home.ensure().expect("home");
        (dir, home)
    }

    #[test]
    fn add_prints_the_file_not_the_token() {
        let (_d, home) = home();
        let (out, r) = run(|io| add(&home, "my-app", io));
        r.expect("add");
        let token = ClientStore::new(&home)
            .read(&name("my-app").expect("name"))
            .expect("token");
        assert!(!out.contains(token.as_str()), "the token is never printed");
        assert!(out.contains("my-app.token"), "{out}");
        let (out, _) = run(|io| list(&home, io, true));
        assert_eq!(out.trim(), r#"{"clients":[{"name":"my-app"}]}"#);
        let (_, r) = run(|io| add(&home, "Bad Name", io));
        assert!(r.is_err_and(|e| e.0.contains("not a valid client name")));
    }

    #[test]
    fn adding_a_client_named_utter_is_refused() {
        let (_d, home) = home();
        let (_, r) = run(|io| add(&home, "utter", io));
        assert!(r.is_err_and(|e| e.0.contains("reserved for utter's menu bar app")));
    }

    #[test]
    fn revoking_cli_needs_force() {
        let (_d, home) = home();
        run(|io| add(&home, "cli", io)).1.expect("add");
        let (_, r) = run(|io| revoke(&home, "cli", false, io));
        assert!(r.is_err_and(|e| e.0.contains("--force")));
        assert!(
            ClientStore::new(&home)
                .read(&name("cli").expect("n"))
                .is_some()
        );
    }

    #[test]
    fn revoke_waits_until_utter_refuses_the_old_token() {
        let (_d, home) = home();
        run(|io| add(&home, "app", io)).1.expect("add");
        // A fake utter on this home's socket that refuses the token on the third ask.
        let asked = Arc::new(AtomicUsize::new(0));
        let n = asked.clone();
        let f = fake_utter(move |_| {
            if n.fetch_add(1, Ordering::SeqCst) < 2 {
                json_reply(200, &serde_json::json!({}))
            } else {
                json_reply(401, &serde_json::json!({"error": "unauthorized"}))
            }
        });
        std::os::unix::fs::symlink(&f.socket, home.socket()).expect("socket link");
        let (_, r) = run(|io| revoke(&home, "app", false, io));
        r.expect("confirmed");
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn revoke_fails_when_utter_keeps_the_old_token() {
        let (_d, home) = home();
        run(|io| add(&home, "app", io)).1.expect("add");
        let f = fake_utter(|_| json_reply(200, &serde_json::json!({})));
        std::os::unix::fs::symlink(&f.socket, home.socket()).expect("socket link");
        let (_, r) = run(|io| rotate(&home, "app", io));
        assert!(r.is_err_and(|e| e.0.contains("still accepts") && e.0.contains("utter restart")));
    }

    #[test]
    fn add_waits_until_utter_accepts_the_new_token() {
        let (_d, home) = home();
        let asked = Arc::new(AtomicUsize::new(0));
        let n = asked.clone();
        let f = fake_utter(move |_| {
            if n.fetch_add(1, Ordering::SeqCst) < 2 {
                json_reply(401, &serde_json::json!({"error": "unauthorized"}))
            } else {
                json_reply(200, &serde_json::json!({}))
            }
        });
        std::os::unix::fs::symlink(&f.socket, home.socket()).expect("socket link");
        let (_, r) = run(|io| add(&home, "app", io));
        r.expect("add");
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        let token = ClientStore::new(&home)
            .read(&name("app").expect("n"))
            .expect("t");
        let req = f.requests.lock().expect("lock")[2].clone();
        assert!(req.contains(token.as_str()), "asked with the new token");
    }

    #[test]
    fn rotate_checks_the_token_it_replaced() {
        let (_d, home) = home();
        run(|io| add(&home, "app", io)).1.expect("add");
        let old = ClientStore::new(&home)
            .read(&name("app").expect("n"))
            .expect("t");
        let f = fake_utter(|_| json_reply(401, &serde_json::json!({})));
        std::os::unix::fs::symlink(&f.socket, home.socket()).expect("socket link");
        run(|io| rotate(&home, "app", io)).1.expect("rotate");
        let req = f.requests.lock().expect("lock")[0].clone();
        assert!(req.contains(old.as_str()), "{req}");
    }

    #[test]
    fn a_refused_connection_with_utter_running_is_not_taken_as_stopped() {
        let (_d, home) = home();
        run(|io| add(&home, "app", io)).1.expect("add");
        // utter's lock file names a live process (this one), but nothing answers.
        std::fs::write(home.lock_file(), format!("{}\n", std::process::id())).expect("lock");
        let (_, r) = run(|io| revoke(&home, "app", false, io));
        assert!(
            r.is_err_and(|e| e.0.contains("could not reach")),
            "fails safe"
        );
    }

    #[test]
    fn revoke_without_a_running_utter_is_done_at_once() {
        let (_d, home) = home();
        run(|io| add(&home, "app", io)).1.expect("add");
        let (out, r) = run(|io| revoke(&home, "app", false, io));
        r.expect("revoke");
        assert!(out.contains("revoked"));
        let (_, r) = run(|io| revoke(&home, "app", false, io));
        assert!(r.is_err_and(|e| e.0.contains("no client named")));
    }
}
