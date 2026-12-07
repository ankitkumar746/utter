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
    match home.check() {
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
    token(home, d.fix, &mut f);
    model(d, config.as_ref(), progress, &mut f);
    running(d, &mut f);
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
    let with_acl: Vec<_> = folders
        .iter()
        .filter(|p| p.exists() && has_acl(p))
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
fn has_acl(path: &Path) -> bool {
    std::process::Command::new("/bin/ls")
        .arg("-lde")
        .arg(path)
        .env_clear()
        .output()
        .is_ok_and(|o| {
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
                    "fix {} by hand; utter keeps its last good settings meanwhile",
                    path.display()
                ),
            );
            None
        }
    }
}

fn token(home: &UtterHome, fix: bool, f: &mut Findings) {
    if home.clients_dir().join("cli.token").exists() {
        f.ok("token", "the utter command has its client token".into());
    } else {
        f.problem(
            "token",
            "the utter command has no client token, so `utter status` shows little".into(),
            "utter clients add cli",
        );
    }
    let store = utter_core::clients::ClientStore::new(home);
    if !home.clients_dir().exists() {
        f.ok("leftovers", "no leftover token files".into());
        return;
    }
    match store.leftovers() {
        Ok(left) if left.is_empty() => f.ok("leftovers", "no leftover token files".into()),
        Ok(left) if fix => {
            let failed: Vec<_> = left
                .iter()
                .filter(|p| std::fs::remove_file(p).is_err())
                .collect();
            if failed.is_empty() {
                f.ok(
                    "leftovers",
                    format!("removed {} leftover temporary token files", left.len()),
                );
            } else {
                f.problem_no_fix(
                    "leftovers",
                    format!("could not remove {}", failed[0].display()),
                );
            }
        }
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
        entry.size.div_ceil(1 << 20)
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

fn running(d: &Doctor<'_>, f: &mut Findings) {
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
            return;
        }
        Err(crate::client::ClientError::NotRunning) => {
            f.problem("running", "utter is not running".into(), start);
            return;
        }
        Err(e) => {
            f.problem("running", format!("utter does not answer: {e}"), start);
            return;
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
        f.note(
            "build",
            "the running utter is another build than this command".into(),
            Some("utter restart".into()),
        );
    }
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
            "the login service is not installed, so utter does not start at login".into(),
            Some("utter start".into()),
        ),
        ServiceView::Installed { current: false, .. } => f.problem(
            "service",
            "the login service runs another utter program, or another folder".into(),
            "utter restart",
        ),
        ServiceView::Installed { loaded, .. } => f.ok(
            "service",
            match loaded {
                Some(Some(pid)) => format!("the login service runs utter (process {pid})"),
                Some(None) => "the login service is installed; utter is not running".into(),
                None => "the login service is installed; it starts utter at login".into(),
            },
        ),
    }
    let stderr = d.home.logs_dir().join("stderr.log");
    if let Ok(bytes) = utter_core::statefile::read_capped(&stderr, 1 << 20)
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

/// `utter doctor`: prints the findings; fails when there is a problem.
pub fn doctor(d: &Doctor<'_>, io: &mut Out<'_>, json: bool) -> Result<(), CmdError> {
    let findings = check(d, io.err);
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
        for f in &findings {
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
    let health = crate::client::Client::with_token(d.home.socket(), None)
        .get("/v1/health", crate::client::QUICK)
        .map(|r| r.body)
        .unwrap_or_default();
    if health["models"][0]["loaded"] == true {
        return Err(CmdError(
            "the running utter has its model loaded, and two at once may not fit in memory; `utter cancel` unloads it (it loads again on the next request), then run this again".into(),
        ));
    }
    if d.pressure == "critical" {
        return Err(CmdError(
            "macOS memory pressure is critical; close some apps, then run this again".into(),
        ));
    }
    let config = utter_core::config::load_config(&d.home.config_file())
        .map_err(|e| CmdError(format!("the settings file has a problem: {}", e.detail())))?;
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
                current: true,
                loaded: Some(None),
            },
            pressure: "normal",
            fix: false,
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
            current: false,
            loaded: Some(Some(42)),
        };
        let f = check(&d, &mut std::io::sink());
        let svc = f.iter().find(|f| f.check == "service").expect("service");
        assert_eq!(svc.level, Level::Problem);
        assert_eq!(svc.fix.as_deref(), Some("utter restart"));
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
        assert_eq!(svc.fix.as_deref(), Some("utter start"));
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
    }

    impl utter_engine::Engine for FakeEngine {
        fn load(
            &mut self,
            spec: &utter_core::proto::LoadSpec,
        ) -> Result<utter_core::types::EngineInfo, utter_engine::EngineError> {
            assert!(spec.model_check.is_some(), "loads only the checked file");
            self.loaded = true;
            Ok(utter_core::types::EngineInfo {
                model_id: spec.model_id.clone(),
                languages: vec!["en".into()],
                supports_hints: false,
                supports_streaming: false,
            })
        }
        fn transcribe(
            &mut self,
            _: &[i16],
            _: &utter_core::types::JobOptions,
        ) -> Result<utter_core::types::Transcript, utter_engine::EngineError> {
            Ok(utter_core::types::Transcript {
                raw: self.says.into(),
                lang: "en".into(),
                hints_used: false,
                speech_ms: None,
                incomplete: false,
            })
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

    fn run_engine(d: &Doctor<'_>, says: &'static str) -> (String, Result<(), CmdError>, bool) {
        let mut engine = FakeEngine {
            says,
            loaded: false,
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
        (String::from_utf8(out).expect("utf8"), r, engine.loaded)
    }

    #[test]
    fn engine_check_transcribes_the_clip_and_judges_it() {
        let (_d, home) = home();
        let list = test_list();
        set_up(&home, &list);
        let d = doctor_for(&home, &list);
        let (out, r, still_loaded) = run_engine(&d, "The quick brown fox.");
        r.expect("works");
        assert!(
            out.contains("The engine works") && out.contains("0% of words wrong"),
            "{out}"
        );
        assert!(!still_loaded, "the model is unloaded after");
        let (_, r, _) = run_engine(&d, "something else entirely");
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
        let (_, r, loaded) = run_engine(&doctor_for(&home, &list), "x");
        assert!(r.is_err_and(|e| e.0.contains("utter cancel")));
        assert!(!loaded, "nothing loaded");
        std::fs::remove_file(home.socket()).expect("gone");
        let mut d = doctor_for(&home, &list);
        d.pressure = "critical";
        let (_, r, _) = run_engine(&d, "x");
        assert!(r.is_err_and(|e| e.0.contains("critical")));
    }
}
