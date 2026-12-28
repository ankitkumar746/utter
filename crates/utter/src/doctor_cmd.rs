//! `utter doctor [--json] [--fix]`: checks utter's folders, settings, client token,
//! model file (its full checksum), the running utter, the login service and memory, and
//! says how to fix each problem. `--fix` removes leftover temporary token files.

use std::io::Write;
use std::path::Path;

use utter_core::models::{Entry, Kind};
use utter_core::paths::UtterHome;

use crate::cmd::{CmdError, Out, printable};
use crate::service::ServiceView;

/// How a check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Nothing to do.
    Ok,
    /// Worth knowing; utter works.
    Note,
    /// utter does not work, or is at risk, until fixed.
    Problem,
}

/// One check's result.
#[derive(Debug)]
pub struct Finding {
    /// Which check.
    pub check: &'static str,
    /// How it came out.
    pub level: Level,
    /// What was found.
    pub detail: String,
    /// The command or step that fixes it.
    pub fix: Option<String>,
}

/// What the doctor looks at.
pub struct Doctor<'a> {
    /// utter's home.
    pub home: &'a UtterHome,
    /// The model list.
    pub list: &'a [Entry],
    /// This build's engine.
    pub engine: &'a str,
    /// What launchd has for the login service.
    pub service: ServiceView,
    /// macOS memory pressure: `normal`, `warning` or `critical`.
    pub pressure: &'a str,
    /// Remove what can be removed safely (leftover temporary token files).
    pub fix: bool,
    /// How the daemon would start the worker in its sandbox; `None` skips the live
    /// check (tests without a real utter binary).
    pub sandbox: Option<utter_daemon::sandbox::Setup>,
}

/// Runs every check. Progress (the checksum) goes to `progress`.
pub fn check(d: &Doctor<'_>, progress: &mut dyn Write) -> Vec<Finding> {
    let mut f = Findings(Vec::new());
    let home = d.home;
    if !home.root().exists() {
        f.problem(
            "folder",
            format!("{} does not exist yet", home.root().display()),
            "utter setup",
        );
        return f.0;
    }
    let safe = home.check();
    match &safe {
        Ok(()) => f.ok(
            "folder",
            format!("{} is private to you", home.root().display()),
        ),
        Err(e) => f.problem_no_fix("folder", e.to_string()),
    }
    folders_access(home, &mut f);
    match home
        .root()
        .parent()
        .map(crate::service::changeable_by_others)
    {
        Some(Ok(Some(open))) => f.problem(
            "parents",
            format!(
                "{} can be changed by another user, who could replace utter's folder",
                open.display()
            ),
            format!("chmod go-w {}", shell_path(&open)),
        ),
        Some(Err(e)) => f.problem_no_fix("parents", format!("cannot check the folders above: {e}")),
        _ => f.ok("parents", "the folders above are yours".into()),
    }
    let config = settings(home, &mut f);
    words(home, &mut f);
    // Nothing is removed from a folder others may be able to change.
    token(home, d.fix && safe.is_ok(), &mut f);
    model(d, config.as_ref(), progress, &mut f);
    let answering = running(d, &mut f);
    if let Some(c) = config.as_ref() {
        use utter_core::config::Output;
        let needs = Needs {
            dictation: c.dictation,
            typing: c.dictation_output != Output::Clipboard,
            chosen_apps: utter_app::macos::app_access::available(),
        };
        // A folder others may change could hold someone else's file.
        let trusted = trusted_permissions(home, answering && safe.is_ok());
        permission_findings(trusted.as_ref(), needs, &mut f);
    }
    sandbox(d, config.as_ref(), safe.is_ok(), &mut f);
    load_times(d, &mut f);
    service(d, &mut f);
    match d.pressure {
        "normal" => f.ok("memory", "macOS memory pressure is normal".into()),
        other => f.note(
            "memory",
            format!(
                "macOS memory pressure is {}; utter may unload its model or refuse long recordings",
                printable(other)
            ),
            Some("close apps you are not using".into()),
        ),
    }
    f.0
}

/// What dictation needs from macOS, from the settings.
#[derive(Debug, Clone, Copy)]
pub struct Needs {
    /// `dictation` is on.
    pub dictation: bool,
    /// The output types text (`type`, `type_and_copy`), so ⌘V needs its permission.
    pub typing: bool,
    /// macOS 27.3 and later: pasting is allowed app by app, and is optional.
    pub chosen_apps: bool,
}

/// The three permissions dictation uses. `None`: no trusted `permissions.json` (utter not
/// running, another build, no menu bar app). macOS cannot tell utter "allowed but not
/// restarted" from "not allowed", so the text says both.
fn permission_findings(
    p: Option<&utter_app::permissions::Permissions>,
    needs: Needs,
    f: &mut Findings,
) {
    use utter_app::menu::Pane;
    use utter_app::permissions::Grant;
    let Some(p) = p else {
        f.note(
            "dictation",
            "permissions unknown: utter is not running, or its menu bar app has not reported them"
                .into(),
            None,
        );
        return;
    };
    let fix = |pane: Pane, restart: bool| {
        let open = format!("open \"{}\"", pane.url());
        if pane == Pane::Accessibility && needs.chosen_apps {
            format!(
                "{open}, click +, pick utter under Recently Requested, click Choose Apps and add the apps you dictate into"
            )
        } else if pane == Pane::Accessibility {
            // utter is listed there only after macOS asked, at its first typed dictation.
            format!(
                "dictate once so macOS asks (or {open} and add utter with +), switch utter on, then `utter restart`"
            )
        } else if restart {
            format!("{open}, switch utter on, then `utter restart`")
        } else {
            format!("{open} and switch utter on")
        }
    };
    let rows = [
        (
            "microphone",
            p.microphone,
            Pane::Microphone,
            needs.dictation,
            false,
            "the microphone (to record while you dictate)",
        ),
        (
            "keys",
            p.input_monitoring,
            Pane::InputMonitoring,
            needs.dictation,
            true,
            "Input Monitoring (to notice the trigger key)",
        ),
        (
            "typing",
            p.post_events,
            Pane::Accessibility,
            needs.dictation && needs.typing && !needs.chosen_apps,
            !needs.chosen_apps,
            if needs.chosen_apps {
                "pasting (utter presses ⌘V in the apps you choose; without it utter copies your words)"
            } else {
                "Accessibility (to press ⌘V; it is full control of the user interface)"
            },
        ),
    ];
    for (check, grant, pane, needed, restart, what) in rows {
        match grant {
            Grant::Allowed => f.ok(check, format!("{what}: allowed")),
            Grant::NotAsked => f.note(
                check,
                format!("{what}: not asked yet; macOS asks the first time you dictate"),
                None,
            ),
            Grant::Unknown => f.note(check, format!("{what}: unknown"), None),
            Grant::Denied | Grant::Restricted => {
                let detail = if restart {
                    format!("{what}: not allowed (or allowed but utter not restarted)")
                } else {
                    format!("{what}: not allowed")
                };
                if needed {
                    f.problem(check, detail, fix(pane, restart));
                } else {
                    f.note(check, detail, Some(fix(pane, restart)));
                }
            }
        }
    }
}

/// The running utter's grants, when they can be trusted (L6): the file was written by the
/// process named in the lock file, that daemon answers, and it is this very build.
pub fn trusted_permissions(
    home: &UtterHome,
    answering: bool,
) -> Option<utter_app::permissions::Permissions> {
    use utter_app::permissions::{Grant, read};
    if !answering {
        return None;
    }
    let pid = utter_core::lock::read_lock_pid(home)?;
    let p = read(&home.state_dir(), pid, utter_core::FULL_VERSION);
    let all_unknown = [p.microphone, p.input_monitoring, p.post_events]
        .iter()
        .all(|g| *g == Grant::Unknown);
    (!all_unknown).then_some(p)
}

