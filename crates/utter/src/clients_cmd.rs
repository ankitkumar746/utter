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
    store.add(&name)?;
    writeln!(
        io.out,
        "Client '{name}' added. Its token is in {} (readable only by you).",
        store.token_path(&name).display()
    )?;
    writeln!(
        io.out,
        "The app reads that file and sends `Authorization: Bearer <token>`; see docs/integration.md."
    )?;
    Ok(())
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
    let old = store.read(&name);
    store.revoke(&name)?;
    writeln!(io.out, "Client '{name}' revoked.")?;
    confirm_refused(home, old, io)
}

/// `utter clients rotate <name>`.
pub fn rotate(home: &UtterHome, text: &str, io: &mut Out<'_>) -> Result<(), CmdError> {
    let name = name(text)?;
    let store = ClientStore::new(home);
    let old = store.read(&name);
    store.rotate(&name)?;
    writeln!(
        io.out,
        "Client '{name}' has a new token in {}; the app must read it again.",
        store.token_path(&name).display()
    )?;
    confirm_refused(home, old, io)
}

/// Waits until the running utter refuses `old`. Nothing to wait for when utter is not
/// running (it reads the folder when it starts) or the old token was unreadable.
fn confirm_refused(home: &UtterHome, old: Option<Token>, io: &mut Out<'_>) -> Result<(), CmdError> {
    let Some(old) = old else { return Ok(()) };
    let client = Client::with_token(home.socket(), Some(old.as_str().to_owned()));
    let until = Instant::now() + CONFIRM_WITHIN;
    loop {
        match client.get("/v1/status", QUICK) {
            Err(ClientError::NotRunning) => return Ok(()),
            Ok(reply) if reply.status == 401 => {
                writeln!(io.err, "utter no longer accepts the old token.")?;
                return Ok(());
            }
            Ok(_) | Err(_) if Instant::now() >= until => {
                return Err(CmdError(
                    "the running utter still accepts the old token; run `utter restart` to make sure it is refused"
                        .into(),
                ));
            }
            _ => std::thread::sleep(Duration::from_millis(200)),
        }
    }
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
        assert!(r.is_err_and(|e| e.0.contains("utter restart")));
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
