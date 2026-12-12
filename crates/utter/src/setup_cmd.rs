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
    let mut restart_after = None;
    if start.is_some()
        && let Some(p) = permits
        && permission_steps(ctx, p, &mut left)?
    {
        restart_after = p.restart.take();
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
            }
        }
    }
    if let Some(restart) = restart_after
        && ask(
            ctx,
            "utter was already running: restart it so it can use them?",
            yes,
        )?
    {
        restart(&mut Out {
            out: &mut *ctx.out,
            err: &mut *ctx.err,
        })?;
    }
    if left.is_empty() {
        writeln!(
            ctx.out,
            "Setup done. Try it: hold Right Option in any text field and speak. `utter status` shows utter's state; `utter doctor` checks everything."
        )?;
    } else {
        writeln!(ctx.out, "Still to do: {}", left.join("; "))?;
    }
    Ok(())
}

/// One of dictation's macOS permissions, in the order setup asks for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Perm {
    /// Seeing Right Option.
    InputMonitoring,
    /// Recording.
    Microphone,
    /// Pressing ⌘V.
    Accessibility,
}

/// utter.app, opened just to ask macOS or to look (a fresh process each time: macOS
/// tells a running app about some grants only when it starts again).
pub trait PermissionHelper {
    /// Has utter.app ask macOS (its window). For the microphone, returns once answered.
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
    /// `utter restart`, when utter was already running before setup (it sees new
    /// grants only after a restart); `None` otherwise.
    pub restart: Start<'a>,
}

/// Gets dictation's three permissions before utter starts, so the utter that starts
/// has them all (user, 2026-12-12: one-time setup, no restart afterwards). What is not
/// allowed goes to `left`. Returns whether something was newly allowed (a utter that is
/// already running sees it only after a restart).
pub fn permission_steps(
    ctx: &mut Ctx<'_>,
    g: &mut Permits<'_>,
    left: &mut Vec<String>,
) -> Result<bool, CmdError> {
    use utter_app::menu::Pane;
    use utter_app::permissions::{Grant, Permissions};
    if !g.dictation {
        writeln!(
            ctx.out,
            "Dictation is off (`utter config set dictation true` turns it on)."
        )?;
        return Ok(false);
    }
    writeln!(
        ctx.out,
        "Dictation: hold Right Option, speak, release; the text is typed where your cursor is. macOS needs three permissions for it."
    )?;
    let Some(helper) = g.helper.as_mut() else {
        writeln!(
            ctx.out,
            "macOS asks for them on the Mac's own screen: run `utter setup` there (not over SSH or with --yes)."
        )?;
        left.push("utter setup at the Mac, for dictation's permissions".into());
        return Ok(false);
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
        return Ok(false);
    };
    let mut changed = false;
    for which in [Perm::InputMonitoring, Perm::Microphone, Perm::Accessibility] {
        let (name, what, pane) = match which {
            Perm::InputMonitoring => (
                "Input Monitoring",
                "to notice Right Option",
                Pane::InputMonitoring,
            ),
            Perm::Microphone => (
                "Microphone",
                "to record while you hold it",
                Pane::Microphone,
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
        let mut question = format!("Ask macOS for {name} now?");
        while ask(ctx, &question, false)? {
            helper.request(which);
            if which != Perm::Microphone {
                write!(
                    ctx.err,
                    "macOS shows a window: open System Settings from it, switch utter on, then press Enter here. "
                )?;
                ctx.err.flush()?;
                let mut line = String::new();
                ctx.input.read_line(&mut line)?;
            }
            match helper.check() {
                Some(p) => now = p,
                None => break,
            }
            if grant(&now, which) == Grant::Allowed {
                writeln!(ctx.out, "  ✓ {name}: allowed.")?;
                allowed = true;
                changed = true;
                break;
            }
            question = "Still off. Try again?".into();
        }
        if !allowed {
            writeln!(
                ctx.out,
                "    Skipped. Later: `open \"{}\"`, switch utter on, then `utter restart`.",
                pane.url()
            )?;
            left.push(format!("allow {name} for utter"));
        }
    }
    Ok(changed)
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
                    restart: None,
                };
                changed = permission_steps(&mut ctx, &mut g, &mut left).expect("steps");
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
            assert!(!r.changed);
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
            // Ask IM? yes; Enter when done. Ask mic? yes. Ask Accessibility? yes; Enter.
            let r = run(states, "\n\n\n\n\n", true, true);
            assert_eq!(
                r.asked,
                vec![Perm::InputMonitoring, Perm::Microphone, Perm::Accessibility]
            );
            assert!(
                r.err.contains("Ask macOS for Input Monitoring now? [Y/n]"),
                "{}",
                r.err
            );
            assert!(r.err.contains("press Enter"), "{}", r.err);
            assert!(
                r.out.contains("full control of the user interface"),
                "L8: {}",
                r.out
            );
            assert_eq!(r.out.matches("✓").count(), 3, "{}", r.out);
            assert!(r.left.is_empty(), "{:?}", r.left);
            assert!(r.changed, "a running utter needs a restart to see them");
        }

        #[test]
        fn still_off_offers_another_try_then_can_be_skipped() {
            let states = vec![
                Some(perms(Allowed, Denied, Allowed)),
                Some(perms(Allowed, Denied, Allowed)),
            ];
            // Ask? yes; Enter; still off: try again? no.
            let r = run(states, "\n\nn\n", true, true);
            assert!(r.err.contains("Still off. Try again? [Y/n]"), "{}", r.err);
            assert_eq!(r.left.len(), 1, "{:?}", r.left);
            assert!(r.left[0].contains("Input Monitoring"), "{:?}", r.left);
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
        }
    }
}
