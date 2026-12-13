//! `utter clients add | list | set | revoke | rotate`: per-app tokens (spec 13, contract)
//! and how long each app's requests may wait for their turn (job queue).
//!
//! Tokens are never printed: an app reads its own token file. After `revoke` or `rotate`
//! the command waits until the running utter refuses the old token (it rereads the
//! clients folder every 2 s), and fails if it does not (security review I3).

use std::time::{Duration, Instant};

use utter_core::clients::{ClientName, ClientStore, Token};
use utter_core::config::{self, MAX_WAIT_SECONDS};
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

fn check_wait(seconds: u32) -> Result<(), CmdError> {
    if seconds > MAX_WAIT_SECONDS {
        return Err(CmdError(format!(
            "--wait must be 0 to {MAX_WAIT_SECONDS} seconds, got {seconds}"
        )));
    }
    Ok(())
}

/// Writes `name`'s wait to the settings file.
fn write_wait(home: &UtterHome, name: &ClientName, seconds: u32) -> Result<(), CmdError> {
    let path = home.config_file();
    config::set_setting(&path, &config::wait_key(name), &seconds.to_string()).map_err(|e| match e {
        config::SetError::Invalid(problem) => CmdError(format!(
            "{} has a problem already: {}; fix it by hand first",
            path.display(),
            problem.detail()
        )),
        other => CmdError(other.to_string()),
    })
}

/// `utter clients add <name> [--wait N]`.
pub fn add(
    home: &UtterHome,
    text: &str,
    wait: Option<u32>,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    let name = name(text)?;
    if let Some(seconds) = wait {
        check_wait(seconds)?;
    }
    home.ensure()?;
    let store = ClientStore::new(home);
    let token = store.add(&name)?;
    if let Some(seconds) = wait {
        write_wait(home, &name, seconds).map_err(|e| {
            CmdError(format!(
                "client '{name}' was added, but its wait could not be set: {}; try `utter clients set {name} --wait {seconds}`",
                e.0
            ))
        })?;
    }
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

/// `utter clients set <name> --wait N`.
pub fn set(home: &UtterHome, text: &str, seconds: u32, io: &mut Out<'_>) -> Result<(), CmdError> {
    let name = name(text)?;
    check_wait(seconds)?;
    if !ClientStore::new(home).token_path(&name).exists() {
        return Err(CmdError(format!(
            "no client named '{name}'; add it with `utter clients add {name} --wait {seconds}`"
        )));
    }
    home.ensure()?;
    write_wait(home, &name, seconds)?;
    writeln!(
        io.out,
        "'{name}' requests wait up to {seconds} s for their turn. The running utter applies it within 2 seconds."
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
    // An unreadable or broken settings file: the waits are unknown (`utter doctor` says why).
    let settings = config::load_config(&home.config_file()).ok();
    let wait = |n: &ClientName| settings.as_ref().map(|c| c.wait_of(n).as_secs());
    if json {
        let items: Vec<_> = names
            .iter()
            .map(|n| serde_json::json!({"name": n.as_str(), "wait_seconds": wait(n)}))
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
        let waits = match wait(&n) {
            Some(s) => format!("waits up to {s} s"),
            None => "wait unknown (settings file has a problem)".to_owned(),
        };
        writeln!(io.out, "{n:<20} {waits}{note}")?;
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
        let (out, r) = run(|io| add(&home, "my-app", None, io));
        r.expect("add");
        let token = ClientStore::new(&home)
            .read(&name("my-app").expect("name"))
            .expect("token");
        assert!(!out.contains(token.as_str()), "the token is never printed");
        assert!(out.contains("my-app.token"), "{out}");
        let (out, _) = run(|io| list(&home, io, true));
        assert_eq!(
            out.trim(),
            r#"{"clients":[{"name":"my-app","wait_seconds":10}]}"#
        );
        let (_, r) = run(|io| add(&home, "Bad Name", None, io));
        assert!(r.is_err_and(|e| e.0.contains("not a valid client name")));
    }

    #[test]
    fn adding_a_client_named_utter_is_refused() {
        let (_d, home) = home();
        let (_, r) = run(|io| add(&home, "utter", None, io));
        assert!(r.is_err_and(|e| e.0.contains("reserved for utter's menu bar app")));
    }

    #[test]
    fn revoking_cli_needs_force() {
        let (_d, home) = home();
        run(|io| add(&home, "cli", None, io)).1.expect("add");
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
        run(|io| add(&home, "app", None, io)).1.expect("add");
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
        run(|io| add(&home, "app", None, io)).1.expect("add");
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
        let (_, r) = run(|io| add(&home, "app", None, io));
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
        run(|io| add(&home, "app", None, io)).1.expect("add");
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
        run(|io| add(&home, "app", None, io)).1.expect("add");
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
        run(|io| add(&home, "app", None, io)).1.expect("add");
        let (out, r) = run(|io| revoke(&home, "app", false, io));
        r.expect("revoke");
        assert!(out.contains("revoked"));
        let (_, r) = run(|io| revoke(&home, "app", false, io));
        assert!(r.is_err_and(|e| e.0.contains("no client named")));
    }

    #[test]
    fn an_app_can_be_added_with_a_wait() {
        let (_d, home) = home();
        run(|io| add(&home, "switchboard", Some(30), io))
            .1
            .expect("add");
        let text = std::fs::read_to_string(home.config_file()).expect("config");
        assert_eq!(text, "clients.switchboard.wait_seconds = 30\n");
        let (out, _) = run(|io| list(&home, io, false));
        assert!(out.contains("switchboard") && out.contains("30 s"), "{out}");
    }

    #[test]
    fn an_apps_wait_can_be_changed() {
        let (_d, home) = home();
        run(|io| add(&home, "app", None, io)).1.expect("add");
        let (out, r) = run(|io| set(&home, "app", 45, io));
        r.expect("set");
        assert!(out.contains("45"), "{out}");
        let (out, _) = run(|io| list(&home, io, true));
        assert_eq!(
            out.trim(),
            r#"{"clients":[{"name":"app","wait_seconds":45}]}"#
        );
        let (_, r) = run(|io| set(&home, "app", 121, io));
        assert!(r.is_err_and(|e| e.0.contains("0 to 120")));
        let (_, r) = run(|io| set(&home, "nobody", 5, io));
        assert!(r.is_err_and(|e| e.0.contains("no client named")));
    }

    #[test]
    fn a_wait_out_of_range_adds_nothing() {
        let (_d, home) = home();
        let (_, r) = run(|io| add(&home, "app", Some(500), io));
        assert!(r.is_err_and(|e| e.0.contains("0 to 120")));
        assert!(
            ClientStore::new(&home)
                .read(&name("app").expect("n"))
                .is_none()
        );
    }
}
