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
    guide: Option<&mut Guide<'_>>,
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
                if let Some(g) = guide {
                    permissions_guide(ctx, yes, g)?;
                }
            } else {
                writeln!(ctx.out, "Skipped. Later: utter enable")?;
                left.push("utter enable".into());
                if let Some(g) = guide {
                    // Nothing to read: utter is not running.
                    let nothing = || None;
                    let mut plain = Guide {
                        open: None,
                        read: &nothing,
                        restart: &mut *g.restart,
                        dictation: g.dictation,
                    };
                    permissions_guide(ctx, yes, &mut plain)?;
                }
            }
        }
    }
    if left.is_empty() {
        writeln!(
            ctx.out,
            "Setup done. `utter status` shows utter's state; `utter doctor` checks everything."
        )?;
    } else {
        writeln!(ctx.out, "Still to do: {}", left.join("; "))?;
    }
    Ok(())
}

/// What the permission guide may do.
pub struct Guide<'a> {
    /// Opens a System Settings pane; `None` where no one sees the screen (SSH, `--yes`
    /// is handled separately).
    pub open: Option<&'a mut dyn FnMut(utter_app::menu::Pane)>,
    /// The running utter's grants, when they can be trusted.
    pub read: &'a dyn Fn() -> Option<utter_app::permissions::Permissions>,
    /// `utter restart` (offered after a permission was switched on).
    pub restart: &'a mut dyn FnMut(&mut Out<'_>) -> Result<(), CmdError>,
    /// The `dictation` setting.
    pub dictation: bool,
}