struct Findings(Vec<Finding>);

impl Findings {
    fn push(&mut self, check: &'static str, level: Level, detail: String, fix: Option<String>) {
        self.0.push(Finding {
            check,
            level,
            detail,
            fix,
        });
    }
    fn ok(&mut self, check: &'static str, detail: String) {
        self.push(check, Level::Ok, detail, None);
    }
    fn note(&mut self, check: &'static str, detail: String, fix: Option<String>) {
        self.push(check, Level::Note, detail, fix);
    }
    fn problem(&mut self, check: &'static str, detail: String, fix: impl Into<String>) {
        self.push(check, Level::Problem, detail, Some(fix.into()));
    }
    fn problem_no_fix(&mut self, check: &'static str, detail: String) {
        self.push(check, Level::Problem, detail, None);
    }
}

/// A path as typed in a shell (quoted when it has anything but plain characters).
fn shell_path(path: &Path) -> String {
    let text = path.display().to_string();
    if text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-~".contains(&b))
    {
        text
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// Access-control lists on utter's folders give access the mode bits do not show.
fn folders_access(home: &UtterHome, f: &mut Findings) {
    let folders = [
        home.root().to_path_buf(),
        home.clients_dir(),
        home.models_dir(),
        home.history_dir(),
        home.feedback_dir(),
        home.state_dir(),
        home.logs_dir(),
    ];
    let existing: Vec<_> = folders.iter().filter(|p| p.exists()).collect();
    if let Some(unknown) = existing.iter().find(|p| has_acl(p).is_none()) {
        f.problem_no_fix(
            "access",
            format!(
                "could not check {} for access rules (ACLs)",
                unknown.display()
            ),
        );
        return;
    }
    let with_acl: Vec<_> = existing
        .into_iter()
        .filter(|p| has_acl(p) == Some(true))
        .collect();
    match with_acl.first() {
        None => f.ok(
            "access",
            "no extra access rules (ACLs) on utter's folders".into(),
        ),
        Some(first) => f.problem(
            "access",
            format!(
                "{} has extra access rules (an ACL) that may let others in{}",
                first.display(),
                if with_acl.len() > 1 {
                    format!(", and {} more folders", with_acl.len() - 1)
                } else {
                    String::new()
                }
            ),
            with_acl
                .iter()
                .map(|p| format!("chmod -N {}", shell_path(p)))
                .collect::<Vec<_>>()
                .join("; "),
        ),
    }
}

/// Whether the folder has an access-control list: `ls -e` lists its entries as
/// ` 0: ...` lines after the folder's own (the `+` after the mode is hidden by `@` when
/// the folder also has extended attributes).
fn has_acl(path: &Path) -> Option<bool> {
    std::process::Command::new("/bin/ls")
        .arg("-lde")
        .arg(path)
        .env_clear()
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout).lines().skip(1).any(|l| {
                l.trim_start()
                    .split_once(':')
                    .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
        })
}

fn settings(home: &UtterHome, f: &mut Findings) -> Option<utter_core::config::Config> {
    let path = home.config_file();
    let parsed = utter_core::config::read_settings_text(&path)
        .map_err(|e| e.to_string())
        .and_then(|text| utter_core::config::parse_config(&text).map_err(|e| e.detail()));
    match parsed {
        Ok(c) => {
            let detail = if path.exists() {
                format!("{} is valid", path.display())
            } else {
                "no settings file; the defaults apply".into()
            };
            f.ok("settings", detail);
            Some(c)
        }
        Err(problem) => {
            f.problem(
                "settings",
                format!("{}: {}", path.display(), printable(&problem)),
                format!(
                    "fix {} by hand; until then utter refuses transcriptions",
                    path.display()
                ),
            );
            None
        }
    }
}

/// The word list, for those who have one.
fn words(home: &UtterHome, f: &mut Findings) {
    let path = home.words_file();
    if path.symlink_metadata().is_err() {
        return;
    }
    match utter_core::words::load(&path) {
        Ok(words) => f.ok(
            "word list",
            format!("{} is valid ({} listed)", path.display(), words.entries().len()),
        ),
        Err(e) => f.problem(
            "word list",
            crate::words_cmd::file_problem(home, &e),
            format!(
                "fix {} by hand; until then utter goes on with the last list that was right, or with none",
                path.display()
            ),
        ),
    }
}

fn token(home: &UtterHome, fix: bool, f: &mut Findings) {
    let cli: utter_core::clients::ClientName = "cli".parse().expect("a valid name");
    let store = utter_core::clients::ClientStore::new(home);
    if store.read(&cli).is_some() {
        f.ok("token", "the utter command has its client token".into());
    } else if home.clients_dir().join("cli.token").exists() {
        f.problem(
            "token",
            "the utter command's token file is damaged or not private (mode 0600)".into(),
            "utter clients rotate cli",
        );
    } else {
        f.problem(
            "token",
            "the utter command has no client token, so `utter status` shows little".into(),
            "utter clients add cli",
        );
    }
    if !home.clients_dir().exists() {
        f.ok("leftovers", "no leftover token files".into());
        f.ok("reserved", "no token uses the reserved name utter".into());
        return;
    }
    let reserved = home
        .clients_dir()
        .join(format!("{}.token", utter_core::clients::RESERVED));
    if reserved.symlink_metadata().is_ok() {
        f.problem(
            "reserved",
            "a token file named utter.token exists; utter never uses it (the name is reserved for its menu bar app)".into(),
            "utter clients revoke utter",
        );
    } else {
        f.ok("reserved", "no token uses the reserved name utter".into());
    }
    match store.leftovers() {
        Ok(left) if left.is_empty() => f.ok("leftovers", "no leftover token files".into()),
        Ok(_) if fix => match store.remove_leftovers() {
            Ok(n) => f.ok(
                "leftovers",
                format!("removed {n} leftover temporary token files"),
            ),
            Err(e) => f.problem_no_fix("leftovers", format!("could not remove them: {e}")),
        },
        Ok(left) => f.problem(
            "leftovers",
            format!(
                "{} temporary token files were left by an interrupted command; they hold working tokens",
                left.len()
            ),
            "utter doctor --fix",
        ),
        Err(e) => f.problem_no_fix("leftovers", format!("cannot read the clients folder: {e}")),
    }
}

fn model(
    d: &Doctor<'_>,
    config: Option<&utter_core::config::Config>,
    progress: &mut dyn Write,
    f: &mut Findings,
) {
    let default = d
        .list
        .iter()
        .find(|e| e.kind == Kind::Speech)
        .map_or("<model>", |e| e.id);
    let Some(config) = config else {
        f.note(
            "model",
            "not checked: the settings file has a problem".into(),
            None,
        );
        return;
    };
    let Some(id) = config.model.as_ref() else {
        f.problem(
            "model",
            "no model chosen".into(),
            format!("utter models download {default}; utter models use {default}"),
        );
        return;
    };
    let id = id.as_str();
    let Some(entry) = d.list.iter().find(|e| e.id == id) else {
        f.problem(
            "model",
            format!(
                "the chosen model {} is not in this utter's list",
                printable(id)
            ),
            "utter models list",
        );
        return;
    };
    if !entry.engines.contains(&d.engine) {
        f.problem(
            "model",
            format!("{id} was not tested with this utter's engine"),
            "utter models list",
        );
        return;
    }
    let redownload = format!("utter models download {id}");
    if utter_core::download::record(d.home, entry).is_none() {
        f.problem(
            "model",
            format!("{id} is missing, or changed since it was checked"),
            redownload,
        );
        return;
    }
    let path = d.home.models_dir().join(entry.file);
    let _ = writeln!(
        progress,
        "Checking {id}'s checksum ({} MB)...",
        crate::models_cmd::mb(entry.size)
    );
    match utter_core::verified::hash_file(&path, |_| {}) {
        Ok(r) if r.sha256 == entry.sha256 => {
            f.ok("model", format!("{id} is chosen and its checksum matches"));
        }
        Ok(_) => f.problem(
            "model",
            format!("{id}'s file does not match its checksum: it is damaged"),
            format!("utter models remove {id}; {redownload}"),
        ),
        Err(e) => f.problem_no_fix("model", format!("cannot read {}: {e}", path.display())),
    }
    if !utter_core::licences::load(&utter_core::licences::path(d.home)).has(id) {
        f.note(
            "licence",
            format!("{id}'s licence was not accepted through utter"),
            Some(redownload),
        );
    }
    if let Some(vad) = d.list.iter().find(|e| e.kind == Kind::SilenceDetector) {
        if utter_core::download::record(d.home, vad).is_some() {
            f.ok("silence", "the silence detector is ready".into());
        } else {
            f.note(
                "silence",
                "the silence detector is missing, so silence is not trimmed".into(),
                Some(format!("utter models download {id}")),
            );
        }
    }
}

/// How many recent sandboxed loads are compared.
const LOADS_KEPT: usize = 5;
/// A load this many times the usual one is reported.
const SLOW_FACTOR: u64 = 3;

/// The load times (ms) of the last sandboxed model loads in `lines`, oldest first.
fn sandboxed_load_times(lines: &[String]) -> Vec<u64> {
    let times: Vec<u64> = lines
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["event"] == "model_loaded" && v["sandboxed"] == true)
        .filter_map(|v| v["load_ms"].as_u64())
        .collect();
    times[times.len().saturating_sub(LOADS_KEPT)..].to_vec()
}

