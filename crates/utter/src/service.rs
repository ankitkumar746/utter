//! utter as a login service under launchd, managed like `systemctl` (spec 17e):
//! `utter start | stop | restart | cancel` and `utter service install | uninstall |
//! status`. Only launchd signals the daemon: it knows the exact process, so no pid is
//! read from a file.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use utter_core::paths::UtterHome;

use crate::client::{Client, ClientError};
use crate::cmd::{CmdError, Out};

/// The service's launchd label.
pub const LABEL: &str = "local.utter";
/// How long `start` and `restart` wait for utter to answer.
pub const START_WAIT: Duration = Duration::from_secs(15);
/// How long `stop` waits for utter to go (the 15 s job grace, plus margin).
const STOP_WAIT: Duration = Duration::from_secs(35);

/// Runs `launchctl`.
pub trait Launchd {
    /// Runs `launchctl` with `args`: whether it succeeded, and what it printed.
    fn run(&self, args: &[&str]) -> std::io::Result<(bool, String)>;
}

/// The real `/bin/launchctl`.
pub struct RealLaunchd;

impl Launchd for RealLaunchd {
    fn run(&self, args: &[&str]) -> std::io::Result<(bool, String)> {
        let out = std::process::Command::new("/bin/launchctl")
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok((out.status.success(), text))
    }
}

/// Everything the service commands need.
pub struct Service<'a> {
    /// utter's home (must be the default one; one service per user).
    pub home: &'a UtterHome,
    /// The plist's path, `~/Library/LaunchAgents/local.utter.plist`.
    pub plist: PathBuf,
    /// The `utter` program the service runs.
    pub program: PathBuf,
    /// This user's ID.
    pub uid: u32,
    /// launchctl.
    pub launchd: &'a dyn Launchd,
    /// How long `start` and `restart` wait for utter to answer.
    pub start_wait: Duration,
}

