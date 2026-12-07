//! `utter setup [--yes]`: the first-run guide. Checks the Mac, creates utter's folders and
//! the `cli` client token, offers the default model's download (adopting a correct file
//! already on disk) and `models use`, then starts utter as a login service. Asks yes or no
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

/// Starts utter as a login service (`utter start`), or `None` when this home cannot
/// have one (a non-default `UTTER_HOME`).
pub type Start<'a> = Option<&'a mut dyn FnMut(&mut Out<'_>) -> Result<(), CmdError>>;

/// `utter setup`.
pub fn setup(ctx: &mut Ctx<'_>, yes: bool, mac: &Mac, start: Start<'_>) -> Result<(), CmdError> {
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
    if ctx.home.clients_dir().join("cli.token").exists() {
        writeln!(
            ctx.out,
            "Client token for the utter command: already there."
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
    let default = ctx
        .list
        .iter()
        .find(|e| e.kind == Kind::Speech)
        .ok_or_else(|| CmdError("this utter lists no speech model".into()))?;
    let entry = match &chosen {
        Some(id) => ctx
            .list
            .iter()
            .find(|e| e.id == id.as_str())
            .unwrap_or(default),
        None => default,
    };
    let id = entry.id;
    let mut left: Vec<String> = Vec::new();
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
            left.push(format!("utter models download {id}"));
        } else if ask(
            ctx,
            &format!("Download {id} ({} MB)?", entry.size.div_ceil(1 << 20)),
            yes,
        )? {
            crate::models_cmd::download(ctx, Some(id), false)?;
        } else {
            writeln!(ctx.out, "Skipped. Later: utter models download {id}")?;
            left.push(format!("utter models download {id}"));
        }
    }

    if chosen.is_some() {
        writeln!(ctx.out, "Model in use: {id}.")?;
    } else if ready(ctx) {
        if ask(ctx, &format!("Use {id} for transcription?"), yes)? {
            crate::models_cmd::use_model(ctx, id)?;
        } else {
            writeln!(ctx.out, "Skipped. Later: utter models use {id}")?;
            left.push(format!("utter models use {id}"));
        }
    }

    match start {
        None => writeln!(
            ctx.out,
            "Login service: skipped, because UTTER_HOME is not the default (run `utter daemon` in a terminal)."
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
                writeln!(ctx.out, "Skipped. Later: utter start")?;
                left.push("utter start".into());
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

/// Asks a yes-or-no question whose answer defaults to yes; `--yes` answers it.
fn ask(ctx: &mut Ctx<'_>, question: &str, yes: bool) -> Result<bool, CmdError> {
    if yes {
        writeln!(ctx.err, "{question} yes (--yes)")?;
        return Ok(true);
    }
    write!(ctx.err, "{question} [Y/n] ")?;
    ctx.err.flush()?;
    let mut answer = String::new();
    ctx.input.read_line(&mut answer)?;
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
            setup(&mut ctx, yes, &mac, start)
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
        assert!(r.out.contains("utter start"), "{}", r.out);
        assert!(
            r.out
                .contains("Still to do: utter models download m-small; utter start"),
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
}