/// Explains dictation's three permissions and helps with Input Monitoring, the one needed
/// before anything works. Microphone and Accessibility are asked by macOS itself at first
/// use. Opens Settings only when asked at a screen.
pub fn permissions_guide(ctx: &mut Ctx<'_>, yes: bool, g: &mut Guide<'_>) -> Result<(), CmdError> {
    use utter_app::menu::Pane;
    use utter_app::permissions::Grant;
    if !g.dictation {
        writeln!(
            ctx.out,
            "Dictation is off (`utter config set dictation true` turns it on)."
        )?;
        return Ok(());
    }
    writeln!(
        ctx.out,
        "Dictation: hold Right Option, speak, release; the text is typed where your cursor is. macOS needs three permissions for it:"
    )?;
    let Some(p) = (g.read)() else {
        writeln!(
            ctx.out,
            "  - Input Monitoring, to notice Right Option: run `open \"{}\"`, switch utter on, then `utter restart`.\n  - Microphone: macOS asks the first time you hold Right Option.\n  - Accessibility, to press ⌘V (it is full control of the user interface): macOS asks the first time utter types; switch utter on, then `utter restart`.\n`utter doctor` shows which are allowed.",
            Pane::InputMonitoring.url()
        )?;
        return Ok(());
    };
    match p.microphone {
        Grant::Allowed => writeln!(ctx.out, "  - Microphone: already allowed.")?,
        Grant::Denied | Grant::Restricted => writeln!(
            ctx.out,
            "  - Microphone: not allowed, and macOS will not ask again: run `open \"{}\"` and switch utter on.",
            Pane::Microphone.url()
        )?,
        Grant::NotAsked | Grant::Unknown => writeln!(
            ctx.out,
            "  - Microphone: macOS asks the first time you hold Right Option."
        )?,
    }
    let mut keys_ready = p.input_monitoring == Grant::Allowed;
    if keys_ready {
        writeln!(ctx.out, "  - Input Monitoring: already allowed.")?;
    } else {
        writeln!(
            ctx.out,
            "  - Input Monitoring, to notice Right Option: not allowed yet (or allowed but utter not restarted)."
        )?;
        let at_screen = !yes && g.open.is_some();
        let opened = at_screen && ask(ctx, "Open System Settings for Input Monitoring?", false)?;
        if opened && let Some(open) = g.open.as_mut() {
            open(Pane::InputMonitoring);
        }
        if opened {
            writeln!(ctx.out, "    Switch utter on there.")?;
            // macOS hands the grant to utter only when it starts again (user, 2026-12-12).
            if ask(ctx, "Restart utter now so it can use it?", false)? {
                let restarted = (g.restart)(&mut Out {
                    out: &mut *ctx.out,
                    err: &mut *ctx.err,
                });
                match restarted {
                    Ok(()) => keys_ready = true,
                    Err(CmdError(why)) => writeln!(
                        ctx.err,
                        "utter: could not restart utter ({why}); run `utter restart` later"
                    )?,
                }
            } else {
                writeln!(ctx.out, "    Later: utter restart")?;
            }
        } else {
            writeln!(
                ctx.out,
                "    Run `open \"{}\"`, switch utter on, then `utter restart`.",
                Pane::InputMonitoring.url()
            )?;
        }
    }
    if p.post_events == Grant::Allowed {
        writeln!(ctx.out, "  - Accessibility: already allowed.")?;
    } else {
        writeln!(
            ctx.out,
            "  - Accessibility, to press ⌘V (it is full control of the user interface): macOS asks the first time utter types; switch utter on, then `utter restart`. Until then the text is left on the clipboard."
        )?;
    }
    if keys_ready {
        writeln!(
            ctx.out,
            "Try it: hold Right Option in any text field and speak."
        )?;
    } else {
        writeln!(
            ctx.out,
            "Once Input Monitoring is on and utter restarted, then try it: hold Right Option and speak."
        )?;
    }
    Ok(())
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
        use utter_app::menu::Pane;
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

        thread_local! {
            static RESTARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
            static DICTATION_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            static RESTART_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        fn restarts() -> usize {
            RESTARTS.with(|r| r.get())
        }

        /// Runs the guide; returns (stdout, stderr, panes opened).
        fn guide_run(
            p: Option<Permissions>,
            answers: &str,
            yes: bool,
            gui: bool,
        ) -> (String, String, Vec<Pane>) {
            let (_d, home) = home();
            let list = test_list();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut input = std::io::Cursor::new(answers.as_bytes().to_vec());
            let mut opened = Vec::new();
            let mut restarts = 0;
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
                let mut open = |pane: Pane| opened.push(pane);
                let read = || p.clone();
                let mut restart = |io: &mut Out<'_>| -> Result<(), CmdError> {
                    if RESTART_FAILS.with(|f| f.get()) {
                        return Err(CmdError("launchd said no".into()));
                    }
                    restarts += 1;
                    writeln!(io.out, "restarted")?;
                    Ok(())
                };
                let mut g = Guide {
                    open: if gui { Some(&mut open) } else { None },
                    read: &read,
                    restart: &mut restart,
                    dictation: !DICTATION_OFF.with(|d| d.get()),
                };
                permissions_guide(&mut ctx, yes, &mut g).expect("guide");
            }
            RESTARTS.with(|r| r.set(restarts));
            (
                String::from_utf8(out).expect("utf8"),
                String::from_utf8(err).expect("utf8"),
                opened,
            )
        }

        #[test]
        fn all_allowed_asks_nothing() {
            use Grant::Allowed;
            let (out, err, opened) =
                guide_run(Some(perms(Allowed, Allowed, Allowed)), "", false, true);
            assert!(opened.is_empty());
            assert!(!err.contains("[Y/n]"), "{err}");
            assert_eq!(out.matches("already allowed").count(), 3, "{out}");
            assert!(out.contains("Try it: hold Right Option"), "{out}");
        }

        #[test]
        fn input_monitoring_missing_opens_its_pane_when_asked() {
            use Grant::*;
            let (out, err, opened) =
                guide_run(Some(perms(NotAsked, Denied, Denied)), "\n", false, true);
            assert_eq!(opened, vec![Pane::InputMonitoring]);
            assert!(
                err.contains("Open System Settings for Input Monitoring? [Y/n]"),
                "{err}"
            );
            assert!(out.contains("utter restart"), "{out}");
            assert!(
                out.contains("macOS asks the first time"),
                "microphone: {out}"
            );
            assert!(
                out.contains("full control of the user interface"),
                "L8: {out}"
            );
        }

        #[test]
        fn after_opening_settings_it_offers_a_restart() {
            use Grant::*;
            // Open? yes. Restart? yes.
            let (out, err, _) =
                guide_run(Some(perms(Allowed, Denied, Allowed)), "\n\n", false, true);
            assert!(
                err.contains("Restart utter now so it can use it? [Y/n]"),
                "{err}"
            );
            assert_eq!(restarts(), 1);
            assert!(out.contains("restarted"), "{out}");
            // Open? yes. Restart? no.
            let (out, _, _) =
                guide_run(Some(perms(Allowed, Denied, Allowed)), "\nn\n", false, true);
            assert_eq!(restarts(), 0);
            assert!(out.contains("utter restart"), "{out}");
            // Not opened: no restart question.
            let (_, err, _) = guide_run(Some(perms(Allowed, Denied, Allowed)), "n\n", false, true);
            assert!(!err.contains("Restart utter"), "{err}");
            assert_eq!(restarts(), 0);
        }

        #[test]
        fn a_refused_microphone_points_to_its_pane() {
            use Grant::*;
            let (out, _, _) = guide_run(Some(perms(Denied, Allowed, Allowed)), "", false, true);
            assert!(!out.contains("macOS asks the first time you hold"), "{out}");
            assert!(out.contains(Pane::Microphone.url()), "{out}");
        }

        #[test]
        fn dictation_off_only_says_so() {
            use Grant::*;
            DICTATION_OFF.with(|d| d.set(true));
            let (out, err, opened) =
                guide_run(Some(perms(Denied, Denied, Denied)), "", false, true);
            DICTATION_OFF.with(|d| d.set(false));
            assert!(opened.is_empty() && !err.contains("[Y/n]"), "{err}");
            assert!(
                out.contains("Dictation is off") && !out.contains("Try it"),
                "{out}"
            );
        }

        #[test]
        fn try_it_only_once_the_key_can_be_heard() {
            use Grant::*;
            // Open? yes. Restart? no.
            let (out, _, _) =
                guide_run(Some(perms(Allowed, Denied, Allowed)), "\nn\n", false, true);
            assert!(!out.contains("Try it: hold"), "{out}");
            assert!(out.contains("then try it"), "{out}");
        }

        #[test]
        fn the_printed_way_is_a_command_to_run() {
            use Grant::*;
            let (out, _, _) = guide_run(Some(perms(Allowed, Denied, Allowed)), "", true, true);
            assert!(
                out.contains(&format!("open \"{}\"", Pane::InputMonitoring.url())),
                "{out}"
            );
        }

        #[test]
        fn a_failed_restart_does_not_end_setup() {
            use Grant::*;
            RESTART_FAILS.with(|f| f.set(true));
            let (out, err, _) =
                guide_run(Some(perms(Allowed, Denied, Denied)), "\n\n", false, true);
            RESTART_FAILS.with(|f| f.set(false));
            assert!(err.contains("could not restart utter"), "{err}");
            assert!(out.contains("Accessibility"), "goes on: {out}");
        }

        #[test]
        fn saying_no_opens_nothing() {
            use Grant::*;
            let (_, _, opened) =
                guide_run(Some(perms(Allowed, Denied, Allowed)), "n\n", false, true);
            assert!(opened.is_empty());
        }

        #[test]
        fn yes_or_no_screen_only_prints_the_commands() {
            use Grant::*;
            for (yes, gui) in [(true, true), (false, false)] {
                let (out, err, opened) =
                    guide_run(Some(perms(Allowed, Denied, Allowed)), "", yes, gui);
                assert!(opened.is_empty(), "yes={yes} gui={gui}");
                assert!(!err.contains("Open System Settings"), "{err}");
                assert!(out.contains(Pane::InputMonitoring.url()), "{out}");
            }
        }

        #[test]
        fn unknown_permissions_get_the_plain_guide() {
            let (out, _, opened) = guide_run(None, "", false, true);
            assert!(opened.is_empty());
            assert!(
                out.contains("Input Monitoring") && out.contains("Accessibility"),
                "{out}"
            );
            assert!(out.contains("utter doctor"), "{out}");
        }
    }
}
