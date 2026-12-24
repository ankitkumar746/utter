//! `utter setup [--yes]`: the first-run guide. Checks the Mac, creates utter's folders and
//! the `cli` client token, offers the default model's download (adopting a correct file
//! already on disk) and `models use`, then makes utter start at login (`utter enable`). Asks yes or no
//! for each step; `--yes` answers yes, but never accepts a model licence (security review
//! m12): that needs the person at a terminal.

use utter_core::models::Kind;

use crate::cmd::{CmdError, Out};
use crate::models_cmd::Ctx;

/// What setup needs to know about this Mac.
#[derive(Debug, Clone, Copy)]
pub struct Mac {
    /// Apple Silicon (the engine needs Metal on it).
    pub apple_silicon: bool,
    /// Installed memory in GB.
    pub memory_gb: u64,
    /// Free space where utter's folder is, in MB.
    pub free_mb: u64,
}

/// Makes utter start at login and starts it (`utter enable`), or `None` when this home cannot
/// have one (a non-default `UTTER_HOME`).
pub type Start<'a> = Option<&'a mut dyn FnMut(&mut Out<'_>) -> Result<(), CmdError>>;

/// `utter setup`.
pub fn setup(
    ctx: &mut Ctx<'_>,
    yes: bool,
    mac: &Mac,
    start: Start<'_>,
    permits: Option<&mut Permits<'_>>,
) -> Result<(), CmdError> {
    if !yes && !ctx.interactive {
        return Err(CmdError(
            "utter setup asks a few questions; run it in a terminal, or add --yes".into(),
        ));
    }
    if !mac.apple_silicon {
        return Err(CmdError(
            "utter needs a Mac with Apple Silicon (M1 or later): its speech engine runs on the Mac's graphics processor".into(),
        ));
    }
    writeln!(
        ctx.out,
        "This Mac: Apple Silicon, {} GB memory, {} GB free.",
        mac.memory_gb,
        mac.free_mb / 1024
    )?;
    if mac.memory_gb < 8 {
        writeln!(
            ctx.out,
            "Note: utter is made for 8 GB or more; with less, close other apps while it works."
        )?;
    }

    ctx.home.ensure()?;
    writeln!(
        ctx.out,
        "Folder: {} (private to you).",
        ctx.home.root().display()
    )?;
    let store = utter_core::clients::ClientStore::new(ctx.home);
    let cli: utter_core::clients::ClientName = "cli".parse().map_err(|_| CmdError("cli".into()))?;
    if store.read(&cli).is_some() {
        writeln!(
            ctx.out,
            "Client token for the utter command: already there."
        )?;
    } else if ctx.home.clients_dir().join("cli.token").exists() {
        store
            .rotate(&cli)
            .map_err(|e| CmdError(format!("cannot replace the utter command's token: {e}")))?;
        writeln!(
            ctx.out,
            "Client token for the utter command: replaced (the old file was damaged or not private)."
        )?;
    } else {
        store
            .add(&cli)
            .map_err(|e| CmdError(format!("cannot create the utter command's token: {e}")))?;
        writeln!(ctx.out, "Client token for the utter command: created.")?;
    }

    let chosen = utter_core::config::load_config(&ctx.home.config_file())
        .map_err(|e| {
            CmdError(format!(
                "{} has a problem: {}; fix it by hand, then run `utter setup` again",
                ctx.home.config_file().display(),
                e.detail()
            ))
        })?
        .model
        .map(|m| m.as_str().to_owned());
    let mut left: Vec<String> = Vec::new();
    model_steps(ctx, yes, chosen.as_deref(), &mut left)?;

    // Before starting utter, so the utter that starts has them all.
    let mut ready = false;
    let mut copies = false;
    let mut restart_after = None;
    if start.is_some()
        && let Some(p) = permits
    {
        let steps = permission_steps(ctx, p, &mut left)?;
        ready = steps.ready;
        copies = steps.grants.as_ref().is_some_and(|g| !allowed(g)[2]);
        // A running utter sees grants as they were when it started.
        let stale = match (&steps.grants, &p.running) {
            (Some(fresh), Some(seen)) => allowed(fresh) != allowed(seen),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if stale {
            restart_after = p.restart.take();
        }
    }
    match start {
        None => writeln!(
            ctx.out,
            "Login service: skipped, because UTTER_HOME is not the default (run `utter daemon` in a terminal). Dictation needs the default home."
        )?,
        Some(start) => {
            if ask(ctx, "Start utter now, and at every login?", yes)? {
                writeln!(
                    ctx.out,
                    "macOS may show a \"Background Activity\" notice for utter: that is this step."
                )?;
                start(&mut Out {
                    out: &mut *ctx.out,
                    err: &mut *ctx.err,
                })?;
            } else {
                writeln!(ctx.out, "Skipped. Later: utter enable")?;
                left.push("utter enable".into());
                ready = false;
            }
        }
    }
    if let Some(restart) = restart_after {
        if ask(
            ctx,
            "utter was already running: restart it so it can use them?",
            yes,
        )? {
            if let Err(CmdError(why)) = restart(&mut Out {
                out: &mut *ctx.out,
                err: &mut *ctx.err,
            }) {
                writeln!(ctx.err, "utter: could not restart utter ({why})")?;
                left.push("utter restart".into());
            }
        } else {
            left.push("utter restart".into());
        }
    }
    if left.is_empty() {
        let try_it = if ready {
            let then = if copies { " Then press ⌘V." } else { "" };
            format!(" Try it: {}{then}", how_to(ctx.home).0)
        } else {
            String::new()
        };
        writeln!(
            ctx.out,
            "Setup done.{try_it} `utter status` shows utter's state; `utter doctor` checks everything."
        )?;
    } else {
        writeln!(ctx.out, "Still to do: {}", left.join("; "))?;
    }
    Ok(())
}

/// How to dictate with the settings now: an invitation, and the same as a description.
fn how_to(home: &utter_core::paths::UtterHome) -> (String, String) {
    use utter_core::config::{Config, DictationMode, load_config};
    let c = load_config(&home.config_file()).unwrap_or_else(|_| Config::default());
    let key = c.dictation_key.name();
    match c.dictation_mode {
        DictationMode::Hold => (
            format!("hold {key} in any text field and speak."),
            format!("hold {key}, speak, release"),
        ),
        DictationMode::Tap => (
            format!("tap {key} in any text field, speak, and tap it again."),
            format!("tap {key}, speak, tap it again"),
        ),
    }
}

/// One of dictation's macOS permissions, in the order setup asks for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Perm {
    /// Seeing the trigger key.
    InputMonitoring,
    /// Recording.
    Microphone,
    /// Pressing ⌘V.
    Accessibility,
}

/// utter.app, opened just to ask macOS or to look (a fresh process each time: macOS
/// tells a running app about some grants only when it starts again).
pub trait PermissionHelper {
    /// Has utter.app ask macOS (its window, or the Settings page where macOS shows no
    /// window); returns at once.
    fn request(&mut self, p: Perm);
    /// The three grants as a fresh utter.app sees them; `None` if it could not tell.
    fn check(&mut self) -> Option<utter_app::permissions::Permissions>;
}

/// What the permission step may use.
pub struct Permits<'a> {
    /// `None` where no one sees the Mac's screen (SSH, `--yes`).
    pub helper: Option<&'a mut dyn PermissionHelper>,
    /// The `dictation` setting.
    pub dictation: bool,
    /// macOS 27.3 and later: pasting is allowed app by app ("Choose Apps"), and macOS
    /// shows no window for it or for Input Monitoring, only their Settings pages.
    pub chosen_apps: bool,
    /// `utter restart`, when utter was already running before setup (it sees new
    /// grants only after a restart); `None` otherwise.
    pub restart: Start<'a>,
    /// The running utter's grants (its `permissions.json`, trusted), when it runs.
    pub running: Option<utter_app::permissions::Permissions>,
}