/// `(last, usual)` when the last load took over 3× the median of at least three
/// earlier ones.
fn slow_load(times: &[u64]) -> Option<(u64, u64)> {
    let (&last, earlier) = times.split_last()?;
    if earlier.len() < 3 {
        return None;
    }
    let mut sorted = earlier.to_vec();
    sorted.sort_unstable();
    let usual = sorted[sorted.len() / 2];
    (last > usual * SLOW_FACTOR).then_some((last, usual))
}

fn seconds(ms: u64) -> String {
    format!("{:.1} s", ms as f64 / 1000.0)
}

/// How long the model took to load in the sandbox lately (M3 carried item): a sudden
/// slow load can mean the sandbox now blocks something the GPU needs.
fn load_times(d: &Doctor<'_>, f: &mut Findings) {
    let mut lines = crate::log_cmd::last_lines(&crate::log_cmd::log_file(d.home, 1));
    lines.extend(crate::log_cmd::last_lines(&crate::log_cmd::log_file(
        d.home, 0,
    )));
    let times = sandboxed_load_times(&lines);
    let Some(&last) = times.last() else { return };
    match slow_load(&times) {
        Some((last, usual)) => f.note(
            "model load",
            format!(
                "the last model load took {}, the usual is {}",
                seconds(last),
                seconds(usual)
            ),
            Some(
                "if this repeats, run `utter doctor` again and check `utter status` for the GPU"
                    .into(),
            ),
        ),
        None => f.ok(
            "model load",
            format!("the last model load took {} in the sandbox", seconds(last)),
        ),
    }
}

/// The worker sandbox: on (the setting), and working (the probe, run through the real
/// profile).
fn sandbox(
    d: &Doctor<'_>,
    config: Option<&utter_core::config::Config>,
    home_safe: bool,
    f: &mut Findings,
) {
    use utter_daemon::sandbox::CheckError;
    if config.is_some_and(|c| !c.worker_sandbox) {
        f.problem(
            "sandbox",
            "the worker sandbox is off: the speech worker can reach the network and your files"
                .into(),
            "utter config set worker_sandbox true",
        );
        return;
    }
    // The check writes a file in `models` and a socket in `state`: not in a home others
    // may change (reported above).
    let (Some(setup), true) = (&d.sandbox, home_safe) else {
        return;
    };
    match utter_daemon::sandbox::self_check(setup, d.home.root(), None) {
        Ok(()) => f.ok(
            "sandbox",
            "the speech worker's sandbox refuses the network, your files and other programs".into(),
        ),
        Err(e @ CheckError::Leak(_)) => f.problem(
            "sandbox",
            printable(&e.to_string()),
            "update utter (and macOS); utter will not run the worker until this passes",
        ),
        Err(e @ CheckError::CouldNotRun(_)) => f.problem(
            "sandbox",
            printable(&e.to_string()),
            "run utter doctor again; if this stays, `utter config set worker_sandbox false` \
             keeps you working, without the sandbox's protection",
        ),
    }
}

/// Whether utter answers its health check.
fn running(d: &Doctor<'_>, f: &mut Findings) -> bool {
    let client = crate::client::Client::with_token(d.home.socket(), None);
    let start = match d.service {
        ServiceView::Installed {
            loaded: Some(Some(_)),
            ..
        } => "utter restart",
        // The login service runs the default home only.
        ServiceView::NotForThisHome => {
            "`utter daemon` in a terminal (this UTTER_HOME is for development)"
        }
        _ => "utter start",
    };
    let health = match client.get("/v1/health", crate::client::QUICK) {
        Ok(r) if r.status == 200 => r.body,
        Ok(r) => {
            f.problem(
                "running",
                format!("utter answered its health check with {}", r.status),
                start,
            );
            return false;
        }
        Err(crate::client::ClientError::NotRunning) => {
            f.problem("running", "utter is not running".into(), start);
            return false;
        }
        Err(crate::client::ClientError::NotOurs(_)) => {
            f.problem(
                "running",
                format!(
                    "{} belongs to another user; nothing was sent to it",
                    d.home.socket().display()
                ),
                format!(
                    "find out who made it (`ls -l {}`), and remove it",
                    shell_path(&d.home.socket())
                ),
            );
            return false;
        }
        Err(e) => {
            f.problem("running", format!("utter does not answer: {e}"), start);
            return false;
        }
    };
    let state = printable(health["state"].as_str().unwrap_or("unknown"));
    if state == "error" {
        f.problem_no_fix(
            "running",
            format!(
                "utter is running but in error: {}",
                printable(health["detail"].as_str().unwrap_or("no detail"))
            ),
        );
    } else {
        f.ok("running", format!("utter is running ({state})"));
    }
    if health["version"].as_str() != Some(utter_core::VERSION)
        || health["build"].as_str() != Some(utter_core::BUILD_ID)
    {
        let fix = if d.service == ServiceView::NotForThisHome {
            "stop the `utter daemon` you started, and start it again"
        } else {
            "utter restart"
        };
        f.note(
            "build",
            "the running utter is another build than this command".into(),
            Some(fix.into()),
        );
    }
    true
}