impl Service<'_> {
    fn target(&self) -> String {
        format!("gui/{}/{LABEL}", self.uid)
    }

    fn domain(&self) -> String {
        format!("gui/{}", self.uid)
    }

    fn launchctl(&self, args: &[&str]) -> Result<(bool, String), CmdError> {
        self.launchd
            .run(args)
            .map_err(|e| CmdError(format!("cannot run launchctl: {e}")))
    }

    /// Whether launchd has the service, and its process ID if it is running.
    fn loaded(&self) -> Result<Option<Option<u32>>, CmdError> {
        let (ok, text) = self.launchctl(&["print", &self.target()])?;
        if !ok {
            return Ok(None);
        }
        let pid = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("pid = "))
            .and_then(|p| p.trim().parse().ok());
        Ok(Some(pid))
    }

    /// The plist's text for this program and home.
    pub fn plist_text(&self) -> String {
        let program = xml_escape(&self.program.to_string_lossy());
        let stderr = xml_escape(&self.home.logs_dir().join("stderr.log").to_string_lossy());
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{program}</string>
		<string>daemon</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ExitTimeOut</key>
	<integer>30</integer>
	<key>StandardOutPath</key>
	<string>/dev/null</string>
	<key>StandardErrorPath</key>
	<string>{stderr}</string>
</dict>
</plist>
"#
        )
    }

    /// Writes the plist if it is missing or differs. Returns whether it changed.
    fn write_plist(&self) -> Result<bool, CmdError> {
        check_program(&self.program)?;
        let text = self.plist_text();
        let now = utter_core::statefile::read_capped(&self.plist, 65_536).ok();
        if now.as_deref() == Some(text.as_bytes()) {
            return Ok(false);
        }
        if let Some(dir) = self.plist.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| CmdError(format!("{}: {e}", dir.display())))?;
        }
        utter_core::statefile::write_atomic(&self.plist, text.as_bytes())
            .map_err(|e| CmdError(format!("{}: {e}", self.plist.display())))?;
        Ok(true)
    }

    /// Refuses when an utter started by hand (`utter daemon`) answers: launchd would
    /// start a second one, which would be refused again and again.
    fn refuse_hand_started(&self) -> Result<(), CmdError> {
        if answers(self.home) {
            return Err(CmdError(
                "an utter started by hand (`utter daemon`) is running; stop it (Ctrl-C in its terminal), then try again".into(),
            ));
        }
        Ok(())
    }

    /// `utter service install`: writes the login service and starts it.
    pub fn install(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        let changed = self.write_plist()?;
        match self.loaded()? {
            Some(_) if !changed => {
                writeln!(io.out, "The login service is installed and loaded.")?;
                return Ok(());
            }
            Some(_) => {
                // A new program path: launchd reads the file only when it loads it.
                self.launchctl(&["bootout", &self.target()])?;
                wait_until_gone(self.home, STOP_WAIT);
            }
            None => self.refuse_hand_started()?,
        }
        self.bootstrap()?;
        writeln!(
            io.out,
            "Installed the login service ({}): utter starts at login and now.",
            self.plist.display()
        )?;
        Ok(())
    }

    fn bootstrap(&self) -> Result<(), CmdError> {
        let plist = self.plist.to_string_lossy();
        let (ok, text) = self.launchctl(&["bootstrap", &self.domain(), &plist])?;
        if !ok {
            return Err(CmdError(format!(
                "launchd did not take the service: {}",
                crate::cmd::printable(text.trim())
            )));
        }
        Ok(())
    }

    /// `utter service uninstall`: stops utter and removes the login service.
    pub fn uninstall(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        if self.loaded()?.is_some() {
            self.launchctl(&["bootout", &self.target()])?;
            wait_until_gone(self.home, STOP_WAIT);
        }
        match std::fs::remove_file(&self.plist) {
            Ok(()) => writeln!(
                io.out,
                "Removed the login service; utter is stopped and will not start at login."
            )?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                writeln!(io.out, "The login service was not installed.")?;
            }
            Err(e) => return Err(CmdError(format!("{}: {e}", self.plist.display()))),
        }
        Ok(())
    }

    /// `utter service status`.
    pub fn status(&self, io: &mut Out<'_>, json: bool) -> Result<(), CmdError> {
        let installed = self.plist.exists();
        let current = utter_core::statefile::read_capped(&self.plist, 65_536)
            .ok()
            .is_some_and(|t| t == self.plist_text().as_bytes());
        let loaded = self.loaded()?;
        if json {
            let v = serde_json::json!({
                "installed": installed,
                "up_to_date": current,
                "loaded": loaded.is_some(),
                "pid": loaded.flatten(),
                "plist": self.plist,
            });
            writeln!(io.out, "{v}")?;
            return Ok(());
        }
        let line = match (installed, loaded) {
            (false, _) => "not installed; `utter start` installs it".to_owned(),
            (true, None) => "installed, stopped; `utter start` starts it".to_owned(),
            (true, Some(None)) => "installed, loaded, not running right now".to_owned(),
            (true, Some(Some(pid))) => format!("installed and running (pid {pid})"),
        };
        writeln!(io.out, "Login service: {line}")?;
        if installed && !current {
            writeln!(
                io.out,
                "It runs another utter program than this one; `utter service install` updates it."
            )?;
        }
        Ok(())
    }

    /// `utter start`: installs the login service if needed and starts utter.
    pub fn start(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        match self.loaded()? {
            Some(Some(_)) => {
                writeln!(io.out, "utter is already running.")?;
                return Ok(());
            }
            Some(None) => {
                self.launchctl(&["kickstart", &self.target()])?;
            }
            None => {
                self.refuse_hand_started()?;
                self.write_plist()?;
                self.bootstrap()?;
            }
        }
        self.wait_started(io)
    }

    fn wait_started(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        if !wait_until_answers(self.home, self.start_wait) {
            return Err(CmdError(format!(
                "utter did not answer within {} s; see `utter log` and {}",
                self.start_wait.as_secs(),
                self.home.logs_dir().join("stderr.log").display()
            )));
        }
        writeln!(io.out, "utter is running; `utter status` shows its state.")?;
        Ok(())
    }

    /// `utter stop`: takes utter out of launchd until `utter start` or the next login.
    pub fn stop(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        if self.loaded()?.is_none() {
            self.refuse_hand_started()?;
            writeln!(io.out, "utter is not running.")?;
            return Ok(());
        }
        self.launchctl(&["bootout", &self.target()])?;
        if !wait_until_gone(self.home, STOP_WAIT) {
            return Err(CmdError("utter is still answering; see `utter log`".into()));
        }
        writeln!(
            io.out,
            "utter stopped; it starts again at login, or with `utter start`."
        )?;
        Ok(())
    }

    /// `utter restart`: a new utter process (how a rebuilt utter is put to use).
    pub fn restart(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        if self.loaded()?.is_none() {
            return self.start(io);
        }
        // A changed program path needs the service reloaded, not just restarted.
        if self.write_plist()? {
            self.launchctl(&["bootout", &self.target()])?;
            wait_until_gone(self.home, STOP_WAIT);
            self.bootstrap()?;
        } else {
            self.launchctl(&["kickstart", "-k", &self.target()])?;
        }
        self.wait_started(io)
    }

    /// `utter cancel`: stops the running job and the worker (the model is unloaded).
    pub fn cancel(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        if !matches!(self.loaded()?, Some(Some(_))) {
            return Err(CmdError(
                "utter is not running under launchd, so there is nothing to stop (an utter started by hand stops its job with Ctrl-C)".into(),
            ));
        }
        let (ok, text) = self.launchctl(&["kill", "SIGUSR1", &self.target()])?;
        if !ok {
            return Err(CmdError(format!(
                "launchd could not signal utter: {}",
                crate::cmd::printable(text.trim())
            )));
        }
        writeln!(
            io.out,
            "Asked utter to stop the running job; its model is unloaded and loads again on the next request."
        )?;
        Ok(())
    }
}