/// What the permission step found.
pub struct Steps {
    /// Dictation works once utter starts with these (on macOS 27.3 also without pasting:
    /// utter then copies the text).
    pub ready: bool,
    /// The last fresh check.
    pub grants: Option<utter_app::permissions::Permissions>,
}

/// The three grants as allowed or not (pid and build left out).
fn allowed(p: &utter_app::permissions::Permissions) -> [bool; 3] {
    use utter_app::permissions::Grant::Allowed;
    [
        p.microphone == Allowed,
        p.input_monitoring == Allowed,
        p.post_events == Allowed,
    ]
}

/// What to do on the Settings page setup has just opened (macOS 27.3; the words on the
/// page are macOS's own). Asking puts utter under "Recently Requested".
fn settings_steps(which: Perm) -> &'static str {
    match which {
        Perm::Accessibility => {
            "\
    System Settings opens on \"System & App Protection Override\" (in Privacy & Security).
      1. Click + and pick utter under Recently Requested (not there? Choose App…, then
         utter in Applications).
      2. Click Choose Apps. You do not need Override System Protections.
      3. Add the apps you dictate into, and set each one to Always.
    Then press Enter here. "
        }
        _ => {
            "\
    System Settings opens on \"Input Monitoring\" (in Privacy & Security).
      Find utter in the list and switch utter on. macOS asks for your Mac password.
      Not there? Click + and pick utter in Applications.
    Then press Enter here. "
        }
    }
}

/// How often setup asks for one permission before it goes on without it.
const MAX_TRIES: u32 = 3;