fn service(d: &Doctor<'_>, f: &mut Findings) {
    match d.service {
        ServiceView::NotForThisHome => f.note(
            "service",
            "UTTER_HOME is not the default, and the login service runs the default home only"
                .into(),
            None,
        ),
        ServiceView::NotInstalled => f.note(
            "service",
            "utter does not start at login".into(),
            Some("utter enable".into()),
        ),
        ServiceView::Installed { current: false, .. } => f.problem(
            "service",
            "the login service runs another utter program or folder, or was set up by an older utter".into(),
            "utter restart",
        ),
        ServiceView::Installed { login, loaded, .. } => {
            let running = match loaded {
                Some(Some(pid)) => format!("utter is running (process {pid})"),
                _ => "utter is not running".into(),
            };
            if login {
                f.ok("service", format!("utter starts at login; {running}"));
            } else {
                f.note(
                    "service",
                    format!("utter does not start at login; {running} for this session"),
                    Some("utter enable".into()),
                );
            }
        }
    }
    let stderr = d.home.logs_dir().join("stderr.log");
    if let Some(bytes) = tail(&stderr, 64 << 10)
        && let Some(last) = String::from_utf8_lossy(&bytes)
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
    {
        f.note(
            "stderr",
            format!(
                "launchd recorded output from utter in {}; last line: {}",
                stderr.display(),
                printable(last)
            ),
            None,
        );
    }
}

/// The last `max` bytes of a file (not following a link).
fn tail(path: &Path, max: u64) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(max))).ok()?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// `utter doctor`: prints the findings; fails when there is a problem.
#[cfg(test)]
pub fn doctor(d: &Doctor<'_>, io: &mut Out<'_>, json: bool) -> Result<(), CmdError> {
    let findings = check(d, io.err);
    report(&findings, io, json)
}

/// Whether the model check passed (`--engine` loads only a model that did).
pub fn model_ok(findings: &[Finding]) -> bool {
    findings
        .iter()
        .any(|f| f.check == "model" && f.level == Level::Ok)
}

/// Prints the findings; fails when there is a problem.
pub fn report(findings: &[Finding], io: &mut Out<'_>, json: bool) -> Result<(), CmdError> {
    let problems = findings
        .iter()
        .filter(|f| f.level == Level::Problem)
        .count();
    if json {
        let list: Vec<_> = findings
            .iter()
            .map(|f| {
                let mut v = serde_json::json!({
                    "check": f.check,
                    "level": match f.level {
                        Level::Ok => "ok",
                        Level::Note => "note",
                        Level::Problem => "problem",
                    },
                    "detail": f.detail,
                });
                if let Some(fix) = &f.fix {
                    v["fix"] = serde_json::json!(fix);
                }
                v
            })
            .collect();
        writeln!(
            io.out,
            "{}",
            serde_json::json!({ "findings": list, "problems": problems })
        )?;
    } else {
        for f in findings {
            let label = match f.level {
                Level::Ok => "ok",
                Level::Note => "note",
                Level::Problem => "PROBLEM",
            };
            writeln!(io.out, "{label:<8} {:<10} {}", f.check, f.detail)?;
            if let Some(fix) = &f.fix {
                writeln!(io.out, "{:<19} fix: {fix}", "")?;
            }
        }
    }
    match problems {
        0 => {
            if !json {
                writeln!(io.out, "\nNo problems found.")?;
            }
            Ok(())
        }
        1 => Err(CmdError("1 problem found; its fix is shown above".into())),
        n => Err(CmdError(format!(
            "{n} problems found; their fixes are shown above"
        ))),
    }
}

/// Whether the running utter leaves room for a second model: not running, or `ready`
/// or `error` with no model loaded and no job. Anything else (starting, loading, a job,
/// no clear answer) is refused.
fn daemon_leaves_room(home: &UtterHome, never_unloads: bool) -> Result<(), CmdError> {
    let reply = crate::client::Client::with_token(home.socket(), None)
        .get("/v1/health", crate::client::QUICK);
    let health = match reply {
        Err(crate::client::ClientError::NotRunning) => return Ok(()),
        Err(e) => {
            return Err(CmdError(format!(
                "cannot tell whether the running utter has its model loaded ({e}); try again"
            )));
        }
        Ok(r) => r.body,
    };
    if health["models"][0]["loaded"] == true {
        let how = if never_unloads {
            "`utter stop` (with idle_unload_minutes = 0 it reloads at once after `utter cancel`), then `utter start` afterwards"
        } else {
            "`utter cancel` unloads it (it loads again on the next request)"
        };
        return Err(CmdError(format!(
            "the running utter has its model loaded, and two at once may not fit in memory; {how}, then run this again"
        )));
    }
    let state = printable(health["state"].as_str().unwrap_or("unknown"));
    // Between two jobs `busy` is briefly false while others still wait.
    let working = health["busy"] == true || health["queued"].as_u64().is_some_and(|n| n > 0);
    if working || !matches!(state.as_str(), "ready" | "error") {
        return Err(CmdError(format!(
            "the running utter is {}; run this again when `utter status` shows it idle",
            if working { "busy" } else { state.as_str() }
        )));
    }
    Ok(())
}

