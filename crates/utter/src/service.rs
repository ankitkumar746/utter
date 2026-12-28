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
/// launchd's error file is cut when it is larger than this,
const ERROR_FILE_MAX: u64 = 1 << 20;
/// to its last part (all that `utter doctor` reads).
const ERROR_FILE_KEPT: u64 = 64 << 10;

/// Before utter runs under launchd: its error file, which launchd only ever adds to, is
/// cut to its end when it has grown long.
pub fn shorten_error_file(home: &UtterHome) {
    // Only when this process adds to the file at its end, as launchd opens it.
    let appends = rustix::fs::fcntl_getfl(std::io::stderr())
        .is_ok_and(|flags| flags.contains(rustix::fs::OFlags::APPEND));
    if appends {
        let _ = utter_core::logfile::shorten(
            &home.logs_dir().join("stderr.log"),
            ERROR_FILE_MAX,
            ERROR_FILE_KEPT,
        );
    }
}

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
    /// The login entry, `~/Library/LaunchAgents/local.utter.plist`: present means utter
    /// starts at login (`utter enable`).
    pub plist: PathBuf,
    /// The same entry for this login session only (`utter start` while login start is
    /// off), `~/.utter/state/local.utter.plist`. launchd forgets it at logout.
    pub session_plist: PathBuf,
    /// The `utter` program the service runs.
    pub program: PathBuf,
    /// This user's ID.
    pub uid: u32,
    /// launchctl.
    pub launchd: &'a dyn Launchd,
    /// Checks the app's signature.
    pub signature: &'a dyn Signature,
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

    /// Waits until launchd has let go of the service (bootout finishes after the
    /// command returns; utter may still be finishing a job).
    fn wait_unloaded(&self) -> Result<bool, CmdError> {
        let until = Instant::now() + STOP_WAIT;
        loop {
            if self.loaded()?.is_none() {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Waits until the process `pid` no longer backs the service.
    fn wait_ended(&self, pid: u32) -> Result<bool, CmdError> {
        let until = Instant::now() + STOP_WAIT;
        loop {
            if self.loaded()? != Some(Some(pid)) {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Takes the service out of launchd and waits until it is gone.
    fn bootout(&self) -> Result<(), CmdError> {
        self.launchctl(&["bootout", &self.target()])?;
        if !self.wait_unloaded()? {
            return Err(CmdError(format!(
                "utter did not stop within {} s; see `utter log`",
                STOP_WAIT.as_secs()
            )));
        }
        Ok(())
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
		<string>--launchd</string>
	</array>
	<key>AssociatedBundleIdentifiers</key>
	<array>
		<string>{LABEL}</string>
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

    /// Whether utter starts at login.
    pub fn login_on(&self) -> bool {
        self.plist.symlink_metadata().is_ok()
    }

    /// The entry launchd loads utter from: the login entry when login start is on, else
    /// the session-only one.
    fn source(&self) -> &Path {
        if self.login_on() {
            &self.plist
        } else {
            &self.session_plist
        }
    }

    /// Writes the entry launchd loads utter from, if missing or different.
    fn write_plist(&self) -> Result<bool, CmdError> {
        self.write_plist_at(self.source())
    }

    /// Writes a plist at `path` if it is missing or differs. Returns whether it changed.
    fn write_plist_at(&self, path: &Path) -> Result<bool, CmdError> {
        check_program(&self.program, self.signature)?;
        // launchd opens `logs/stderr.log` before utter runs, and does not create folders.
        self.home.ensure()?;
        let text = self.plist_text();
        let now = utter_core::statefile::read_capped(path, 65_536).ok();
        if now.as_deref() == Some(text.as_bytes()) {
            return Ok(false);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| CmdError(format!("{}: {e}", dir.display())))?;
        }
        utter_core::statefile::write_atomic(path, text.as_bytes())
            .map_err(|e| CmdError(format!("{}: {e}", path.display())))?;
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

    /// Refuses to uninstall when an utter runs that the script cannot stop.
    pub fn refuse_uninstall(&self) -> Result<(), CmdError> {
        match self.loaded()? {
            // With a process: the login service's own, which the script stops.
            Some(Some(_)) => Ok(()),
            Some(None) | None => self.refuse_hand_started(),
        }
    }

    /// `utter service refresh` (run by `scripts/bundle.sh`): when the login service is
    /// installed, points it at this program; never starts or stops utter.
    pub fn refresh(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        let mut changed = false;
        for path in [&self.plist, &self.session_plist] {
            if path.symlink_metadata().is_ok() {
                changed |= self.write_plist_at(path)?;
            }
        }
        if changed {
            writeln!(
                io.out,
                "Login service updated; it runs this utter from now on."
            )?;
        }
        Ok(())
    }

    /// `utter enable` (and `utter service install`): utter starts at login from now on,
    /// and now. A running utter keeps running.
    pub fn enable(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        let changed = self.write_plist_at(&self.plist)?;
        let loaded_from_session = remove_if_there(&self.session_plist)?;
        writeln!(io.out, "utter starts at login from now on.")?;
        // A loaded entry that differs (an older utter, another program) would keep
        // running as it was: reload it, as `utter restart` does.
        if changed && !loaded_from_session && self.loaded()?.is_some() {
            self.bootout()?;
            self.bootstrap()?;
            return self.wait_started(None, io);
        }
        self.start(io)
    }

    /// The same as [`Service::enable`].
    pub fn install(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        self.enable(io)
    }

    fn bootstrap(&self) -> Result<(), CmdError> {
        let plist = self.source().to_string_lossy();
        let (ok, text) = self.launchctl(&["bootstrap", &self.domain(), &plist])?;
        if !ok {
            return Err(CmdError(format!(
                "launchd did not take the service: {}",
                crate::cmd::printable(text.trim())
            )));
        }
        Ok(())
    }

    /// `utter disable`: utter no longer starts at login. A running utter keeps running
    /// (from the session-only entry) until it is stopped or the user logs out (user,
    /// 2026-12-12).
    pub fn disable(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        let running = match self.loaded()? {
            Some(Some(_)) => true,
            // Loaded with no process (Quit, or retries of a failing start): unload it.
            Some(None) => {
                self.bootout()?;
                false
            }
            None => {
                self.refuse_hand_started()?;
                false
            }
        };
        if running && self.login_on() {
            // The same entry, moved: no new plist (and no signature check) is needed to
            // turn something off.
            std::fs::rename(&self.plist, &self.session_plist).map_err(|e| {
                CmdError(format!(
                    "could not turn off login start ({}): {e}",
                    self.plist.display()
                ))
            })?;
        } else if !running {
            remove_if_there(&self.session_plist)?;
        }
        remove_if_there(&self.plist)?;
        if running {
            writeln!(
                io.out,
                "utter will not start at login; it keeps running until `utter stop` or you log out. `utter enable` turns login start back on."
            )?;
        } else {
            writeln!(
                io.out,
                "utter will not start at login; `utter start` runs it until you log out, `utter enable` turns login start back on."
            )?;
        }
        Ok(())
    }

    /// `utter service uninstall`: utter stops now and no
    /// longer starts at login.
    pub fn uninstall(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        if self.loaded()?.is_some() {
            self.bootout()?;
        } else {
            self.refuse_hand_started()?;
        }
        remove_if_there(&self.plist)?;
        remove_if_there(&self.session_plist)?;
        writeln!(
            io.out,
            "utter is stopped and will not start at login; `utter enable` turns login start back on."
        )?;
        Ok(())
    }

    /// What `utter status` shows from launchd: start at login, utter's process, and
    /// whether the loaded entry is out of date.
    pub fn facts(&self) -> Result<ServiceFacts, CmdError> {
        let current = utter_core::statefile::read_capped(self.source(), 65_536)
            .ok()
            .is_some_and(|t| t == self.plist_text().as_bytes());
        let loaded = self.loaded()?;
        Ok(ServiceFacts {
            login: self.login_on(),
            pid: loaded.flatten(),
            outdated: loaded.is_some() && !current,
        })
    }

    /// `utter start`: starts utter now through launchd. It never changes login start:
    /// with login start off, launchd runs it for this login session only.
    pub fn start(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        match self.loaded()? {
            Some(Some(_)) => {
                writeln!(io.out, "utter is already running.")?;
                return Ok(());
            }
            Some(None) => {
                self.refuse_hand_started()?;
                self.launchctl(&["kickstart", &self.target()])?;
            }
            None => {
                self.refuse_hand_started()?;
                if self.login_on() {
                    remove_if_there(&self.session_plist)?;
                }
                self.write_plist()?;
                self.bootstrap()?;
            }
        }
        self.wait_started(None, io)
    }

    /// Waits until launchd runs a new utter process (not `old`) and it answers.
    fn wait_started(&self, old: Option<u32>, io: &mut Out<'_>) -> Result<(), CmdError> {
        let until = Instant::now() + self.start_wait;
        loop {
            let pid = self.loaded()?.flatten();
            let state = if pid.is_some() && pid != old {
                health_state(self.home)
            } else {
                None
            };
            // `starting` means its client tokens are not loaded yet: a command now gets 401.
            if state.as_ref().is_some_and(|s| s != "starting") {
                writeln!(io.out, "utter is running; `utter status` shows its state.")?;
                return Ok(());
            }
            if Instant::now() >= until {
                let what = if state.is_some() {
                    "did not finish starting"
                } else {
                    "did not answer"
                };
                return Err(CmdError(format!(
                    "utter {what} within {} s; see `utter log` and {}",
                    self.start_wait.as_secs(),
                    self.home.logs_dir().join("stderr.log").display()
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// `utter stop`: ends utter now, as Quit in its menu does (exit 0, which launchd does
    /// not restart). A running job gets its 15 s grace first. Login start is unchanged.
    pub fn stop(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        let pid = match self.loaded()? {
            None => {
                self.refuse_hand_started()?;
                writeln!(io.out, "utter is not running.")?;
                return Ok(());
            }
            // Loaded with no process: stopped by Quit, or between launchd's retries of a
            // start that keeps failing. Unloading ends such a loop; `start` loads it again.
            Some(None) => {
                self.bootout()?;
                writeln!(io.out, "utter stopped; {}.", self.again())?;
                return Ok(());
            }
            Some(Some(pid)) => pid,
        };
        if busy(self.home) {
            writeln!(
                io.err,
                "A job is running; utter lets it finish for up to 15 seconds."
            )?;
        }
        self.launchctl(&["kill", "SIGTERM", &self.target()])?;
        if !self.wait_ended(pid)? {
            return Err(CmdError(format!(
                "utter did not stop within {} s; see `utter log`",
                STOP_WAIT.as_secs()
            )));
        }
        writeln!(io.out, "utter stopped; {}.", self.again())?;
        Ok(())
    }

    /// `utter stop --force`: ends utter at once (SIGKILL), dropping a job in progress,
    /// then unloads it so launchd does not start it again; `utter start` loads it again.
    pub fn stop_force(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        match self.loaded()? {
            None => {
                self.refuse_hand_started()?;
                writeln!(io.out, "utter is not running.")?;
                return Ok(());
            }
            Some(Some(_)) => {
                self.launchctl(&["kill", "SIGKILL", &self.target()])?;
            }
            Some(None) => {}
        }
        self.bootout()?;
        writeln!(io.out, "utter stopped at once; {}.", self.again())?;
        Ok(())
    }

    /// How utter comes back after a stop.
    fn again(&self) -> &'static str {
        if self.login_on() {
            "it starts again at login, or with `utter start`"
        } else {
            "`utter start` starts it again"
        }
    }

    /// `utter restart`: a new utter process (how a rebuilt utter is put to use). The old
    /// one gets SIGTERM, so a running job has its 15 s grace, as with `stop`.
    pub fn restart(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        let Some(running) = self.loaded()? else {
            return self.start(io);
        };
        // A changed program path, or a loaded entry from before `--launchd`, needs the
        // service reloaded, not just restarted.
        let (_, print) = self.launchctl(&["print", &self.target()])?;
        if self.write_plist()? || loaded_entry_outdated(&print) {
            self.bootout()?;
            self.bootstrap()?;
            return self.wait_started(None, io);
        }
        if let Some(pid) = running {
            if busy(self.home) {
                writeln!(
                    io.err,
                    "A job is running; utter lets it finish for up to 15 seconds."
                )?;
            }
            // utter exits 0 on SIGTERM, which launchd's KeepAlive does not restart.
            self.launchctl(&["kill", "SIGTERM", &self.target()])?;
            if !self.wait_ended(pid)? {
                return Err(CmdError(format!(
                    "utter did not stop within {} s; see `utter log`",
                    STOP_WAIT.as_secs()
                )));
            }
        }
        self.launchctl(&["kickstart", &self.target()])?;
        self.wait_started(running, io)
    }

    /// `utter cancel`: stops the running job and the worker (the model is unloaded).
    pub fn cancel(&self, io: &mut Out<'_>) -> Result<(), CmdError> {
        if !matches!(self.loaded()?, Some(Some(_))) {
            return Err(CmdError(
                "utter is not running under launchd, so there is nothing to stop (an utter started by hand stops its job with Ctrl-C)".into(),
            ));
        }
        let was_busy = busy(self.home);
        let (ok, text) = self.launchctl(&["kill", "SIGUSR1", &self.target()])?;
        if !ok {
            return Err(CmdError(format!(
                "launchd could not signal utter: {}",
                crate::cmd::printable(text.trim())
            )));
        }
        if was_busy {
            writeln!(
                io.out,
                "Asked utter to stop the running job; its model is unloaded and loads again on the next request."
            )?;
        } else {
            writeln!(
                io.out,
                "No job was running; utter unloaded its model, which loads again on the next request."
            )?;
        }
        Ok(())
    }
}

/// launchd's view of utter, for `utter status`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ServiceFacts {
    /// utter starts at login.
    pub login: bool,
    /// utter's process, when launchd runs it.
    pub pid: Option<u32>,
    /// The loaded entry runs another program or is from an older utter.
    pub outdated: bool,
}

/// Whether `launchctl print` shows the loaded job running utter without `--launchd`
/// (an entry from before Stage B). `false` when the arguments are not shown.
fn loaded_entry_outdated(print: &str) -> bool {
    let Some(start) = print.find("arguments = {") else {
        return false;
    };
    let block = &print[start..];
    let block = &block[..block.find('}').unwrap_or(block.len())];
    !block.lines().any(|l| l.trim() == "--launchd")
}

/// Removes a file; a missing one is fine. Returns whether there was one.
fn remove_if_there(path: &Path) -> Result<bool, CmdError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(CmdError(format!("{}: {e}", path.display()))),
    }
}

/// Whether utter answers on its socket.
fn answers(home: &UtterHome) -> bool {
    !matches!(
        Client::with_token(home.socket(), None).get("/v1/health", crate::client::QUICK),
        Err(ClientError::NotRunning)
    )
}

/// The `state` utter's health reports, or `None` when nothing answers.
fn health_state(home: &UtterHome) -> Option<String> {
    Client::with_token(home.socket(), None)
        .get("/v1/health", crate::client::QUICK)
        .ok()
        .map(|r| r.body["state"].as_str().unwrap_or("").to_owned())
}

/// Whether utter says a job is running.
fn busy(home: &UtterHome) -> bool {
    Client::with_token(home.socket(), None)
        .get("/v1/health", crate::client::QUICK)
        .is_ok_and(|r| r.body["busy"] == true)
}

/// Text for a plist `<string>`.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Checks that an app bundle is intact and signed with utter's own identity.
pub trait Signature {
    /// `Err` says what is wrong, in words for the user.
    fn verify(&self, bundle: &Path) -> Result<(), String>;
}

/// The real check, with macOS's `codesign`. It guards against running a changed or
/// differently signed build at login (which would also lose utter's permissions); it is
/// not a defence against malware running as the same user.
pub struct Codesign;

impl Signature for Codesign {
    fn verify(&self, bundle: &Path) -> Result<(), String> {
        let run = |args: &[&str]| {
            std::process::Command::new("/usr/bin/codesign")
                .args(args)
                .arg(bundle)
                .output()
                .map_err(|e| format!("cannot run codesign: {e}"))
        };
        // `-d` alone still prints the requirement of a changed bundle: check it first.
        if !run(&["--verify", "--strict"])?.status.success() {
            return Err(format!(
                "{} has changed since it was signed",
                bundle.display()
            ));
        }
        // codesign evaluates the requirement itself: any certificate (ad hoc has none)
        // and utter's identifier. Reading `-d -r-` text instead can be fooled.
        let requirement =
            format!("-R=identifier \"{LABEL}\" and certificate leaf[subject.CN] exists");
        if !run(&["--verify", "--strict", &requirement])?
            .status
            .success()
        {
            return Err(format!(
                "{} is not signed with utter's signing identity",
                bundle.display()
            ));
        }
        // Hardened runtime: the `CodeDirectory` line (not the path line, which a folder
        // name could fake) shows the `runtime` flag.
        let shown = run(&["-dv"])?;
        let details = String::from_utf8_lossy(&shown.stderr);
        let runtime = has_runtime(&details);
        if !runtime {
            return Err(format!(
                "{} is not signed with hardened runtime",
                bundle.display()
            ));
        }
        Ok(())
    }
}

/// Whether `codesign -dv` output shows hardened runtime: only its `CodeDirectory` line
/// counts (the `Executable=` line holds a path, which a folder name could fake).
fn has_runtime(details: &str) -> bool {
    details
        .lines()
        .find(|l| l.starts_with("CodeDirectory v="))
        .is_some_and(|l| {
            l.split_whitespace()
                .any(|w| w.starts_with("flags=") && w.contains("(runtime)"))
        })
}

/// The `utter.app` folder that holds `program`, when `program` is
/// `<name>.app/Contents/MacOS/utter`.
pub(crate) fn bundle_of(program: &Path) -> Option<&Path> {
    if program.file_name()? != "utter" {
        return None;
    }
    let macos = program.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app")
        .then_some(app)
}

/// The program launchd runs at every login must be one only this user (or the system)
/// can replace: not a build inside `target/` (spec 17a), and neither it nor any folder
/// above it writable by group or others, or owned by another user (I4). It must also be
/// the executable of an app bundle signed with utter's identity, so macOS keeps utter's
/// permissions across rebuilds (Stage B).
pub fn check_program(program: &Path, signature: &dyn Signature) -> Result<(), CmdError> {
    // The plist holds text: a path that is not UTF-8 would be written as another path.
    if program.to_str().is_none() {
        return Err(CmdError(format!(
            "{} is not valid UTF-8; install utter in a folder with a plain name",
            program.display()
        )));
    }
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
            "{} is a development build; install utter with `./install.sh` and run that one",
            real.display()
        )));
    }
    let open =
        changeable_by_others(&real).map_err(|e| CmdError(format!("{}: {e}", real.display())))?;
    if let Some(path) = open {
        return Err(CmdError(format!(
            "{} can be changed by another user, so utter will not run {} at every login; fix its permissions (for example `chmod go-w`)",
            path.display(),
            real.display()
        )));
    }
    let Some(bundle) = bundle_of(&real) else {
        return Err(CmdError(format!(
            "{} is not inside utter.app; install utter with `./install.sh` and run that one",
            real.display()
        )));
    };
    signature
        .verify(bundle)
        .map_err(|e| CmdError(format!("{e}; install utter again with `./install.sh`")))?;
    Ok(())
}

/// What launchd has for utter's login service, for `utter doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceView {
    /// `UTTER_HOME` is not the default; the service runs the default home only.
    NotForThisHome,
    /// No plist.
    NotInstalled,
    /// A login entry or a session-only entry is there.
    Installed {
        /// Whether utter starts at login (else the entry is for this session only).
        login: bool,
        /// Whether it runs this program for this home (as `utter start` would write it).
        current: bool,
        /// Not loaded, loaded but stopped, or running with this pid.
        loaded: Option<Option<u32>>,
    },
}

impl Service<'_> {
    /// What launchd has for the login service.
    pub fn view(&self) -> Result<ServiceView, CmdError> {
        let Ok(now) = utter_core::statefile::read_capped(self.source(), 65_536) else {
            return Ok(ServiceView::NotInstalled);
        };
        Ok(ServiceView::Installed {
            login: self.login_on(),
            current: now == self.plist_text().as_bytes(),
            loaded: self.loaded()?,
        })
    }
}

/// macOS's `admin` group. Its members can become root with sudo, and utter does not
/// defend against root, so a folder they can change is no weaker than one root owns
/// (/Applications is such a folder).
const ADMIN_GID: u32 = 80;

/// The first of `path` and the folders above it that another user could change (not
/// owned by this user or root, or writable by others, or by a group other than `admin`;
/// a root-owned sticky folder like /tmp is fine: others can add files there, not
/// replace ours).
pub fn changeable_by_others(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let me = rustix::process::getuid().as_raw();
    for p in path.ancestors() {
        let meta = std::fs::metadata(p)?;
        let owner_ok = meta.uid() == me || meta.uid() == 0;
        let sticky_root = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
        let group_writes = meta.mode() & 0o020 != 0 && meta.gid() != ADMIN_GID;
        let others_write = meta.mode() & 0o002 != 0;
        if !owner_ok || ((group_writes || others_write) && !sticky_root) {
            return Ok(Some(p.to_path_buf()));
        }
    }
    Ok(None)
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

    /// A fake launchctl that, like the real one, finishes `bootout` and a SIGTERM a
    /// little later: `print` shows the old state twice more. Records every call.
    struct Fake {
        state: Mutex<FakeState>,
        calls: Mutex<Vec<String>>,
    }

    struct FakeState {
        loaded: Option<Option<u32>>,
        later: Option<(usize, Option<Option<u32>>)>,
        next_pid: u32,
    }

    impl Fake {
        fn new(loaded: Option<Option<u32>>) -> Fake {
            Fake {
                state: Mutex::new(FakeState {
                    loaded,
                    later: None,
                    next_pid: 100,
                }),
                calls: Mutex::new(Vec::new()),
            }
        }
        fn set(&self, loaded: Option<Option<u32>>) {
            self.state.lock().expect("lock").loaded = loaded;
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("lock").clone()
        }
    }

    impl Launchd for Fake {
        fn run(&self, args: &[&str]) -> std::io::Result<(bool, String)> {
            self.calls.lock().expect("lock").push(args.join(" "));
            let mut st = self.state.lock().expect("lock");
            Ok(match (args[0], args.get(1).copied()) {
                ("print", _) => {
                    if let Some((n, then)) = st.later.take() {
                        if n == 0 {
                            st.loaded = then;
                        } else {
                            st.later = Some((n - 1, then));
                        }
                    }
                    match st.loaded {
                        Some(Some(pid)) => (true, format!("{{\n\tpid = {pid}\n}}")),
                        Some(None) => (true, "{\n}".into()),
                        None => (false, "Could not find service".into()),
                    }
                }
                ("bootstrap", _) if st.loaded.is_some() => {
                    (false, "Bootstrap failed: 5: Input/output error".into())
                }
                ("bootstrap", _) | ("kickstart", _) => {
                    st.loaded = Some(Some(st.next_pid));
                    st.next_pid += 1;
                    (true, String::new())
                }
                ("bootout", _) => {
                    st.later = Some((2, None));
                    (true, String::new())
                }
                ("kill", Some("SIGTERM")) => {
                    st.later = Some((2, Some(None)));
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
        let bin = dir.path().join("bin").join("utter.app/Contents/MacOS");
        std::fs::create_dir_all(&bin).expect("bin");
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
            session_plist: s.home.state_dir().join("local.utter.plist"),
            program: s.program.clone(),
            uid: 501,
            launchd: fake,
            signature: &SignedOk,
            start_wait: Duration::from_millis(300),
        }
    }

    /// Every bundle passes (the real check needs a signed build).
    struct SignedOk;
    impl Signature for SignedOk {
        fn verify(&self, _bundle: &Path) -> Result<(), String> {
            Ok(())
        }
    }

    /// Every bundle fails, as a changed or ad-hoc-signed one would.
    struct SignedBad;
    impl Signature for SignedBad {
        fn verify(&self, _bundle: &Path) -> Result<(), String> {
            Err("the signature does not match".into())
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
        assert!(
            text.contains("<string>daemon</string>\n\t\t<string>--launchd</string>\n\t</array>"),
            "{text}"
        );
        assert!(
            text.contains("<key>AssociatedBundleIdentifiers</key>\n\t<array>\n\t\t<string>local.utter</string>\n\t</array>"),
            "{text}"
        );
        for absent in [
            "Nice",
            "LowPriorityIO",
            "Background",
            "EnvironmentVariables",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
    }

    fn session_plist(s: &Setup) -> PathBuf {
        s.home.state_dir().join("local.utter.plist")
    }

    #[test]
    fn start_with_login_start_off_runs_utter_for_this_session_only() {
        let s = setup();
        let fake = Fake::new(None);
        // Nothing answers on the socket in this test, so start reports the failure.
        let (_, r) = run(|io| service(&s, &fake).start(io));
        assert!(r.is_err_and(|e| e.0.contains("did not answer")));
        assert!(!s.plist.exists(), "start never turns on login start");
        assert!(session_plist(&s).exists());
        let calls = fake.calls();
        assert!(
            calls.contains(&format!(
                "bootstrap gui/501 {}",
                session_plist(&s).display()
            )),
            "{calls:?}"
        );
    }

    #[test]
    fn start_with_login_start_on_uses_the_login_entry() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        let _ = run(|io| service(&s, &fake).start(io));
        let calls = fake.calls();
        assert!(
            calls.contains(&format!("bootstrap gui/501 {}", s.plist.display())),
            "{calls:?}"
        );
        assert!(!session_plist(&s).exists());
    }

    #[test]
    fn stop_ends_utter_like_quit_and_leaves_login_start_alone() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        let (out, r) = run(|io| service(&s, &fake).stop(io));
        r.expect("stop");
        assert!(out.contains("starts again at login"), "{out}");
        let calls = fake.calls();
        assert!(
            calls.contains(&"kill SIGTERM gui/501/local.utter".to_owned()),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|c| c.starts_with("bootout")), "{calls:?}");
        assert!(s.plist.exists());
        let (_, r) = run(|io| service(&s, &fake).stop(io));
        r.expect("a second stop unloads the stopped job");
        let (out, r) = run(|io| service(&s, &fake).stop(io));
        r.expect("third stop");
        assert!(out.contains("not running"), "{out}");
    }

    #[test]
    fn stop_between_failed_starts_ends_the_restart_loop() {
        // A start that keeps failing is loaded with no process between launchd's retries.
        let s = setup();
        let fake = Fake::new(Some(None));
        let (out, r) = run(|io| service(&s, &fake).stop(io));
        r.expect("stop");
        assert!(out.contains("utter stopped"), "{out}");
        assert!(
            fake.calls()
                .contains(&"bootout gui/501/local.utter".to_owned()),
            "{:?}",
            fake.calls()
        );
    }

    #[test]
    fn uninstalling_is_refused_only_while_a_hand_started_utter_runs() {
        let s = setup();
        service(&s, &Fake::new(None))
            .refuse_uninstall()
            .expect("no utter runs");
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(200, &serde_json::json!({"state": "ready"}))
        });
        std::fs::rename(&utter.socket, s.home.socket()).expect("socket into the home");
        let r = service(&s, &Fake::new(None)).refuse_uninstall();
        assert!(r.is_err_and(|e| e.0.contains("started by hand")));
        service(&s, &Fake::new(Some(Some(7))))
            .refuse_uninstall()
            .expect("the script stops the login service's utter");
    }

    #[test]
    fn disable_says_so_when_a_hand_started_utter_runs() {
        let s = setup();
        let fake = Fake::new(None);
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(200, &serde_json::json!({"state": "ready"}))
        });
        std::fs::rename(&utter.socket, s.home.socket()).expect("socket into the home");
        let (_, r) = run(|io| service(&s, &fake).disable(io));
        assert!(r.is_err_and(|e| e.0.contains("started by hand")));
    }

    #[test]
    fn a_loaded_entry_without_the_launchd_flag_is_outdated() {
        let old = "{\n\targuments = {\n\t\t/x/utter.app/Contents/MacOS/utter\n\t\tdaemon\n\t}\n\tpid = 4\n}";
        let new = "{\n\targuments = {\n\t\t/x/utter\n\t\tdaemon\n\t\t--launchd\n\t}\n}";
        assert!(loaded_entry_outdated(old));
        assert!(!loaded_entry_outdated(new));
        assert!(
            !loaded_entry_outdated("{\n\tpid = 4\n}"),
            "no arguments shown: unknown"
        );
    }

    #[test]
    fn cancel_sends_sigusr1_through_launchd() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        let (out, r) = run(|io| service(&s, &fake).cancel(io));
        r.expect("cancel");
        assert!(out.contains("No job was running"), "{out}");
        assert!(
            fake.calls()
                .contains(&"kill SIGUSR1 gui/501/local.utter".to_owned())
        );
        fake.set(Some(None));
        let (_, r) = run(|io| service(&s, &fake).cancel(io));
        assert!(r.is_err_and(|e| e.0.contains("not running")));
    }

    #[test]
    fn enable_turns_on_login_start_and_starts_utter() {
        let s = setup();
        let fake = Fake::new(None);
        let _ = run(|io| service(&s, &fake).enable(io));
        assert!(s.plist.exists());
        let calls = fake.calls();
        assert!(
            calls.contains(&format!("bootstrap gui/501 {}", s.plist.display())),
            "{calls:?}"
        );
    }

    #[test]
    fn enable_while_running_keeps_the_running_utter() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        service(&s, &fake)
            .write_plist_at(&session_plist(&s))
            .expect("session plist");
        let (out, r) = run(|io| service(&s, &fake).enable(io));
        r.expect("enable");
        assert!(out.contains("starts at login"), "{out}");
        assert!(s.plist.exists());
        assert!(!session_plist(&s).exists());
        let calls = fake.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("bootout") || c.starts_with("kill")),
            "{calls:?}"
        );
    }

    #[test]
    fn enable_reloads_an_outdated_entry_so_the_new_one_runs() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        std::fs::create_dir_all(s.plist.parent().expect("dir")).expect("dir");
        std::fs::write(&s.plist, "an older entry").expect("old plist");
        let _ = run(|io| service(&s, &fake).enable(io));
        let calls = fake.calls();
        let out = calls.iter().position(|c| c.starts_with("bootout"));
        let boot = calls.iter().position(|c| c.starts_with("bootstrap"));
        assert!(
            matches!((out, boot), (Some(o), Some(b)) if b > o),
            "{calls:?}"
        );
    }

    #[test]
    fn disable_only_turns_off_login_start() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        let (out, r) = run(|io| service(&s, &fake).disable(io));
        r.expect("disable");
        assert!(out.contains("will not start at login"), "{out}");
        assert!(out.contains("keeps running"), "{out}");
        let calls = fake.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("bootout") || c.starts_with("kill")),
            "{calls:?}"
        );
        assert!(!s.plist.exists(), "no login entry");
        assert!(
            session_plist(&s).exists(),
            "runs on from the session-only entry"
        );
    }

    #[test]
    fn disable_works_even_when_the_build_fails_its_signature_check() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        let before = std::fs::read(&s.plist).expect("read");
        let mut svc = service(&s, &fake);
        svc.signature = &SignedBad;
        let (_, r) = run(|io| svc.disable(io));
        r.expect("disable never needs a valid signature");
        assert!(!s.plist.exists());
        assert_eq!(std::fs::read(session_plist(&s)).expect("moved"), before);
    }

    #[test]
    fn disable_after_quit_unloads_the_stopped_job() {
        // Loaded with no process (Quit, or retries of a failing start).
        let s = setup();
        let fake = Fake::new(Some(None));
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        let (out, r) = run(|io| service(&s, &fake).disable(io));
        r.expect("disable");
        assert!(!out.contains("keeps running"), "{out}");
        assert!(
            fake.calls()
                .contains(&"bootout gui/501/local.utter".to_owned())
        );
        assert!(!s.plist.exists() && !session_plist(&s).exists());
    }

    #[test]
    fn stop_force_ends_utter_at_once() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        let (out, r) = run(|io| service(&s, &fake).stop_force(io));
        r.expect("stop --force");
        let calls = fake.calls();
        let kill = calls
            .iter()
            .position(|c| c == "kill SIGKILL gui/501/local.utter")
            .expect("SIGKILL");
        let out_at = calls
            .iter()
            .position(|c| c == "bootout gui/501/local.utter")
            .expect("unloaded, so launchd does not start it again");
        assert!(kill < out_at, "{calls:?}");
        assert!(s.plist.exists(), "login start unchanged");
        assert!(out.contains("utter stopped"), "{out}");
    }

    #[test]
    fn uninstall_stops_utter_and_turns_off_login_start() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        service(&s, &fake)
            .write_plist_at(&session_plist(&s))
            .expect("session plist");
        let (out, r) = run(|io| service(&s, &fake).uninstall(io));
        r.expect("uninstall");
        assert!(out.contains("will not start at login"), "{out}");
        assert!(
            fake.calls()
                .contains(&"bootout gui/501/local.utter".to_owned())
        );
        assert!(!s.plist.exists() && !session_plist(&s).exists());
    }

    #[test]
    fn facts_tell_login_start_apart_from_running() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        let facts = service(&s, &fake).facts().expect("facts");
        assert_eq!((facts.login, facts.pid), (false, Some(42)));
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        fake.set(Some(None));
        let facts = service(&s, &fake).facts().expect("facts");
        assert_eq!(
            (facts.login, facts.pid, facts.outdated),
            (true, None, false)
        );
        std::fs::write(&s.plist, "an older entry").expect("old");
        assert!(service(&s, &fake).facts().expect("facts").outdated);
    }

    #[test]
    fn restart_ends_the_old_process_gently_then_starts_a_new_one() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        fake.set(Some(Some(42)));
        let _ = run(|io| service(&s, &fake).restart(io));
        let calls = fake.calls();
        let term = calls
            .iter()
            .position(|c| c == "kill SIGTERM gui/501/local.utter")
            .expect("SIGTERM, which gives a job its grace");
        let kick = calls
            .iter()
            .position(|c| c == "kickstart gui/501/local.utter")
            .expect("kickstart");
        assert!(
            kick > term + 3,
            "starts only once the old one is gone: {calls:?}"
        );
        assert!(!calls.iter().any(|c| c.contains("-k")), "{calls:?}");
    }

    #[test]
    fn restart_with_a_moved_program_reloads_after_launchd_lets_go() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        fake.set(Some(Some(42)));
        let other = s._dir.path().join("bin/other.app/Contents/MacOS");
        std::fs::create_dir_all(&other).expect("other bundle");
        let moved = other.join("utter");
        std::fs::copy(&s.program, &moved).expect("copy");
        let moved = std::fs::canonicalize(&moved).expect("real path");
        let mut svc = service(&s, &fake);
        svc.program = moved;
        let (_, r) = run(|io| svc.restart(io));
        assert!(
            r.is_err_and(|e| e.0.contains("did not answer")),
            "no socket in this test"
        );
        let calls = fake.calls();
        let boot = calls
            .iter()
            .position(|c| c.starts_with("bootstrap"))
            .expect("bootstrap");
        let out = calls
            .iter()
            .position(|c| c.starts_with("bootout"))
            .expect("bootout");
        assert!(boot > out + 3, "{calls:?}");
        assert!(!calls.iter().any(|c| c.contains("failed")));
    }

    #[test]
    fn install_creates_the_logs_folder_launchd_writes_stderr_into() {
        let s = setup();
        std::fs::remove_dir(s.home.logs_dir()).expect("no logs folder yet");
        let fake = Fake::new(None);
        let _ = run(|io| service(&s, &fake).install(io));
        assert!(s.home.logs_dir().is_dir(), "launchd does not create it");
    }

    #[test]
    fn cancel_says_whether_a_job_was_running() {
        let s = setup();
        let fake = Fake::new(Some(Some(42)));
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(
                200,
                &serde_json::json!({"state": "busy", "busy": true}),
            )
        });
        std::fs::rename(&utter.socket, s.home.socket()).expect("socket into the home");
        let (out, r) = run(|io| service(&s, &fake).cancel(io));
        r.expect("cancel");
        assert!(out.contains("Asked utter to stop the running job"), "{out}");
    }

    #[test]
    fn restart_waits_until_utter_has_finished_starting() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        fake.set(Some(Some(42)));
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(200, &serde_json::json!({"state": "starting"}))
        });
        std::fs::rename(&utter.socket, s.home.socket()).expect("socket into the home");
        // Until it has loaded its clients, a command right after `restart` gets 401.
        let (_, r) = run(|io| service(&s, &fake).restart(io));
        assert!(
            r.is_err_and(|e| e.0.contains("did not finish starting")),
            "a utter stuck in `starting` is not reported as running"
        );
    }

    #[test]
    fn restart_reports_a_ready_utter() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        fake.set(Some(Some(42)));
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(200, &serde_json::json!({"state": "ready"}))
        });
        std::fs::rename(&utter.socket, s.home.socket()).expect("socket into the home");
        let (out, r) = run(|io| service(&s, &fake).restart(io));
        r.expect("start");
        assert!(out.contains("utter is running"), "{out}");
    }

    #[test]
    fn uninstall_removes_the_service() {
        let s = setup();
        let fake = Fake::new(None);
        service(&s, &fake).write_plist_at(&s.plist).expect("plist");
        fake.set(Some(Some(42)));
        let (out, r) = run(|io| service(&s, &fake).uninstall(io));
        r.expect("uninstall");
        assert!(out.contains("will not start at login"), "{out}");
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
        assert!(check_program(&dev, &SignedOk).is_err_and(|e| e.0.contains("./install.sh")));
        check_program(&s.program, &SignedOk).expect("a private folder is fine");
        let odd: PathBuf = {
            use std::os::unix::ffi::OsStringExt;
            let mut bytes = s.program.as_os_str().as_encoded_bytes().to_vec();
            bytes.extend_from_slice(b"\xff");
            std::ffi::OsString::from_vec(bytes).into()
        };
        assert!(check_program(&odd, &SignedOk).is_err_and(|e| e.0.contains("UTF-8")));
        let link = s.program.with_file_name("via-link");
        std::os::unix::fs::symlink(&s.program, &link).expect("link");
        assert!(check_program(&link, &SignedOk).is_err_and(|e| e.0.contains("real path")));
        use std::os::unix::fs::PermissionsExt;
        let bin = s.program.parent().expect("bin");
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        assert!(check_program(&s.program, &SignedOk).is_err_and(|e| e.0.contains("another user")));
    }

    #[test]
    fn only_a_signed_utter_app_is_run_at_login() {
        let s = setup();
        let loose = s.program.parent().expect("MacOS").join("loose");
        std::fs::create_dir(&loose).expect("dir");
        let bare = loose.join("utter");
        std::fs::write(&bare, b"x").expect("bare");
        let bare = std::fs::canonicalize(&bare).expect("real");
        assert!(check_program(&bare, &SignedOk).is_err_and(|e| e.0.contains("utter.app")));
        assert!(check_program(&s.program, &SignedBad).is_err_and(|e| {
            e.0.contains("signature does not match") && e.0.contains("./install.sh")
        }));
    }

    #[test]
    fn an_ad_hoc_signed_bundle_fails_the_real_check() {
        let dir = tempfile::Builder::new()
            .prefix("us")
            .tempdir_in("/tmp")
            .expect("dir");
        let app = dir.path().join("utter.app");
        let macos = app.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).expect("bundle");
        std::fs::copy("/usr/bin/true", macos.join("utter")).expect("exe");
        std::fs::write(
            app.join("Contents/Info.plist"),
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
                "<plist version=\"1.0\"><dict>",
                "<key>CFBundleIdentifier</key><string>local.utter</string>",
                "<key>CFBundleExecutable</key><string>utter</string>",
                "</dict></plist>\n"
            ),
        )
        .expect("plist");
        // Ad hoc: no certificate, so no keychain and no dialog.
        let ok = std::process::Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--identifier", "local.utter"])
            .arg(&app)
            .status()
            .expect("codesign");
        assert!(ok.success());
        let err = Codesign
            .verify(&app)
            .expect_err("ad hoc is not utter's identity");
        assert!(
            err.contains("not signed with utter's signing identity"),
            "{err}"
        );
        // A requirement written to look like utter's is evaluated, not read as text.
        let ok = std::process::Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--identifier", "local.utter"])
            .arg(concat!(
                "-r=designated => identifier \"local.utter\" or ",
                "certificate leaf = H\"0000000000000000000000000000000000000000\""
            ))
            .arg(&app)
            .status()
            .expect("codesign");
        assert!(ok.success());
        let err = Codesign.verify(&app).expect_err("a look-alike requirement");
        assert!(
            err.contains("not signed with utter's signing identity"),
            "{err}"
        );
        // A changed executable fails the strict check first.
        std::fs::write(macos.join("utter"), b"changed").expect("tamper");
        let err = Codesign.verify(&app).expect_err("tampered");
        assert!(err.contains("changed since it was signed"), "{err}");
    }

    #[test]
    fn a_plist_from_before_the_launchd_flag_is_not_current() {
        let s = setup();
        let fake = Fake::new(Some(None));
        let svc = service(&s, &fake);
        let old = svc
            .plist_text()
            .replace("\t\t<string>--launchd</string>\n", "");
        std::fs::create_dir_all(s.plist.parent().expect("dir")).expect("dir");
        std::fs::write(&s.plist, old).expect("old plist");
        assert!(matches!(
            svc.view(),
            Ok(ServiceView::Installed { current: false, .. })
        ));
    }

    #[test]
    fn hardened_runtime_is_read_from_the_code_directory_line_only() {
        assert!(has_runtime(
            "Executable=/x/utter.app/Contents/MacOS/utter\nCodeDirectory v=20500 size=1 flags=0x10000(runtime) hashes=1+7 location=embedded\n"
        ));
        assert!(!has_runtime(
            "Executable=/x/flags=0x10000(runtime)/utter.app/Contents/MacOS/utter\nCodeDirectory v=20400 size=1 flags=0x2(adhoc) hashes=1+7 location=embedded\n"
        ));
        assert!(!has_runtime(""));
    }

    #[test]
    fn refresh_rewrites_an_installed_plist_without_starting_utter() {
        let s = setup();
        let fake = Fake::new(None);
        let svc = service(&s, &fake);
        let (_, r) = run(|io| svc.refresh(io));
        r.expect("nothing installed is fine");
        assert!(!s.plist.exists(), "refresh never installs");
        let old = svc
            .plist_text()
            .replace("\t\t<string>--launchd</string>\n", "");
        std::fs::create_dir_all(s.plist.parent().expect("dir")).expect("dir");
        std::fs::write(&s.plist, old).expect("old plist");
        let (out, r) = run(|io| svc.refresh(io));
        r.expect("refresh");
        assert!(out.contains("updated"), "{out}");
        assert_eq!(
            std::fs::read_to_string(&s.plist).expect("plist"),
            svc.plist_text()
        );
        assert!(
            !fake
                .calls()
                .iter()
                .any(|c| c.starts_with("bootstrap") || c.starts_with("kickstart")),
            "{:?}",
            fake.calls()
        );
    }

    #[test]
    fn a_folder_the_admin_group_can_change_is_fine_like_applications() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("us")
            .tempdir_in("/tmp")
            .expect("dir");
        let apps = dir.path().join("Applications");
        std::fs::create_dir(&apps).expect("apps");
        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o775)).expect("chmod");
        // Some other group (the temp folder's): refused.
        assert_eq!(
            changeable_by_others(&apps).expect("check"),
            Some(apps.clone())
        );
        // admin (gid 80): its members can become root anyway.
        if std::os::unix::fs::chown(&apps, None, Some(ADMIN_GID)).is_err() {
            return; // this user is not an admin; nothing more to check here
        }
        assert_eq!(changeable_by_others(&apps).expect("check"), None);
        // Anyone at all: still refused.
        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        assert_eq!(
            changeable_by_others(&apps).expect("check"),
            Some(apps.clone())
        );
    }
}