/// Gets dictation's three permissions before utter starts, so the utter that starts
/// has them all (user, 2026-12-12: one-time setup, no restart afterwards). What is not
/// allowed goes to `left`.
pub fn permission_steps(
    ctx: &mut Ctx<'_>,
    g: &mut Permits<'_>,
    left: &mut Vec<String>,
) -> Result<Steps, CmdError> {
    use utter_app::menu::Pane;
    use utter_app::permissions::{Grant, Permissions};
    if !g.dictation {
        writeln!(
            ctx.out,
            "Dictation is off (`utter config set dictation true` turns it on)."
        )?;
        return Ok(Steps {
            ready: false,
            grants: None,
        });
    }
    writeln!(
        ctx.out,
        "Dictation: {}; {}",
        how_to(ctx.home).1,
        if g.chosen_apps {
            "your words go where your cursor is, or on the clipboard. macOS needs two permissions for it; a third one, for pasting, is optional."
        } else {
            "the text is typed where your cursor is. macOS needs three permissions for it."
        }
    )?;
    let Some(helper) = g.helper.as_mut() else {
        writeln!(
            ctx.out,
            "macOS asks for them on the Mac's own screen: run `utter setup` there (not over SSH or with --yes)."
        )?;
        left.push("utter setup at the Mac, for dictation's permissions".into());
        return Ok(Steps {
            ready: false,
            grants: None,
        });
    };
    let grant = |p: &Permissions, which: Perm| match which {
        Perm::InputMonitoring => p.input_monitoring,
        Perm::Microphone => p.microphone,
        Perm::Accessibility => p.post_events,
    };
    let Some(mut now) = helper.check() else {
        writeln!(
            ctx.out,
            "utter could not check its permissions; after setup, `utter doctor` shows them."
        )?;
        left.push("check dictation's permissions with `utter doctor`".into());
        return Ok(Steps {
            ready: false,
            grants: None,
        });
    };
    for which in [Perm::InputMonitoring, Perm::Microphone, Perm::Accessibility] {
        let (name, what, pane) = match which {
            Perm::InputMonitoring => (
                "Input Monitoring",
                "to notice the trigger key",
                Pane::InputMonitoring,
            ),
            Perm::Microphone => (
                "Microphone",
                "to record while you dictate",
                Pane::Microphone,
            ),
            Perm::Accessibility if g.chosen_apps => (
                "Paste for you",
                "optional: utter presses ⌘V where your cursor is; without it utter copies your words and you press ⌘V",
                Pane::Accessibility,
            ),
            Perm::Accessibility => (
                "Accessibility",
                "to press ⌘V; it is full control of the user interface",
                Pane::Accessibility,
            ),
        };
        if grant(&now, which) == Grant::Allowed {
            writeln!(ctx.out, "  ✓ {name}: already allowed.")?;
            continue;
        }
        if which == Perm::Microphone && matches!(now.microphone, Grant::Denied | Grant::Restricted)
        {
            // macOS asks only once; after "Don't Allow" only Settings can change it.
            writeln!(
                ctx.out,
                "  ✗ {name} ({what}): refused earlier; run `open \"{}\"` and switch utter on.",
                pane.url()
            )?;
            left.push(format!("allow {name} for utter"));
            continue;
        }
        writeln!(ctx.out, "  - {name} ({what}).")?;
        let mut allowed = false;
        let mut tries = 0;
        let mut checked = true;
        let mut question = if g.chosen_apps && which != Perm::Microphone {
            format!("Open System Settings for {name} now?")
        } else {
            format!("Ask macOS for {name} now?")
        };
        while tries < MAX_TRIES && ask(ctx, &question, false)? {
            tries += 1;
            helper.request(which);
            if which == Perm::Microphone {
                write!(
                    ctx.err,
                    "macOS shows a window: click Allow, then press Enter here. "
                )?;
            } else if g.chosen_apps {
                write!(ctx.err, "{}", settings_steps(which))?;
            } else {
                // macOS shows its window only the first time it is asked for utter.
                write!(
                    ctx.err,
                    "If macOS shows a window, open System Settings from it; if not, run `open \"{}\"`. Switch utter on, then press Enter here. ",
                    pane.url()
                )?;
            }
            ctx.err.flush()?;
            let mut line = String::new();
            ctx.input.read_line(&mut line)?;
            match helper.check() {
                Some(p) => now = p,
                None => {
                    checked = false;
                    break;
                }
            }
            if grant(&now, which) == Grant::Allowed {
                writeln!(ctx.out, "  ✓ {name}: allowed.")?;
                allowed = true;
                break;
            }
            question = format!("Still off. Try again ({} of {MAX_TRIES})?", tries + 1);
        }
        let optional = g.chosen_apps && which == Perm::Accessibility;
        if !checked {
            writeln!(
                ctx.out,
                "    utter could not check {name}; after setup, `utter doctor` shows it."
            )?;
            left.push(format!("check {name} with `utter doctor`"));
        } else if !allowed && tries == MAX_TRIES {
            writeln!(
                ctx.out,
                "    Tried {MAX_TRIES} times, and {name} is still off. To try again: `utter setup`."
            )?;
            if optional {
                writeln!(
                    ctx.out,
                    "    Until then utter copies your words, and you press ⌘V."
                )?;
            } else {
                left.push(format!("allow {name} for utter"));
            }
        } else if !allowed && optional {
            writeln!(
                ctx.out,
                "    Skipped: utter copies your words, and you press ⌘V. To set it up later: `utter setup`."
            )?;
        } else if !allowed {
            writeln!(
                ctx.out,
                "    Skipped. Later: `open \"{}\"`, switch utter on, then `utter restart`.",
                pane.url()
            )?;
            left.push(format!("allow {name} for utter"));
        }
    }
    let [mic, keys, paste] = allowed(&now);
    let ready = mic && keys && (paste || g.chosen_apps);
    Ok(Steps {
        ready,
        grants: Some(now),
    })
}