/// `utter doctor --engine`: loads the chosen model here, in the foreground, and
/// transcribes the built-in 10-second clip, so the engine's own messages show. Refused
/// while the running utter has its model loaded, or memory pressure is critical: two
/// models at once do not fit an 8 GB Mac.
pub fn engine_check(
    d: &Doctor<'_>,
    engine: &mut dyn utter_engine::Engine,
    clip: &utter_daemon::selftest::Clip,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    // A folder others can change could have the model swapped under the engine.
    d.home.check().map_err(|e| {
        CmdError(format!(
            "--engine skipped: utter's folder is not private ({e})"
        ))
    })?;
    let config = utter_core::config::load_config(&d.home.config_file())
        .map_err(|e| CmdError(format!("the settings file has a problem: {}", e.detail())))?;
    let never_unloads = config.idle_unload_minutes == 0;
    daemon_leaves_room(d.home, never_unloads)?;
    if d.pressure == "critical" {
        return Err(CmdError(
            "macOS memory pressure is critical; close some apps, then run this again".into(),
        ));
    }
    let id = config
        .model
        .ok_or_else(|| CmdError("no model chosen; see `utter models list`".into()))?;
    let entry = d
        .list
        .iter()
        .find(|e| e.id == id.as_str())
        .ok_or_else(|| CmdError(format!("{} is not in this utter's list", id.as_str())))?;
    let record = utter_core::download::record(d.home, entry).ok_or_else(|| {
        CmdError(format!(
            "{} is missing or changed; run `utter models download {}`",
            entry.id, entry.id
        ))
    })?;
    let audio = utter_core::wav::parse_wav(&clip.wav)
        .map_err(|_| CmdError("the built-in test clip cannot be read".into()))?;
    writeln!(
        io.out,
        "Loading {} (the engine's messages follow)...",
        entry.id
    )?;
    io.out.flush()?;
    let started = std::time::Instant::now();
    engine
        .load(&utter_core::proto::LoadSpec {
            model_id: entry.model_id(),
            model_path: d.home.models_dir().join(entry.file),
            vad_path: None,
            model_check: Some(utter_core::verified::FileCheck::of(&record)),
            vad_check: None,
        })
        .map_err(|e| {
            CmdError(format!(
                "the model failed to load: {}",
                printable(e.text().as_str())
            ))
        })?;
    let loaded = started.elapsed();
    // utter may have started loading its own model meanwhile: do not keep two.
    if let Err(e) = daemon_leaves_room(d.home, never_unloads) {
        engine.unload();
        return Err(e);
    }
    let started = std::time::Instant::now();
    let result = engine.transcribe(
        &audio.samples,
        &utter_core::types::JobOptions {
            trim_silence: false,
            ..Default::default()
        },
    );
    let took = started.elapsed();
    engine.unload();
    let text = result
        .map_err(|e| {
            CmdError(format!(
                "the engine failed on the test clip: {}",
                printable(e.text().as_str())
            ))
        })?
        .raw;
    let wrong = utter_daemon::selftest::wer(&clip.text, &text);
    let speed = audio.duration_ms as f64 / took.as_millis().max(1) as f64;
    writeln!(io.out, "Heard: \"{}\"", printable(text.trim()))?;
    writeln!(
        io.out,
        "Loaded in {:.1} s; the {:.0} s clip took {:.1} s ({speed:.0}x real time); {:.0}% of words wrong.",
        loaded.as_secs_f64(),
        audio.duration_ms as f64 / 1000.0,
        took.as_secs_f64(),
        wrong * 100.0
    )?;
    if wrong > utter_daemon::selftest::MAX_WER {
        return Err(CmdError(format!(
            "the engine got over {:.0}% of the words wrong; try `utter models download {}` to check the file, and see the engine's messages above",
            utter_daemon::selftest::MAX_WER * 100.0,
            entry.id
        )));
    }
    writeln!(io.out, "The engine works.")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models_cmd::tests::{SPEECH, VAD, test_list};

    fn home() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::Builder::new()
            .prefix("ud")
            .tempdir_in("/tmp")
            .expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        (dir, home)
    }

    /// A home as `utter setup` leaves it: folders, the cli token, the model verified
    /// and chosen, its licence accepted.
    fn set_up(home: &UtterHome, list: &[Entry]) {
        home.ensure().expect("home");
        utter_core::clients::ClientStore::new(home)
            .add(&"cli".parse().expect("name"))
            .expect("cli");
        let mut verified = utter_core::verified::load(&utter_core::verified::path(home));
        for (e, bytes) in [(&list[0], SPEECH), (&list[2], VAD)] {
            let path = home.models_dir().join(e.file);
            std::fs::write(&path, bytes).expect("model");
            verified.set(utter_core::verified::hash_file(&path, |_| {}).expect("hash"));
        }
        utter_core::verified::save(&utter_core::verified::path(home), &verified).expect("save");
        let mut accepted = utter_core::licences::Accepted::default();
        accepted.add(list[0].id);
        accepted.add(list[2].id);
        utter_core::licences::save(&utter_core::licences::path(home), &accepted).expect("lic");
        std::fs::write(home.config_file(), format!("model = \"{}\"\n", list[0].id)).expect("cfg");
    }

    fn doctor_for<'a>(home: &'a UtterHome, list: &'a [Entry]) -> Doctor<'a> {
        Doctor {
            home,
            list,
            engine: "e",
            service: ServiceView::Installed {
                login: true,
                current: true,
                loaded: Some(None),
            },
            pressure: "normal",
            fix: false,
            sandbox: None,
        }
    }

    fn level(findings: &[Finding], check: &str) -> Level {
        findings
            .iter()
            .find(|f| f.check == check)
            .unwrap_or_else(|| panic!("no {check} in {findings:?}"))
            .level
    }

    fn problems(findings: &[Finding]) -> Vec<&'static str> {
        findings
            .iter()
            .filter(|f| f.level == Level::Problem)
            .map(|f| f.check)
            .collect()
    }

    #[test]
    fn no_folder_yet_says_run_setup() {
        let (_d, home) = home();
        let list = test_list();
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        assert_eq!(problems(&f), ["folder"]);
        assert_eq!(f[0].fix.as_deref(), Some("utter setup"));
    }

    #[test]
    fn a_set_up_home_has_one_problem_utter_not_answering() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        assert_eq!(problems(&f), ["running"], "{f:?}");
        let running = f.iter().find(|f| f.check == "running").expect("running");
        assert_eq!(running.detail, "utter is not running");
        let none = check(&doctor_for(&home, &list), &mut std::io::sink());
        assert!(
            none.iter()
                .any(|f| f.check == "settings" && f.detail.contains("is valid"))
        );
        for check in [
            "folder", "settings", "token", "model", "silence", "service", "memory",
        ] {
            assert_eq!(level(&f, check), Level::Ok, "{check}: {f:?}");
        }
    }

    #[test]
    fn the_worker_sandbox_off_is_a_problem_with_its_fix() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let with_model = std::fs::read_to_string(home.config_file()).expect("cfg");
        std::fs::write(
            home.config_file(),
            format!("{with_model}worker_sandbox = false\n"),
        )
        .expect("cfg");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let found = f.iter().find(|f| f.check == "sandbox").expect("sandbox");
        assert_eq!(found.level, Level::Problem, "{found:?}");
        assert!(found.detail.contains("network"), "{found:?}");
        assert_eq!(
            found.fix.as_deref(),
            Some("utter config set worker_sandbox true")
        );
    }

    /// A stand-in sandbox-exec that answers the probe with `answer`.
    fn fake_sandbox(home: &UtterHome, answer: &str) -> utter_daemon::sandbox::Setup {
        use std::os::unix::fs::PermissionsExt;
        let state = home.state_dir();
        std::fs::write(state.join("answer"), answer).expect("answer");
        let fake = state.join("fake-sx");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\ncat > /dev/null\ncat '{}'\n",
                state.join("answer").display()
            ),
        )
        .expect("fake");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        utter_daemon::sandbox::Setup {
            exe: "/usr/bin/true".into(),
            models: home.models_dir(),
            cache_root: Some(state),
            sandbox_exec: fake,
        }
    }

    #[test]
    fn a_leaking_sandbox_is_a_problem_naming_what_got_through() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let mut d = doctor_for(&home, &list);
        d.sandbox = Some(fake_sandbox(&home, "canary\trefused\ntcp\tallowed\n"));
        let f = check(&d, &mut std::io::sink());
        let found = f.iter().find(|f| f.check == "sandbox").expect("sandbox");
        assert_eq!(found.level, Level::Problem, "{found:?}");
        assert!(found.detail.contains("tcp"), "{found:?}");
        assert!(
            found.fix.as_deref().is_some_and(|f| f.contains("update")),
            "{found:?}"
        );
    }

    #[test]
    fn a_check_that_could_not_run_says_so_and_offers_the_off_switch_with_its_cost() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let mut d = doctor_for(&home, &list);
        d.sandbox = Some(fake_sandbox(&home, ""));
        let f = check(&d, &mut std::io::sink());
        let found = f.iter().find(|f| f.check == "sandbox").expect("sandbox");
        assert_eq!(found.level, Level::Problem, "{found:?}");
        assert!(
            found.detail.contains("could not run: canary: no answer"),
            "{found:?}"
        );
        let fix = found.fix.as_deref().expect("fix");
        assert!(
            fix.contains("worker_sandbox false") && fix.contains("protection"),
            "{fix}"
        );
    }

    #[test]
    fn the_sandbox_check_is_skipped_in_an_unsafe_home() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let mut d = doctor_for(&home, &list);
        d.sandbox = Some(fake_sandbox(&home, utter_daemon::sandbox::EXPECTED));
        std::fs::set_permissions(
            home.root(),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("chmod");
        let f = check(&d, &mut std::io::sink());
        assert!(
            f.iter().all(|f| f.check != "sandbox"),
            "nothing is written in a home others may change: {f:?}"
        );
        let left: Vec<_> = std::fs::read_dir(home.models_dir())
            .expect("models")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains("sandbox-check"))
            .collect();
        assert!(left.is_empty());
    }

    #[test]
    fn a_changed_model_file_fails_its_checksum() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        // Same size, different bytes, and the record refreshed so only the full hash
        // can tell.
        let path = home.models_dir().join(list[0].file);
        let mut bytes = SPEECH.to_vec();
        bytes[0] ^= 1;
        std::fs::write(&path, &bytes).expect("damage");
        let mut verified = utter_core::verified::load(&utter_core::verified::path(&home));
        let mut record = utter_core::verified::hash_file(&path, |_| {}).expect("hash");
        record.sha256 = list[0].sha256.to_owned();
        verified.set(record);
        utter_core::verified::save(&utter_core::verified::path(&home), &verified).expect("save");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let model = f.iter().find(|f| f.check == "model").expect("model");
        assert_eq!(model.level, Level::Problem, "{f:?}");
        assert!(model.detail.contains("checksum"), "{}", model.detail);
        assert!(
            model
                .fix
                .as_deref()
                .is_some_and(|x| x.contains("utter models download m-small"))
        );
    }

    #[test]
    fn no_model_chosen_names_the_commands() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::remove_file(home.config_file()).expect("no settings");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        assert!(
            f.iter()
                .any(|f| f.check == "settings" && f.detail.contains("defaults apply")),
            "{f:?}"
        );
        let model = f.iter().find(|f| f.check == "model").expect("model");
        assert_eq!(model.level, Level::Problem);
        assert!(
            model
                .fix
                .as_deref()
                .is_some_and(|x| x.contains("utter models use m-small")),
            "{model:?}"
        );
    }

    #[test]
    fn an_open_folder_an_acl_or_a_missing_token_is_a_problem() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::remove_file(home.clients_dir().join("cli.token")).expect("token");
        let status = std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone deny delete"])
            .arg(home.logs_dir())
            .status()
            .expect("chmod");
        assert!(status.success());
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let p = problems(&f);
        assert!(p.contains(&"token") && p.contains(&"access"), "{f:?}");
        let acl = f.iter().find(|f| f.check == "access").expect("access");
        assert!(
            acl.fix
                .as_deref()
                .is_some_and(|x| x.starts_with("chmod -N ")),
            "{acl:?}"
        );

        let parent = home.root().parent().expect("parent");
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o777)).expect("open");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).expect("close");
        let above = f.iter().find(|f| f.check == "parents").expect("parents");
        assert_eq!(above.level, Level::Problem, "{f:?}");
    }

    #[test]
    fn leftover_token_files_are_removed_with_fix() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let tmp = home.clients_dir().join(".app.tmp-0123456789ab");
        std::fs::write(&tmp, "x").expect("leftover");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let left = f
            .iter()
            .find(|f| f.check == "leftovers")
            .expect("leftovers");
        assert_eq!(left.level, Level::Problem);
        assert_eq!(left.fix.as_deref(), Some("utter doctor --fix"));
        assert!(tmp.exists());
        let mut d = doctor_for(&home, &list);
        d.fix = true;
        let f = check(&d, &mut std::io::sink());
        assert!(!tmp.exists());
        assert_eq!(level(&f, "leftovers"), Level::Ok);
    }

    #[test]
    fn a_hand_made_utter_token_is_reported() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        assert_eq!(level(&f, "reserved"), Level::Ok, "{f:?}");
        let planted = home.clients_dir().join("utter.token");
        std::fs::write(&planted, "c".repeat(64)).expect("plant");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let found = f.iter().find(|f| f.check == "reserved").expect("reserved");
        assert_eq!(found.level, Level::Problem, "{f:?}");
        assert_eq!(found.fix.as_deref(), Some("utter clients revoke utter"));
    }

    #[test]
    fn a_home_without_a_clients_folder_has_no_leftovers() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::remove_dir_all(home.clients_dir()).expect("no clients folder");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        assert_eq!(level(&f, "leftovers"), Level::Ok, "{f:?}");
    }

    #[test]
    fn service_states_explain_themselves() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let mut d = doctor_for(&home, &list);
        d.service = ServiceView::Installed {
            login: true,
            current: false,
            loaded: Some(Some(42)),
        };
        let f = check(&d, &mut std::io::sink());
        let svc = f.iter().find(|f| f.check == "service").expect("service");
        assert_eq!(svc.level, Level::Problem);
        assert_eq!(svc.fix.as_deref(), Some("utter restart"));
        assert!(svc.detail.contains("older utter"), "{svc:?}");
        d.service = ServiceView::NotForThisHome;
        let f = check(&d, &mut std::io::sink());
        let run = f.iter().find(|f| f.check == "running").expect("running");
        assert!(
            run.fix
                .as_deref()
                .is_some_and(|x| x.contains("utter daemon")),
            "{run:?}"
        );
        d.service = ServiceView::NotInstalled;
        let f = check(&d, &mut std::io::sink());
        let svc = f.iter().find(|f| f.check == "service").expect("service");
        assert_eq!(svc.level, Level::Note);
        assert_eq!(svc.fix.as_deref(), Some("utter enable"));
        d.service = ServiceView::Installed {
            login: false,
            current: true,
            loaded: Some(Some(7)),
        };
        let f = check(&d, &mut std::io::sink());
        let svc = f.iter().find(|f| f.check == "service").expect("service");
        assert_eq!(svc.level, Level::Note);
        assert!(svc.detail.contains("for this session"), "{svc:?}");
        d.service = ServiceView::NotInstalled;
        std::fs::write(home.logs_dir().join("stderr.log"), "boom\u{1b}[2J\n").expect("stderr");
        let f = check(&d, &mut std::io::sink());
        let err = f.iter().find(|f| f.check == "stderr").expect("stderr");
        assert_eq!(err.level, Level::Note);
        assert!(
            err.detail.contains("boom") && !err.detail.contains('\u{1b}'),
            "{err:?}"
        );
    }

    #[test]
    fn output_lists_fixes_and_fails_on_problems() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let d = doctor_for(&home, &list);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = doctor(
            &d,
            &mut Out {
                out: &mut out,
                err: &mut err,
            },
            false,
        );
        let out = String::from_utf8(out).expect("utf8");
        assert!(r.is_err_and(|e| e.0.contains("1 problem")), "{out}");
        assert!(
            out.contains("PROBLEM") && out.contains("fix: utter start"),
            "{out}"
        );
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let _ = doctor(
            &d,
            &mut Out {
                out: &mut out,
                err: &mut err,
            },
            true,
        );
        let v: serde_json::Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(v["problems"], 1);
        assert!(v["findings"].as_array().is_some_and(|a| a.len() >= 8));
    }

    struct FakeEngine {
        says: &'static str,
        loaded: bool,
        ever_loaded: bool,
    }

    impl utter_engine::Engine for FakeEngine {
        fn load(
            &mut self,
            spec: &utter_core::proto::LoadSpec,
        ) -> Result<utter_core::types::EngineInfo, utter_engine::EngineError> {
            assert!(spec.model_check.is_some(), "loads only the checked file");
            self.loaded = true;
            self.ever_loaded = true;
            Ok(utter_core::types::EngineInfo {
                model_id: spec.model_id.clone(),
                languages: vec!["en".into()],
                supports_hints: false,
                supports_streaming: false,
                backend: None,
            })
        }
        fn transcribe_until(
            &mut self,
            _: &[i16],
            _: &utter_core::types::JobOptions,
            _: &dyn Fn() -> bool,
        ) -> Result<utter_core::types::Transcript, utter_engine::EngineError> {
            Ok(utter_core::types::Transcript {
                raw: self.says.into(),
                lang: "en".into(),
                hints_used: false,
                speech_ms: None,
                incomplete: false,
                gaps: Vec::new(),
            })
        }
        fn live(
            &mut self,
            _: &utter_engine::JobOptions,
            _: &mut dyn utter_engine::LiveIo,
        ) -> Result<utter_engine::LiveEnd, utter_engine::EngineError> {
            unreachable!("doctor never transcribes live")
        }
        fn unload(&mut self) {
            self.loaded = false;
        }
    }

    fn clip() -> utter_daemon::selftest::Clip {
        let mut wav = Vec::new();
        let pcm = vec![0u8; 32_000];
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);
        utter_daemon::selftest::Clip {
            wav: std::sync::Arc::from(wav),
            text: "the quick brown fox".into(),
        }
    }

    /// Output, result, whether the engine was ever loaded, and whether it still is.
    fn run_engine(
        d: &Doctor<'_>,
        says: &'static str,
    ) -> (String, Result<(), CmdError>, bool, bool) {
        let mut engine = FakeEngine {
            says,
            loaded: false,
            ever_loaded: false,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = engine_check(
            d,
            &mut engine,
            &clip(),
            &mut Out {
                out: &mut out,
                err: &mut err,
            },
        );
        (
            String::from_utf8(out).expect("utf8"),
            r,
            engine.ever_loaded,
            engine.loaded,
        )
    }

    #[test]
    fn engine_check_transcribes_the_clip_and_judges_it() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let d = doctor_for(&home, &list);
        let (out, r, _, still_loaded) = run_engine(&d, "The quick brown fox.");
        r.expect("works");
        assert!(
            out.contains("The engine works") && out.contains("0% of words wrong"),
            "{out}"
        );
        assert!(!still_loaded, "the model is unloaded after");
        let (_, r, _, _) = run_engine(&d, "something else entirely");
        assert!(r.is_err_and(|e| e.0.contains("words wrong")));
    }

    #[test]
    fn engine_check_refuses_beside_a_loaded_model_or_critical_pressure() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(
                200,
                &serde_json::json!({"state": "ready", "models": [{"id": "m-small", "loaded": true}]}),
            )
        });
        std::fs::rename(&utter.socket, home.socket()).expect("socket");
        let (_, r, loaded, _) = run_engine(&doctor_for(&home, &list), "x");
        assert!(r.is_err_and(|e| e.0.contains("utter cancel")));
        assert!(!loaded, "nothing loaded");
        std::fs::remove_file(home.socket()).expect("gone");
        let mut d = doctor_for(&home, &list);
        d.pressure = "critical";
        let (_, r, _, _) = run_engine(&d, "x");
        assert!(r.is_err_and(|e| e.0.contains("critical")));
    }

    #[test]
    fn an_unsafe_home_is_reported_and_nothing_is_removed() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let tmp = home.clients_dir().join(".app.tmp-0123456789ab");
        std::fs::write(&tmp, "x").expect("leftover");
        std::fs::set_permissions(home.root(), std::fs::Permissions::from_mode(0o755))
            .expect("open");
        let mut d = doctor_for(&home, &list);
        d.fix = true;
        let f = check(&d, &mut std::io::sink());
        assert_eq!(level(&f, "folder"), Level::Problem, "{f:?}");
        assert!(tmp.exists(), "--fix does nothing in an unsafe home");
        assert!(f.len() > 3, "the other checks still run: {f:?}");
    }

    #[test]
    fn a_damaged_token_file_is_a_problem() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::write(home.clients_dir().join("cli.token"), "x").expect("damage");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let t = f.iter().find(|f| f.check == "token").expect("token");
        assert_eq!(t.level, Level::Problem, "{t:?}");
        assert_eq!(t.fix.as_deref(), Some("utter clients rotate cli"));
    }

    #[test]
    fn broken_settings_say_utter_stops_transcribing() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::write(home.config_file(), "keep_recordings = 99\n").expect("bad");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let s = f.iter().find(|f| f.check == "settings").expect("settings");
        assert!(
            s.fix
                .as_deref()
                .is_some_and(|x| x.contains("refuses transcriptions")),
            "{s:?}"
        );
    }

    #[test]
    fn a_mistake_in_the_word_list_is_named_with_its_line() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let word_list = || {
            check(&doctor_for(&home, &list), &mut std::io::sink())
                .into_iter()
                .find(|f| f.check == "word list")
        };
        assert!(word_list().is_none(), "nothing to say without one");
        std::fs::write(home.words_file(), "secret = \"x\"\n").expect("good");
        let f = word_list().expect("there");
        assert!(
            f.level == Level::Ok && f.detail.ends_with("is valid (1 listed)"),
            "{f:?}"
        );
        std::fs::write(home.words_file(), "secret = \"x\"\nsecret = 3\n").expect("bad");
        let f = word_list().expect("there");
        assert_eq!(f.level, Level::Problem, "{f:?}");
        assert!(f.detail.contains("words.toml: line 2: "), "{f:?}");
        assert!(!format!("{f:?}").contains("secret"), "{f:?}");
    }

    #[test]
    fn an_answering_utter_in_error_or_another_build_is_explained_safely() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(
                200,
                &serde_json::json!({"state": "error", "detail": "bad\u{1b}[2J thing", "version": "0.0.1", "build": "x"}),
            )
        });
        std::fs::rename(&utter.socket, home.socket()).expect("socket");
        let mut d = doctor_for(&home, &list);
        d.service = ServiceView::NotForThisHome;
        let f = check(&d, &mut std::io::sink());
        let r = f.iter().find(|f| f.check == "running").expect("running");
        assert_eq!(r.level, Level::Problem);
        assert!(
            r.detail.contains("bad") && !r.detail.contains('\u{1b}'),
            "{r:?}"
        );
        let b = f.iter().find(|f| f.check == "build").expect("build");
        assert!(
            b.fix.as_deref().is_some_and(|x| !x.contains("restart")),
            "dev home: {b:?}"
        );
    }

    #[test]
    fn the_last_stderr_line_is_read_from_the_end_of_a_big_file() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let mut big = "x".repeat(2 << 20);
        big.push_str("\npanicked at the end\n");
        std::fs::write(home.logs_dir().join("stderr.log"), big).expect("stderr");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let e = f.iter().find(|f| f.check == "stderr").expect("stderr");
        assert!(e.detail.contains("panicked at the end"), "{e:?}");
    }

    #[test]
    fn engine_check_refuses_while_utter_loads_or_cannot_be_asked() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        for body in [
            serde_json::json!({"state": "loading", "models": [{"id": "m-small", "loaded": false}]}),
            serde_json::json!({"state": "starting"}),
            serde_json::json!({"state": "ready", "busy": true, "models": [{"id": "m-small", "loaded": false}]}),
            serde_json::json!({"state": "ready", "busy": false, "queued": 1, "models": [{"id": "m-small", "loaded": false}]}),
        ] {
            let utter = crate::client::tests::fake_utter(move |_| {
                crate::client::tests::json_reply(200, &body)
            });
            std::fs::rename(&utter.socket, home.socket()).expect("socket");
            let (_, r, loaded, _) = run_engine(&doctor_for(&home, &list), "the quick brown fox");
            assert!(r.is_err(), "refused");
            assert!(!loaded, "never loaded");
            std::fs::remove_file(home.socket()).expect("gone");
        }
        // Never unloads by itself: `utter stop` is the advice.
        std::fs::write(
            home.config_file(),
            "model = \"m-small\"\nidle_unload_minutes = 0\n",
        )
        .expect("cfg");
        let utter = crate::client::tests::fake_utter(|_| {
            crate::client::tests::json_reply(
                200,
                &serde_json::json!({"state": "ready", "models": [{"id": "m-small", "loaded": true}]}),
            )
        });
        std::fs::rename(&utter.socket, home.socket()).expect("socket");
        let (_, r, _, _) = run_engine(&doctor_for(&home, &list), "x");
        assert!(r.is_err_and(|e| e.0.contains("utter stop")));
    }

    #[test]
    fn engine_check_refuses_an_unsafe_home() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::set_permissions(home.models_dir(), std::fs::Permissions::from_mode(0o777))
            .expect("open");
        let (_, r, loaded, _) = run_engine(&doctor_for(&home, &list), "the quick brown fox");
        assert!(r.is_err_and(|e| e.0.contains("not private")), "refused");
        assert!(!loaded);
    }

    fn loaded(ms: u64, sandboxed: bool) -> String {
        format!(
            r#"{{"ts":"2026-12-12T10:00:00Z","level":"info","event":"model_loaded","load_ms":{ms},"sandboxed":{sandboxed}}}"#
        )
    }

    #[test]
    fn load_times_are_the_last_five_sandboxed_loads() {
        let mut lines = vec!["not json".to_owned(), loaded(100, false)];
        lines.extend([900, 1000, 1100, 1200, 1300, 1400].map(|ms| loaded(ms, true)));
        assert_eq!(
            sandboxed_load_times(&lines),
            vec![1000, 1100, 1200, 1300, 1400]
        );
    }

    #[test]
    fn a_load_three_times_the_usual_is_slow() {
        assert_eq!(slow_load(&[1000, 1000, 1000, 3100]), Some((3100, 1000)));
        assert_eq!(slow_load(&[1000, 1000, 1000, 2900]), None);
        assert_eq!(slow_load(&[1000, 3100]), None, "too few loads to judge");
    }

    #[test]
    fn doctor_reports_sandboxed_load_times_and_warns_when_slow() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::create_dir_all(home.logs_dir()).expect("logs");
        let log = [1000, 1000, 1000, 1000, 4000]
            .map(|ms| loaded(ms, true))
            .join("\n");
        std::fs::write(home.logs_dir().join("utter.log"), log + "\n").expect("log");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        let load = f
            .iter()
            .find(|f| f.check == "model load")
            .expect("model load");
        assert_eq!(load.level, Level::Note);
        assert!(load.detail.contains("4.0 s"), "{}", load.detail);
        assert!(load.detail.contains("1.0 s"), "{}", load.detail);
    }

    #[test]
    fn doctor_is_quiet_about_normal_load_times() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        std::fs::create_dir_all(home.logs_dir()).expect("logs");
        let log = [1000, 1100, 900].map(|ms| loaded(ms, true)).join("\n");
        std::fs::write(home.logs_dir().join("utter.log"), log + "\n").expect("log");
        let f = check(&doctor_for(&home, &list), &mut std::io::sink());
        assert_eq!(level(&f, "model load"), Level::Ok);
    }

    mod permissions {
        use super::super::*;
        use utter_app::permissions::{Grant, Permissions};

        fn granted(mic: Grant, keys: Grant, post: Grant) -> Permissions {
            Permissions {
                pid: 1,
                build: utter_core::FULL_VERSION.into(),
                microphone: mic,
                input_monitoring: keys,
                post_events: post,
            }
        }
        const ON: Needs = Needs {
            dictation: true,
            typing: true,
            chosen_apps: false,
        };
        fn run(p: Option<&Permissions>, needs: Needs) -> Vec<Finding> {
            let mut f = Findings(Vec::new());
            permission_findings(p, needs, &mut f);
            f.0
        }
        fn level(f: &[Finding], check: &str) -> Level {
            f.iter().find(|x| x.check == check).expect(check).level
        }

        #[test]
        fn all_allowed_is_ok() {
            use Grant::Allowed;
            let f = run(Some(&granted(Allowed, Allowed, Allowed)), ON);
            assert_eq!(f.len(), 3);
            assert!(f.iter().all(|x| x.level == Level::Ok), "{f:?}");
        }

        #[test]
        fn missing_keys_or_typing_is_a_problem_that_mentions_restart() {
            use Grant::*;
            let f = run(Some(&granted(Allowed, Denied, Denied)), ON);
            assert_eq!(level(&f, "keys"), Level::Problem);
            assert_eq!(level(&f, "typing"), Level::Problem);
            for check in ["keys", "typing"] {
                let x = f.iter().find(|x| x.check == check).expect(check);
                assert!(
                    x.detail.contains("or allowed but utter not restarted"),
                    "{x:?}"
                );
                let fix = x.fix.as_deref().expect("fix");
                assert!(
                    fix.contains("x-apple.systempreferences:") && fix.contains("utter restart"),
                    "{fix}"
                );
            }
            let typing = f.iter().find(|x| x.check == "typing").expect("typing");
            assert!(typing.detail.contains("full control"), "L8: {typing:?}");
            let fix = typing.fix.as_deref().expect("fix");
            assert!(
                fix.contains("dictate once"),
                "not listed before macOS asks: {fix}"
            );
        }

        #[test]
        fn on_macos_27_3_pasting_is_optional_and_explained_with_its_new_name() {
            use Grant::*;
            let needs = Needs {
                chosen_apps: true,
                ..ON
            };
            let f = run(Some(&granted(Allowed, Allowed, Denied)), needs);
            let x = f.iter().find(|x| x.check == "typing").expect("typing");
            assert_eq!(x.level, Level::Note, "utter copies the text instead");
            let fix = x.fix.as_deref().expect("fix");
            assert!(
                fix.contains("Choose Apps") && fix.contains("Recently Requested"),
                "{fix}"
            );
            assert!(!format!("{x:?}").contains("Accessibility ("), "{x:?}");
        }

        #[test]
        fn a_microphone_not_asked_yet_is_a_note() {
            use Grant::*;
            let f = run(Some(&granted(NotAsked, Allowed, Allowed)), ON);
            assert_eq!(level(&f, "microphone"), Level::Note);
            let f = run(Some(&granted(Denied, Allowed, Allowed)), ON);
            assert_eq!(level(&f, "microphone"), Level::Problem);
        }

        #[test]
        fn clipboard_output_does_not_need_typing() {
            use Grant::*;
            let f = run(
                Some(&granted(Allowed, Allowed, Denied)),
                Needs {
                    typing: false,
                    ..ON
                },
            );
            assert_eq!(level(&f, "typing"), Level::Note);
        }

        #[test]
        fn dictation_off_makes_everything_a_note() {
            use Grant::*;
            let f = run(
                Some(&granted(Denied, Denied, Denied)),
                Needs {
                    dictation: false,
                    ..ON
                },
            );
            assert!(f.iter().all(|x| x.level != Level::Problem), "{f:?}");
        }

        #[test]
        fn only_the_answering_daemon_holding_the_lock_is_trusted() {
            use Grant::Allowed;
            let dir = tempfile::tempdir().expect("dir");
            let home = UtterHome::at(dir.path().join("h"));
            home.ensure().expect("home");
            std::fs::write(home.lock_file(), "4242\n").expect("lock");
            let mut p = granted(Allowed, Allowed, Allowed);
            p.pid = 4242;
            utter_app::permissions::write(&home.state_dir(), &p).expect("write");
            assert_eq!(trusted_permissions(&home, true), Some(p.clone()));
            assert_eq!(trusted_permissions(&home, false), None, "not answering");
            std::fs::write(home.lock_file(), "4243\n").expect("lock");
            assert_eq!(trusted_permissions(&home, true), None, "another daemon");
            std::fs::write(home.lock_file(), "4242\n").expect("lock");
            p.build = "0.0.0+other".into();
            utter_app::permissions::write(&home.state_dir(), &p).expect("write");
            assert_eq!(trusted_permissions(&home, true), None, "another build");
        }

        #[test]
        fn unknown_is_one_note() {
            let f = run(None, ON);
            assert_eq!(f.len(), 1);
            assert_eq!(f[0].level, Level::Note);
            assert_eq!(f[0].check, "dictation");
        }
    }
}