/// Whether utter answers on its socket.
fn answers(home: &UtterHome) -> bool {
    !matches!(
        Client::with_token(home.socket(), None).get("/v1/health", crate::client::QUICK),
        Err(ClientError::NotRunning)
    )
}

fn wait_until_answers(home: &UtterHome, within: Duration) -> bool {
    let until = Instant::now() + within;
    loop {
        if answers(home) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn wait_until_gone(home: &UtterHome, within: Duration) -> bool {
    let until = Instant::now() + within;
    loop {
        if !answers(home) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Text for a plist `<string>`.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The program launchd runs at every login must be one only this user (or the system)
/// can replace: not a build inside `target/` (spec 17a), and neither it nor any folder
/// above it writable by group or others, or owned by another user (I4).
pub fn check_program(program: &Path) -> Result<(), CmdError> {
    let real = std::fs::canonicalize(program)
        .map_err(|e| CmdError(format!("{}: {e}", program.display())))?;
    // launchd runs the path in the plist; it must be the one checked here, not a link
    // that could later point elsewhere.
    if real != program {
        return Err(CmdError(format!(
            "{} is reached through a link; the service needs the program's real path, {}",
            program.display(),
            real.display()
        )));
    }
    if real.components().any(|c| c.as_os_str() == "target") {
        return Err(CmdError(format!(
            "{} is a development build; install utter with `just install` and run that one",
            real.display()
        )));
    }
    let me = rustix::process::getuid().as_raw();
    for path in real.ancestors() {
        let meta =
            std::fs::metadata(path).map_err(|e| CmdError(format!("{}: {e}", path.display())))?;
        let owner_ok = meta.uid() == me || meta.uid() == 0;
        // A root-owned sticky folder (like /tmp) lets others add files, not replace ours.
        let sticky_root = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
        if !owner_ok || (meta.mode() & 0o022 != 0 && !sticky_root) {
            return Err(CmdError(format!(
                "{} can be changed by another user, so utter will not run {} at every login; fix its permissions (for example `chmod go-w`)",
                path.display(),
                real.display()
            )));
        }
    }
    Ok(())
}

/// One login service per user: it runs utter from the default home only.
pub fn require_default_home(home: &UtterHome) -> Result<(), CmdError> {
    let default = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".utter"));
    if default.as_deref() != Some(home.root()) {
        return Err(CmdError(format!(
            "the login service runs utter from ~/.utter only, and UTTER_HOME is {}; unset UTTER_HOME, or run `utter daemon` by hand for another home",
            home.root().display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A fake launchctl: answers `print` from `loaded`, records every call.
    struct Fake {
        loaded: Mutex<Option<Option<u32>>>,
        calls: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(loaded: Option<Option<u32>>) -> Fake {
            Fake {
                loaded: Mutex::new(loaded),
                calls: Mutex::new(Vec::new()),
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("lock").clone()
        }
    }

    impl Launchd for Fake {
        fn run(&self, args: &[&str]) -> std::io::Result<(bool, String)> {
            self.calls.lock().expect("lock").push(args.join(" "));
            let mut loaded = self.loaded.lock().expect("lock");
            Ok(match args[0] {
                "print" => match *loaded {
                    Some(Some(pid)) => (true, format!("{{\n\tpid = {pid}\n}}")),
                    Some(None) => (true, "{\n}".into()),
                    None => (false, "Could not find service".into()),
                },
                "bootstrap" => {
                    *loaded = Some(Some(42));
                    (true, String::new())
                }
                "bootout" => {
                    *loaded = None;
                    (true, String::new())
                }
                _ => (true, String::new()),
            })
        }
    }

    struct Setup {
        _dir: tempfile::TempDir,
        home: UtterHome,
        plist: PathBuf,
        program: PathBuf,
    }

    fn setup() -> Setup {
        let dir = tempfile::Builder::new()
            .prefix("us")
            .tempdir_in("/tmp")
            .expect("dir");
        let home = UtterHome::at(dir.path().join("h \"q\" & <x>"));
        home.ensure().expect("home");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        let program = bin.join("utter");
        std::fs::write(&program, b"#!/bin/sh\n").expect("program");
        let program = std::fs::canonicalize(&program).expect("real path");
        Setup {
            plist: dir.path().join("LaunchAgents").join("local.utter.plist"),
            _dir: dir,
            home,
            program,
        }
    }

    fn service<'a>(s: &'a Setup, fake: &'a Fake) -> Service<'a> {
        Service {
            home: &s.home,
            plist: s.plist.clone(),
            program: s.program.clone(),
            uid: 501,
            launchd: fake,
            start_wait: Duration::from_millis(300),
        }
    }

    fn run(f: impl FnOnce(&mut Out<'_>) -> Result<(), CmdError>) -> (String, Result<(), CmdError>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = f(&mut Out {
            out: &mut out,
            err: &mut err,
        });
        (String::from_utf8(out).expect("utf8"), r)
    }

    #[test]
    fn the_plist_escapes_paths_and_keeps_failures_restarting() {
        let s = setup();
        let fake = Fake::new(None);
        let text = service(&s, &fake).plist_text();
        assert!(text.contains("<string>local.utter</string>"));
        assert!(
            text.contains("h &quot;q&quot; &amp; &lt;x&gt;/logs/stderr.log"),
            "{text}"
        );
        assert!(text.contains("<key>SuccessfulExit</key>\n\t\t<false/>"));
        assert!(text.contains("<key>ExitTimeOut</key>\n\t<integer>30</integer>"));
        assert!(text.contains("<string>daemon</string>"));
        for absent in [
            "Nice",
            "LowPriorityIO",
            "Background",
            "EnvironmentVariables",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
    }

    #[test]
    fn start_installs_bootstraps_and_reports_a_silent_utter() {
        let s = setup();
        let fake = Fake::new(None);
        // Nothing answers on the socket in this test, so start reports the failure.
        let (_, r) = run(|io| service(&s, &fake).start(io));
        assert!(r.is_err_and(|e| e.0.contains("did not answer")));
        assert!(s.plist.exists());
        assert_eq!(
            fake.calls()[1],
            format!("bootstrap gui/501 {}", s.plist.display())
        );
    }

    #[test]
    fn stop_boots_out_and_cancel_sends_sigusr1_through_launchd() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        let (out, r) = run(|io| service(&s, &fake).cancel(io));
        r.expect("cancel");
        assert!(out.contains("stop the running job"));
        assert!(
            fake.calls()
                .contains(&"kill SIGUSR1 gui/501/local.utter".to_owned())
        );
        let (out, r) = run(|io| service(&s, &fake).stop(io));
        r.expect("stop");
        assert!(out.contains("utter stopped"));
        assert!(
            fake.calls()
                .contains(&"bootout gui/501/local.utter".to_owned())
        );
        let (_, r) = run(|io| service(&s, &fake).cancel(io));
        assert!(r.is_err_and(|e| e.0.contains("not running")));
    }

    #[test]
    fn restart_kicks_the_same_program_and_reloads_a_moved_one() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist().expect("plist");
        *fake.loaded.lock().expect("lock") = Some(Some(42));
        let _ = run(|io| service(&s, &fake).restart(io));
        assert!(
            fake.calls()
                .contains(&"kickstart -k gui/501/local.utter".to_owned())
        );
        let moved = s.program.with_file_name("utter2");
        std::fs::copy(&s.program, &moved).expect("copy");
        let mut svc = service(&s, &fake);
        svc.program = moved;
        let _ = run(|io| svc.restart(io));
        let calls = fake.calls();
        let n = calls.len();
        assert!(calls[n - 1].starts_with("bootstrap"), "{calls:?}");
        assert!(calls[n - 2].starts_with("bootout"), "{calls:?}");
    }

    #[test]
    fn uninstall_removes_the_service() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist().expect("plist");
        *fake.loaded.lock().expect("lock") = Some(Some(42));
        let (out, r) = run(|io| service(&s, &fake).uninstall(io));
        r.expect("uninstall");
        assert!(out.contains("Removed"));
        assert!(!s.plist.exists());
    }

    #[test]
    fn a_development_build_or_a_writable_folder_is_refused() {
        let s = setup();
        let target = s.program.parent().expect("bin").join("target");
        std::fs::create_dir(&target).expect("target");
        let dev = target.join("utter");
        std::fs::write(&dev, b"x").expect("dev");
        let dev = std::fs::canonicalize(&dev).expect("real");
        assert!(check_program(&dev).is_err_and(|e| e.0.contains("just install")));
        check_program(&s.program).expect("a private folder is fine");
        let link = s.program.with_file_name("via-link");
        std::os::unix::fs::symlink(&s.program, &link).expect("link");
        assert!(check_program(&link).is_err_and(|e| e.0.contains("real path")));
        use std::os::unix::fs::PermissionsExt;
        let bin = s.program.parent().expect("bin");
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        assert!(check_program(&s.program).is_err_and(|e| e.0.contains("another user")));
    }
}