/// The model steps: download (or adopt) the chosen model, or the default one, then make
/// it the active model. What is not done goes to `left`.
fn model_steps(
    ctx: &mut Ctx<'_>,
    yes: bool,
    chosen: Option<&str>,
    left: &mut Vec<String>,
) -> Result<(), CmdError> {
    let default = ctx
        .list
        .iter()
        .find(|e| e.kind == Kind::Speech)
        .ok_or_else(|| CmdError("this utter lists no speech model".into()))?;
    let entry = match chosen {
        None => default,
        Some(id) => match ctx.list.iter().find(|e| e.id == id) {
            Some(e) => e,
            None => {
                writeln!(
                    ctx.out,
                    "Model in use: {}, which this utter does not know; see `utter models list`.",
                    crate::cmd::printable(id)
                )?;
                left.push("utter models list".into());
                return Ok(());
            }
        },
    };
    let id = entry.id;
    let ready = |ctx: &Ctx<'_>| utter_core::download::is_verified(ctx.home, entry);
    if ready(ctx) {
        writeln!(ctx.out, "Model {id}: already downloaded and checked.")?;
    } else {
        let accepted = utter_core::licences::load(&utter_core::licences::path(ctx.home));
        let licence_ok = ctx
            .list
            .iter()
            .filter(|e| e.id == id || e.kind == Kind::SilenceDetector)
            .all(|e| accepted.has(e.id));
        if !licence_ok && !ctx.interactive {
            writeln!(
                ctx.out,
                "Model {id}: not downloaded. Its licence must be accepted by you, at a terminal: run `utter models download {id}`, then `utter setup` again."
            )?;
        } else if ask(
            ctx,
            &format!("Download {id} ({} MB)?", crate::models_cmd::mb(entry.size)),
            yes,
        )? {
            // The licence is asked here, at the terminal, whatever `--yes` says (m12).
            if let Err(e) = crate::models_cmd::download(ctx, Some(id), false) {
                writeln!(ctx.out, "Model {id}: not downloaded ({}).", e.0)?;
            }
        } else {
            writeln!(ctx.out, "Skipped.")?;
        }
        if !ready(ctx) {
            left.push(format!("utter models download {id}"));
        }
    }
    if chosen.is_some() {
        writeln!(ctx.out, "Model in use: {id}.")?;
    } else if ready(ctx) {
        if ask(ctx, &format!("Use {id} for transcription?"), yes)? {
            crate::models_cmd::use_model(ctx, id)?;
        } else {
            writeln!(ctx.out, "Skipped.")?;
            left.push(format!("utter models use {id}"));
        }
    } else {
        left.push(format!("utter models use {id}"));
    }
    Ok(())
}

/// Asks a yes-or-no question whose answer defaults to yes; `--yes` answers it.
fn ask(ctx: &mut Ctx<'_>, question: &str, yes: bool) -> Result<bool, CmdError> {
    if yes {
        writeln!(ctx.err, "{question} yes (--yes)")?;
        return Ok(true);
    }
    write!(ctx.err, "{question} [Y/n] ")?;
    ctx.err.flush()?;
    let mut answer = String::new();
    // End of input (Ctrl-D) is no: only an empty line takes the default.
    if ctx.input.read_line(&mut answer)? == 0 {
        writeln!(ctx.err)?;
        return Ok(false);
    }
    Ok(matches!(answer.trim(), "" | "y" | "Y" | "yes" | "Yes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models_cmd::tests::{SPEECH, server, test_list};
    use utter_core::paths::UtterHome;

    const MAC: Mac = Mac {
        apple_silicon: true,
        memory_gb: 8,
        free_mb: 50_000,
    };

    struct Run {
        out: String,
        err: String,
        result: Result<(), CmdError>,
        started: usize,
    }

    fn run(
        home: &UtterHome,
        answers: &str,
        interactive: bool,
        yes: bool,
        mac: Mac,
        service: bool,
    ) -> Run {
        let list = test_list();
        let base = server();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input = std::io::Cursor::new(answers.as_bytes().to_vec());
        let mut started = 0;
        let mut start = |io: &mut Out<'_>| -> Result<(), CmdError> {
            started += 1;
            writeln!(io.out, "utter is running")?;
            Ok(())
        };
        let result = {
            let mut ctx = Ctx {
                home,
                list: &list,
                out: &mut out,
                err: &mut err,
                input: &mut input,
                interactive,
                base: Some(base),
                engine: "e",
            };
            let start: Start<'_> = if service { Some(&mut start) } else { None };
            setup(&mut ctx, yes, &mac, start, None)
        };
        Run {
            out: String::from_utf8(out).expect("utf8"),
            err: String::from_utf8(err).expect("utf8"),
            result,
            started,
        }
    }

    fn home() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        (dir, home)
    }

    fn chosen(home: &UtterHome) -> Option<String> {
        utter_core::config::load_config(&home.config_file())
            .expect("config")
            .model
            .map(|m| m.as_str().to_owned())
    }

    #[test]
    fn the_instructions_follow_the_trigger_key_and_mode() {
        let (_d, home) = home();
        assert_eq!(how_to(&home).1, "hold Right Option, speak, release");
        home.ensure().expect("home");
        std::fs::write(
            home.config_file(),
            "dictation_key = \"fn\"\ndictation_mode = \"tap\"\n",
        )
        .expect("write");
        assert_eq!(
            how_to(&home).0,
            "tap Fn in any text field, speak, and tap it again."
        );
    }

    #[test]
    fn a_fresh_mac_is_set_up_step_by_step() {
        let (_d, home) = home();
        // Download? yes. Licence? y. Use it? yes (empty = yes). Start? yes.
        let r = run(&home, "\ny\n\n\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(home.clients_dir().join("cli.token").exists());
        assert_eq!(chosen(&home).as_deref(), Some("m-small"));
        assert_eq!(r.started, 1);
        assert!(r.err.contains("Download m-small"), "{}", r.err);
        assert!(
            r.err.contains("[Y/n]") && r.err.contains("[y/N]"),
            "{}",
            r.err
        );
        assert!(r.out.contains("Background Activity"), "{}", r.out);
        // Again: everything is in place; nothing asked but the start.
        let r = run(&home, "\n", true, false, MAC, true);
        r.result.expect("again");
        assert!(r.out.contains("already"), "{}", r.out);
        assert!(!r.err.contains("Download"), "{}", r.err);
        assert!(r.out.contains("Setup done."), "{}", r.out);
    }

    #[test]
    fn no_answers_skip_steps_and_say_how_to_do_them_later() {
        let (_d, home) = home();
        let r = run(&home, "n\nn\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(
            home.clients_dir().join("cli.token").exists(),
            "folders and token always"
        );
        assert_eq!(chosen(&home), None);
        assert_eq!(r.started, 0);
        assert!(r.out.contains("utter models download m-small"), "{}", r.out);
        assert!(r.out.contains("utter enable"), "{}", r.out);
        assert!(
            r.out.contains(
                "Still to do: utter models download m-small; utter models use m-small; utter enable"
            ),
            "{}",
            r.out
        );
    }

    #[test]
    fn yes_without_a_terminal_never_accepts_a_licence() {
        let (_d, home) = home();
        let r = run(&home, "", false, true, MAC, true);
        r.result.expect("setup");
        assert!(
            !home.models_dir().join("m-small.gguf").exists(),
            "nothing downloaded"
        );
        assert!(!utter_core::licences::load(&utter_core::licences::path(&home)).has("m-small"));
        assert!(r.out.contains("utter models download m-small"), "{}", r.out);
        assert_eq!(r.started, 1, "the other steps still run");
    }

    #[test]
    fn a_model_already_on_disk_is_adopted_once_its_licence_is_accepted() {
        let (_d, home) = home();
        home.ensure().expect("home");
        std::fs::write(home.models_dir().join("m-small.gguf"), SPEECH).expect("model");
        let mut accepted = utter_core::licences::Accepted::default();
        accepted.add("m-small");
        accepted.add("vad");
        utter_core::licences::save(&utter_core::licences::path(&home), &accepted).expect("lic");
        let r = run(&home, "", false, true, MAC, false);
        r.result.expect("setup");
        assert!(r.out.contains("found on disk"), "{}", r.out);
        assert_eq!(chosen(&home).as_deref(), Some("m-small"));
        assert!(
            r.out.contains("UTTER_HOME"),
            "no service for this home: {}",
            r.out
        );
    }

    #[test]
    fn without_a_terminal_it_needs_yes_and_an_intel_mac_is_refused() {
        let (_d, home) = home();
        let r = run(&home, "", false, false, MAC, true);
        assert!(r.result.is_err_and(|e| e.0.contains("--yes")));
        assert!(!home.root().exists(), "nothing done");
        let intel = Mac {
            apple_silicon: false,
            ..MAC
        };
        let r = run(&home, "", true, false, intel, true);
        assert!(r.result.is_err_and(|e| e.0.contains("Apple Silicon")));
    }

    #[test]
    fn a_choice_already_made_is_kept() {
        let (_d, home) = home();
        home.ensure().expect("home");
        std::fs::write(home.config_file(), "model = \"m-other\"\n").expect("cfg");
        let r = run(&home, "\ny\n\n", true, false, MAC, true);
        r.result.expect("setup");
        assert_eq!(chosen(&home).as_deref(), Some("m-other"), "not replaced");
        assert!(r.out.contains("m-other"), "{}", r.out);
    }

    #[test]
    fn yes_at_a_terminal_still_asks_for_the_licence_and_a_no_is_respected() {
        let (_d, home) = home();
        // --yes answers the steps; the licence question gets "n".
        let r = run(&home, "n\n", true, true, MAC, true);
        r.result.expect("setup goes on");
        assert!(r.err.contains("[y/N]"), "the licence is asked: {}", r.err);
        assert!(!home.models_dir().join("m-small.gguf").exists());
        assert!(!utter_core::licences::load(&utter_core::licences::path(&home)).has("m-small"));
        assert_eq!(r.started, 1, "later steps still offered");
        assert!(
            r.out
                .contains("Still to do: utter models download m-small; utter models use m-small"),
            "{}",
            r.out
        );
    }

    #[test]
    fn end_of_input_is_no() {
        let (_d, home) = home();
        let r = run(&home, "", true, false, MAC, true);
        r.result.expect("setup");
        assert_eq!(r.started, 0, "Ctrl-D does not install the login service");
    }

    #[test]
    fn a_damaged_cli_token_is_replaced() {
        let (_d, home) = home();
        home.ensure().expect("home");
        std::fs::write(home.clients_dir().join("cli.token"), "x").expect("damage");
        let r = run(&home, "n\nn\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(r.out.contains("replaced"), "{}", r.out);
        utter_core::clients::ClientStore::new(&home)
            .read(&"cli".parse().expect("name"))
            .expect("a working token");
    }

    #[test]
    fn a_chosen_model_this_utter_does_not_know_is_not_hidden() {
        let (_d, home) = home();
        home.ensure().expect("home");
        std::fs::write(home.config_file(), "model = \"gone\"\n").expect("cfg");
        let r = run(&home, "n\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(
            r.out.contains("gone") && r.out.contains("utter models list"),
            "{}",
            r.out
        );
        assert!(!r.out.contains("Model in use: m-small"), "{}", r.out);
    }

    mod guide {
        use super::*;
        use Grant::*;
        use utter_app::permissions::{Grant, Permissions};

        fn perms(mic: Grant, keys: Grant, post: Grant) -> Permissions {
            Permissions {
                pid: 1,
                build: "b".into(),
                microphone: mic,
                input_monitoring: keys,
                post_events: post,
            }
        }

        /// A scripted helper: each `check` returns the next state (the last repeats).
        struct Fake {
            states: Vec<Option<Permissions>>,
            asked: Vec<Perm>,
            checks: usize,
        }

        impl PermissionHelper for Fake {
            fn request(&mut self, p: Perm) {
                self.asked.push(p);
            }
            fn check(&mut self) -> Option<Permissions> {
                let i = self.checks.min(self.states.len() - 1);
                self.checks += 1;
                self.states[i].clone()
            }
        }

        struct Ran {
            out: String,
            err: String,
            asked: Vec<Perm>,
            left: Vec<String>,
            changed: bool,
        }

        fn run(
            states: Vec<Option<Permissions>>,
            answers: &str,
            screen: bool,
            dictation: bool,
        ) -> Ran {
            run_on(false, states, answers, screen, dictation)
        }

        /// `chosen_apps`: macOS 27.3 and later.
        fn run_on(
            chosen_apps: bool,
            states: Vec<Option<Permissions>>,
            answers: &str,
            screen: bool,
            dictation: bool,
        ) -> Ran {
            let (_d, home) = home();
            let list = test_list();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut input = std::io::Cursor::new(answers.as_bytes().to_vec());
            let mut fake = Fake {
                states,
                asked: Vec::new(),
                checks: 0,
            };
            let mut left = Vec::new();
            let changed;
            {
                let mut ctx = Ctx {
                    home: &home,
                    list: &list,
                    out: &mut out,
                    err: &mut err,
                    input: &mut input,
                    interactive: true,
                    base: None,
                    engine: "e",
                };
                let mut g = Permits {
                    helper: if screen { Some(&mut fake) } else { None },
                    dictation,
                    chosen_apps,
                    restart: None,
                    running: None,
                };
                changed = permission_steps(&mut ctx, &mut g, &mut left)
                    .expect("steps")
                    .ready;
            }
            Ran {
                out: String::from_utf8(out).expect("utf8"),
                err: String::from_utf8(err).expect("utf8"),
                asked: fake.asked,
                left,
                changed,
            }
        }

        #[test]
        fn all_allowed_asks_nothing() {
            let r = run(vec![Some(perms(Allowed, Allowed, Allowed))], "", true, true);
            assert!(r.asked.is_empty() && !r.err.contains("[Y/n]"), "{}", r.err);
            assert_eq!(r.out.matches("already allowed").count(), 3, "{}", r.out);
            assert!(r.left.is_empty());
            assert!(r.changed, "ready");
        }

        #[test]
        fn each_missing_one_is_asked_in_order_and_checked_fresh() {
            // Before; after Input Monitoring; after Microphone; after Accessibility.
            let states = vec![
                Some(perms(NotAsked, Denied, Denied)),
                Some(perms(NotAsked, Allowed, Denied)),
                Some(perms(Allowed, Allowed, Denied)),
                Some(perms(Allowed, Allowed, Allowed)),
            ];
            // Ask IM? yes; Enter when done. Ask mic? yes; Enter. Ask Accessibility? yes; Enter.
            let r = run(states, "\n\n\n\n\n\n", true, true);
            assert_eq!(
                r.asked,
                vec![Perm::InputMonitoring, Perm::Microphone, Perm::Accessibility]
            );
            assert!(
                r.err.contains("Ask macOS for Input Monitoring now? [Y/n]"),
                "{}",
                r.err
            );
            assert_eq!(r.err.matches("press Enter").count(), 3, "{}", r.err);
            assert!(
                r.err.contains("click Allow"),
                "the microphone's own window: {}",
                r.err
            );
            assert!(
                r.out.contains("full control of the user interface"),
                "L8: {}",
                r.out
            );
            assert_eq!(r.out.matches("✓").count(), 3, "{}", r.out);
            assert!(r.left.is_empty(), "{:?}", r.left);
            assert!(r.changed, "all three allowed: ready");
        }

        #[test]
        fn the_way_to_settings_is_always_shown_when_asking() {
            let states = vec![
                Some(perms(Allowed, Denied, Allowed)),
                Some(perms(Allowed, Denied, Allowed)),
            ];
            // Ask? yes; Enter; still off: try again? yes; Enter; again? no.
            let r = run(states, "\n\n\n\nn\n", true, true);
            // macOS shows its window only once per app: the address is given each time.
            assert_eq!(
                r.err
                    .matches(utter_app::menu::Pane::InputMonitoring.url())
                    .count(),
                2,
                "{}",
                r.err
            );
        }

        #[test]
        fn still_off_offers_another_try_then_can_be_skipped() {
            let states = vec![
                Some(perms(Allowed, Denied, Allowed)),
                Some(perms(Allowed, Denied, Allowed)),
            ];
            // Ask? yes; Enter; still off: try again? no.
            let r = run(states, "\n\nn\n", true, true);
            assert!(
                r.err.contains("Still off. Try again (2 of 3)? [Y/n]"),
                "{}",
                r.err
            );
            assert!(!r.out.contains("Tried 3 times"), "{}", r.out);
            assert_eq!(r.left.len(), 1, "{:?}", r.left);
            assert!(r.left[0].contains("Input Monitoring"), "{:?}", r.left);
        }

        #[test]
        fn after_three_tries_it_stops_and_says_how_to_try_again() {
            // Input Monitoring never turns on; Accessibility is still asked for after it.
            let states = vec![Some(perms(Allowed, Denied, Denied))];
            // Three tries (yes, Enter), then the answer to Accessibility: no.
            let r = run(states, "\n\n\n\n\n\nn\n", true, true);
            assert_eq!(r.asked, vec![Perm::InputMonitoring; 3], "{}", r.err);
            assert!(r.err.contains("Try again (3 of 3)?"), "{}", r.err);
            assert!(!r.err.contains("4 of 3"), "{}", r.err);
            assert!(
                r.out.contains(
                    "Tried 3 times, and Input Monitoring is still off. To try again: `utter setup`."
                ),
                "{}",
                r.out
            );
            assert!(
                r.err.contains("Ask macOS for Accessibility now?"),
                "the next one is still asked: {}",
                r.err
            );
            assert_eq!(r.left.len(), 2, "{:?}", r.left);
        }

        #[test]
        fn on_macos_27_3_it_explains_the_settings_pages_since_no_window_comes() {
            let states = vec![
                Some(perms(Allowed, Denied, Denied)),
                Some(perms(Allowed, Allowed, Denied)),
                Some(perms(Allowed, Allowed, Allowed)),
            ];
            let r = run_on(true, states, "\n\n\n\n", true, true);
            assert_eq!(r.asked, vec![Perm::InputMonitoring, Perm::Accessibility]);
            assert!(!r.err.contains("If macOS shows a window"), "{}", r.err);
            for text in [
                "switch utter on",
                "System & App Protection Override",
                "Recently Requested",
                "Click Choose Apps",
                "do not need Override System Protections",
                "Always",
            ] {
                assert!(r.err.contains(text), "{text}: {}", r.err);
            }
            assert!(
                !format!("{}{}", r.out, r.err).contains("Accessibility"),
                "{}{}",
                r.out,
                r.err
            );
            assert!(r.changed && r.left.is_empty(), "{:?}", r.left);
        }

        #[test]
        fn on_macos_27_3_pasting_can_be_skipped_and_dictation_is_still_ready() {
            let r = run_on(
                true,
                vec![Some(perms(Allowed, Allowed, Denied))],
                "n\n",
                true,
                true,
            );
            assert!(r.asked.is_empty());
            assert!(r.out.contains("(optional:"), "{}", r.out);
            assert!(r.out.contains("you press ⌘V"), "{}", r.out);
            assert!(r.changed, "it works, by copying");
            assert!(r.left.is_empty(), "a choice, not a task: {:?}", r.left);
        }

        #[test]
        fn on_macos_27_3_pasting_still_off_after_three_tries_is_not_a_task() {
            let states = vec![Some(perms(Allowed, Allowed, Denied))];
            let r = run_on(true, states, "\n\n\n\n\n\n", true, true);
            assert_eq!(r.asked, vec![Perm::Accessibility; 3], "{}", r.err);
            assert!(r.out.contains("Tried 3 times"), "{}", r.out);
            assert!(r.out.contains("you press ⌘V"), "{}", r.out);
            assert!(r.changed && r.left.is_empty(), "{:?}", r.left);
        }

        #[test]
        fn on_macos_27_3_the_steps_help_when_utter_is_not_in_the_list() {
            let states = vec![Some(perms(Allowed, Denied, Allowed))];
            let r = run_on(true, states, "\n\nn\n", true, true);
            assert!(r.err.contains("Not there? Click +"), "{}", r.err);
            assert!(r.out.contains("two permissions"), "{}", r.out);
        }

        #[test]
        fn a_check_that_fails_is_not_called_off() {
            let off = || Some(perms(Allowed, Denied, Allowed));
            let r = run(vec![off(), off(), off(), None], "\n\n\n\n\n\n", true, true);
            assert_eq!(r.asked.len(), 3);
            assert!(!r.out.contains("still off"), "{}", r.out);
            assert!(r.out.contains("could not check"), "{}", r.out);
            assert!(!r.changed && r.left.len() == 1, "{:?}", r.left);
        }

        #[test]
        fn the_third_try_can_still_work() {
            let off = || Some(perms(Allowed, Denied, Allowed));
            let states = vec![off(), off(), off(), Some(perms(Allowed, Allowed, Allowed))];
            let r = run(states, "\n\n\n\n\n\n", true, true);
            assert_eq!(r.asked.len(), 3);
            assert!(r.changed && r.left.is_empty(), "{:?}", r.left);
            assert!(!r.out.contains("Tried 3 times"), "{}", r.out);
        }

        #[test]
        fn a_refused_microphone_points_to_settings() {
            let r = run(vec![Some(perms(Denied, Allowed, Allowed))], "", true, true);
            assert!(r.asked.is_empty(), "macOS will not ask again");
            assert!(!r.err.contains("Ask macOS for Microphone"), "{}", r.err);
            assert!(r.out.contains("refused earlier"), "{}", r.out);
            assert!(
                r.out.contains(utter_app::menu::Pane::Microphone.url()),
                "{}",
                r.out
            );
            assert_eq!(r.left.len(), 1);
        }

        #[test]
        fn no_screen_prints_the_way_and_asks_nothing() {
            let r = run(vec![], "", false, true);
            assert!(r.asked.is_empty() && !r.err.contains("[Y/n]"));
            assert!(
                r.out.contains("utter setup"),
                "run it again at the Mac: {}",
                r.out
            );
        }

        #[test]
        fn dictation_off_skips_the_step() {
            let r = run(vec![Some(perms(Denied, Denied, Denied))], "", true, false);
            assert!(r.asked.is_empty());
            assert!(r.out.contains("Dictation is off"), "{}", r.out);
        }

        #[test]
        fn a_helper_that_cannot_tell_is_reported() {
            let r = run(vec![None], "", true, true);
            assert!(r.asked.is_empty());
            assert!(r.out.contains("could not check"), "{}", r.out);
            assert!(r.out.contains("utter doctor"), "{}", r.out);
            assert!(!r.changed, "not ready");
            assert_eq!(r.left.len(), 1, "{:?}", r.left);
        }
    }

    mod setup_with_permits {
        use super::*;
        use utter_app::permissions::{Grant::*, Permissions};

        fn all(g: utter_app::permissions::Grant) -> Permissions {
            Permissions {
                pid: 1,
                build: "b".into(),
                microphone: g,
                input_monitoring: g,
                post_events: g,
            }
        }

        thread_local! {
            static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            static NEW_MACOS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }

        struct Fixed(Option<Permissions>);
        impl PermissionHelper for Fixed {
            fn request(&mut self, _: Perm) {}
            fn check(&mut self) -> Option<Permissions> {
                self.0.clone()
            }
        }

        /// setup with a helper whose checks say `fresh`; `running`: the grants of a utter
        /// already running (`None`: not running); `restart_fails`.
        fn go(
            fresh: Option<Permissions>,
            running: Option<Option<Permissions>>,
            answers: &str,
            restart_fails: bool,
        ) -> (String, String, usize) {
            let (_d, home) = home();
            let list = test_list();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut input = std::io::Cursor::new(answers.as_bytes().to_vec());
            let mut restarts = 0;
            {
                let mut ctx = Ctx {
                    home: &home,
                    list: &list,
                    out: &mut out,
                    err: &mut err,
                    input: &mut input,
                    interactive: true,
                    base: Some(server()),
                    engine: "e",
                };
                let mut start = |_: &mut Out<'_>| -> Result<(), CmdError> { Ok(()) };
                let mut restart = |_: &mut Out<'_>| -> Result<(), CmdError> {
                    restarts += 1;
                    if restart_fails {
                        Err(CmdError("launchd said no".into()))
                    } else {
                        Ok(())
                    }
                };
                let mut helper = Fixed(fresh);
                let was_running = running.is_some();
                let mut p = Permits {
                    helper: Some(&mut helper),
                    dictation: !OFF.with(|o| o.get()),
                    chosen_apps: NEW_MACOS.with(|o| o.get()),
                    restart: if was_running {
                        Some(&mut restart)
                    } else {
                        None
                    },
                    running: running.flatten(),
                };
                let r = setup(&mut ctx, false, &MAC, Some(&mut start), Some(&mut p));
                drop(ctx);
                err.extend(format!("result: {r:?}").bytes());
            }
            (
                String::from_utf8(out).expect("utf8"),
                String::from_utf8(err).expect("utf8"),
                restarts,
            )
        }

        // Answers: download? yes. Licence? y. Use it? yes. Start? yes.
        const SETUP: &str = "\ny\n\n\n";

        #[test]
        fn try_it_only_when_dictation_can_work() {
            let (out, _, _) = go(Some(all(Allowed)), None, SETUP, false);
            assert!(out.contains("hold Right Option in any text field"), "{out}");
            assert!(!out.contains("press ⌘V"), "utter pastes: {out}");
            let copies = Permissions {
                post_events: Denied,
                ..all(Allowed)
            };
            NEW_MACOS.with(|o| o.set(true));
            let (out, _, _) = go(Some(copies), None, "\ny\n\nn\n\n", false);
            NEW_MACOS.with(|o| o.set(false));
            assert!(
                out.contains("Try it") && out.contains("Then press ⌘V"),
                "{out}"
            );
            let (out, _, _) = go(None, None, SETUP, false);
            assert!(!out.contains("Try it"), "check failed: {out}");
            OFF.with(|o| o.set(true));
            let (out, _, _) = go(Some(all(Allowed)), None, SETUP, false);
            OFF.with(|o| o.set(false));
            assert!(
                out.contains("Setup done.") && !out.contains("Try it"),
                "dictation off: {out}"
            );
        }

        #[test]
        fn a_stale_running_utter_is_offered_a_restart() {
            // Allowed in Settings, but the running utter still has the old view.
            let (_, err, restarts) = go(
                Some(all(Allowed)),
                Some(Some(all(Denied))),
                &format!("{SETUP}\n"),
                false,
            );
            assert!(err.contains("restart it so it can use them"), "{err}");
            assert_eq!(restarts, 1);
            // Same view: nothing to do.
            let (_, err, restarts) = go(Some(all(Allowed)), Some(Some(all(Allowed))), SETUP, false);
            assert!(!err.contains("restart it"), "{err}");
            assert_eq!(restarts, 0);
        }

        #[test]
        fn a_failed_or_declined_restart_is_left_to_do() {
            let (out, err, _) = go(Some(all(Allowed)), Some(None), &format!("{SETUP}\n"), true);
            assert!(err.contains("could not restart utter"), "{err}");
            assert!(
                out.contains("Still to do") && out.contains("utter restart"),
                "{out}"
            );
            assert!(!out.contains("Try it"), "{out}");
            let (out, _, restarts) = go(
                Some(all(Allowed)),
                Some(None),
                &format!("{SETUP}n\n"),
                false,
            );
            assert_eq!(restarts, 0);
            assert!(
                out.contains("utter restart") && !out.contains("Try it"),
                "{out}"
            );
        }
    }
}
