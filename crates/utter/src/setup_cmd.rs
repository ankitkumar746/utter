//! `utter setup [--yes]`: the first-run guide, one section after another: macOS's
//! permissions, the speech model (one question for the download, its licences and its use;
//! a correct file already on disk is adopted), then utter at login (`utter enable`).
//! utter's folders and the `cli` client token are made without a word. `--yes` answers yes,
//! but never accepts a model licence (security review m12): that needs the person at a
//! terminal.

use std::io::Write;
use std::time::Duration;

use utter_app::window::setup::MAX_TRIES;
use utter_core::download::Done;
use utter_core::models::{Entry, Kind};

use crate::cmd::{CmdError, Out};
use crate::look::Indented;
use crate::models_cmd::{self, Ctx};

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

impl Mac {
    /// utter is made for 8 GB or more.
    pub fn is_small(&self) -> bool {
        self.memory_gb < 8
    }
}

/// What [`prepare`] did about the `cli` client token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    /// It was there.
    There,
    /// The old file was damaged or not private.
    Replaced,
    /// It is new.
    Created,
}

/// Makes utter's folders and the token of the `utter` command, as far as they are missing.
pub fn prepare(home: &utter_core::paths::UtterHome) -> Result<Token, CmdError> {
    home.ensure()?;
    let store = utter_core::clients::ClientStore::new(home);
    let cli: utter_core::clients::ClientName = "cli".parse().map_err(|_| CmdError("cli".into()))?;
    if store.read(&cli).is_some() {
        return Ok(Token::There);
    }
    if home.clients_dir().join("cli.token").exists() {
        store
            .rotate(&cli)
            .map_err(|e| CmdError(format!("cannot replace the utter command's token: {e}")))?;
        return Ok(Token::Replaced);
    }
    store
        .add(&cli)
        .map_err(|e| CmdError(format!("cannot create the utter command's token: {e}")))?;
    Ok(Token::Created)
}

/// Makes utter start at login and starts it (`utter enable`), or `None` when this home cannot
/// have one (a non-default `UTTER_HOME`).
pub type Start<'a> = Option<&'a mut dyn FnMut(&mut Out<'_>) -> Result<(), CmdError>>;

/// Before the text of a section, and of a permission in it.
const PAD: &str = "  ";
const DEEP: &str = "          ";

/// A blank line and a heading.
fn section(ctx: &mut Ctx<'_>, title: &str) -> Result<(), CmdError> {
    writeln!(ctx.out, "\n{PAD}{}", ctx.look.bold(title))?;
    Ok(())
}

/// Lines of text, each after `pad`.
fn say(ctx: &mut Ctx<'_>, pad: &'static str, text: &str) -> Result<(), CmdError> {
    writeln!(Indented::new(&mut *ctx.out, pad), "{text}")?;
    Ok(())
}

/// Runs `f` with its output indented as a section's text is.
fn indented(
    ctx: &mut Ctx<'_>,
    f: &mut dyn FnMut(&mut Out<'_>) -> Result<(), CmdError>,
) -> Result<(), CmdError> {
    f(&mut Out {
        out: &mut Indented::new(&mut *ctx.out, PAD),
        err: &mut Indented::new(&mut *ctx.err, PAD),
    })
}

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
    if mac.is_small() {
        say(
            ctx,
            PAD,
            &format!(
                "\nThis Mac has {} GB of memory. utter is made for 8 GB or more; close other\napps while it works.",
                mac.memory_gb
            ),
        )?;
    }
    if prepare(ctx.home)? == Token::Replaced {
        say(
            ctx,
            PAD,
            "\nThe utter command has a new token: the old file was damaged or not private.",
        )?;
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
        let fresh = steps.grants.as_ref();
        if fresh.is_some_and(|fresh| is_stale(fresh, p.running.as_ref())) {
            restart_after = p.restart.take();
        }
    }

    model_steps(ctx, yes, mac, chosen.as_deref(), &mut left)?;

    section(ctx, "START")?;
    match start {
        None => say(
            ctx,
            PAD,
            "Skipped, because UTTER_HOME is not the default: run `utter daemon` in a terminal.\nDictation needs the default home.",
        )?,
        Some(start) => {
            say(
                ctx,
                PAD,
                "macOS may show a \"Background Activity\" notice for utter: that is this step.\n",
            )?;
            if ask(ctx, "Start utter now, and at every login?", yes)? {
                indented(ctx, start)?;
            } else {
                say(ctx, PAD, "Skipped.")?;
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
            if let Err(CmdError(why)) = indented(ctx, restart) {
                writeln!(ctx.err, "{PAD}utter: could not restart utter ({why})")?;
                left.push("utter restart".into());
            }
        } else {
            left.push("utter restart".into());
        }
    }
    if left.is_empty() {
        // The window need not go on with a setup it began.
        utter_app::window::setup::Progress::forget(&ctx.home.state_dir())?;
        section(ctx, "READY")?;
        if ready {
            wait_for_model(ctx)?;
        }
        let try_it = if ready {
            let then = if copies { "\nThen press ⌘V." } else { "" };
            format!(" Try it: {}{then}", how_to(ctx.home))
        } else {
            String::new()
        };
        say(ctx, PAD, &format!("Setup done.{try_it}\n"))?;
        let more = ctx
            .look
            .grey("`utter status` shows utter's state; `utter doctor` checks everything.");
        say(ctx, PAD, &more)?;
    } else {
        section(ctx, "STILL TO DO")?;
        for task in &left {
            say(ctx, PAD, &format!("→ {task}"))?;
        }
    }
    Ok(())
}

/// The first dictation waits for the test of the model; so does the invitation to it.
fn wait_for_model(ctx: &mut Ctx<'_>) -> Result<(), CmdError> {
    use crate::running::{CHECK_IS_SHORT, ModelWait, wait_for_model};
    if wait_for_model(ctx.home, Duration::ZERO) != ModelWait::StillAtIt {
        return Ok(());
    }
    say(ctx, PAD, "Checking the speech model…")?;
    let _ = ctx.out.flush();
    let text = match wait_for_model(ctx.home, CHECK_IS_SHORT) {
        ModelWait::Ready => return Ok(()),
        ModelWait::StillAtIt => {
            "Your Mac seems busy: the check is taking longer than usual.\nDictation starts to \
             work when it is done (see `utter status`).\n"
        }
        ModelWait::Trouble | ModelWait::NotRunning => {
            "utter is not ready to dictate. To see why, run `utter status`.\n"
        }
    };
    say(ctx, PAD, text)
}

/// How to dictate with the settings now, as an invitation.
fn how_to(home: &utter_core::paths::UtterHome) -> String {
    use utter_core::config::{Config, DictationMode, load_config};
    let c = load_config(&home.config_file()).unwrap_or_else(|_| Config::default());
    let key = c.dictation_key.name();
    match c.dictation_mode {
        DictationMode::Hold => format!("hold {key} in any text field and speak."),
        DictationMode::Tap => {
            format!("tap {key} in any text field, speak, and tap it again.")
        }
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

/// Whether the running utter does not see the grants as they are now (`fresh`); `seen` is
/// what it says itself, if it does.
pub fn is_stale(
    fresh: &utter_app::permissions::Permissions,
    seen: Option<&utter_app::permissions::Permissions>,
) -> bool {
    seen.is_none_or(|seen| allowed(fresh) != allowed(seen))
}

/// What setup says about one permission.
struct Words {
    name: &'static str,
    /// What utter needs it for.
    why: &'static str,
    /// What to do in macOS, a line each.
    steps: String,
    /// What Return does: "Press Return to ...".
    go: &'static str,
    /// When to press Return again: "Press Return when ...".
    done: &'static str,
    pane: utter_app::menu::Pane,
}

/// The words for `which`. `chosen_apps`: macOS 27.3 and later, which shows no window for two
/// of them, only their Settings pages (their words are macOS's own; asking puts utter under
/// "Recently Requested").
fn words(which: Perm, chosen_apps: bool) -> Words {
    use utter_app::menu::Pane;
    let by_window_or_page = |pane: &Pane| {
        format!(
            "→ If macOS shows a window, open System Settings from it. If not, run\n  `open \"{}\"`\n→ Switch utter on.",
            pane.url()
        )
    };
    match which {
        Perm::InputMonitoring => {
            let pane = Pane::InputMonitoring;
            Words {
                name: "Input Monitoring",
                why: "So utter notices when you press the key for dictating.",
                steps: if chosen_apps {
                    "→ Find utter in the list and switch it on.\n→ macOS asks for your Mac password.\nNot in the list? Click + and pick utter in Applications.".into()
                } else {
                    by_window_or_page(&pane)
                },
                go: if chosen_apps { "open System Settings" } else { "ask macOS" },
                done: "it is switched on",
                pane,
            }
        }
        Perm::Microphone => Words {
            name: "Microphone",
            why: "So utter can hear you while you dictate.",
            steps: "→ macOS shows a window. Click Allow.".into(),
            go: "ask macOS",
            done: "you have clicked Allow",
            pane: Pane::Microphone,
        },
        Perm::Accessibility if chosen_apps => Words {
            name: "Paste for you",
            why: "So your words land where your cursor is: utter presses ⌘V, and ⌘Z only if\nyou turn on Quick actions. Without it, utter copies your words\nand you press ⌘V.",
            steps: "The page is called System & App Protection Override.\n1. Click + and pick utter under Recently Requested.\n   Not there? Click Choose App… and pick it in Applications.\n2. Click Choose Apps. You do not need Override System Protections.\n3. Add the apps you dictate into, and set each one to Always.\n   With Ask First, utter can only copy your words.".into(),
            go: "open System Settings",
            done: "your apps are added",
            pane: Pane::Accessibility,
        },
        Perm::Accessibility => {
            let pane = Pane::Accessibility;
            Words {
                name: "Accessibility",
                why: "So utter can press ⌘V where your cursor is (and ⌘Z, only if you\nturn on Quick actions). macOS has no smaller permission for that: this\none is full control of the user interface.",
                steps: by_window_or_page(&pane),
                go: "ask macOS",
                done: "it is switched on",
                pane,
            }
        }
    }
}

/// Gets dictation's three permissions before utter starts, so the utter that starts
/// has them all (user, 2026-12-12: one-time setup, no restart afterwards). What is not
/// allowed goes to `left`.
pub fn permission_steps(
    ctx: &mut Ctx<'_>,
    g: &mut Permits<'_>,
    left: &mut Vec<String>,
) -> Result<Steps, CmdError> {
    use utter_app::permissions::{Grant, Permissions};
    let unknown = Steps {
        ready: false,
        grants: None,
    };
    section(ctx, "PERMISSIONS")?;
    if !g.dictation {
        say(
            ctx,
            PAD,
            "Dictation is off, so none are needed (`utter config set dictation true` turns it\non).",
        )?;
        return Ok(unknown);
    }
    let Some(helper) = g.helper.as_mut() else {
        say(
            ctx,
            PAD,
            "macOS asks for them on the Mac's own screen: run `utter setup` there (not over SSH\nor with --yes).",
        )?;
        left.push("utter setup at the Mac, for dictation's permissions".into());
        return Ok(unknown);
    };
    let grant = |p: &Permissions, which: Perm| match which {
        Perm::InputMonitoring => p.input_monitoring,
        Perm::Microphone => p.microphone,
        Perm::Accessibility => p.post_events,
    };
    let Some(mut now) = helper.check() else {
        say(
            ctx,
            PAD,
            "utter could not check them; after setup, `utter doctor` shows them.",
        )?;
        left.push("check dictation's permissions with `utter doctor`".into());
        return Ok(unknown);
    };
    say(
        ctx,
        PAD,
        if g.chosen_apps {
            "Only you can allow these. utter opens the right place each time.\nThe first two are needed; the third is optional."
        } else {
            "Only you can allow these, one at a time. All three are needed."
        },
    )?;
    for (i, which) in [Perm::InputMonitoring, Perm::Microphone, Perm::Accessibility]
        .into_iter()
        .enumerate()
    {
        let optional = g.chosen_apps && which == Perm::Accessibility;
        let w = words(which, g.chosen_apps);
        let name = w.name;
        write!(
            ctx.out,
            "\n{PAD}{}  {}{}",
            ctx.look.grey(&format!("{} of 3", i + 1)),
            ctx.look.bold(name),
            if optional { " (optional)" } else { "" }
        )?;
        if grant(&now, which) == Grant::Allowed {
            writeln!(ctx.out, "  {}", ctx.look.good("Already allowed"))?;
            continue;
        }
        writeln!(ctx.out)?;
        say(ctx, DEEP, w.why)?;
        if which == Perm::Microphone && matches!(now.microphone, Grant::Denied | Grant::Restricted)
        {
            // macOS asks only once; after "Don't Allow" only Settings can change it.
            let refused = ctx.look.bad("Refused earlier, and macOS asks only once.");
            say(
                ctx,
                DEEP,
                &format!(
                    "\n{refused}\nRun `open \"{}\"`\nand switch utter on.",
                    w.pane.url()
                ),
            )?;
            left.push(format!("allow {name} for utter"));
            continue;
        }
        say(ctx, DEEP, &format!("\n{}\n", w.steps))?;
        let mut allowed = false;
        let mut tries = 0;
        let mut checked = true;
        let mut question = format!("Press Return to {}, or s to skip:", w.go);
        while tries < MAX_TRIES && go_on(ctx, &question)? {
            tries += 1;
            helper.request(which);
            write!(ctx.err, "{DEEP}Press Return when {}: ", w.done)?;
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
                let good = ctx.look.good("Allowed");
                say(ctx, DEEP, &good)?;
                allowed = true;
                break;
            }
            question = format!(
                "Still off. Press Return to try again ({} of {MAX_TRIES}), or s to skip:",
                tries + 1
            );
        }
        if !checked {
            say(
                ctx,
                DEEP,
                "utter could not check it; after setup, `utter doctor` shows it.",
            )?;
            left.push(format!("check {name} with `utter doctor`"));
        } else if !allowed && tries == MAX_TRIES {
            let bad = ctx.look.bad(&format!(
                "Still off after {MAX_TRIES} tries. To try again: `utter setup`."
            ));
            say(ctx, DEEP, &bad)?;
            if optional {
                say(
                    ctx,
                    DEEP,
                    "Until then utter copies your words, and you press ⌘V.",
                )?;
            } else {
                left.push(format!("allow {name} for utter"));
            }
        } else if !allowed && optional {
            say(
                ctx,
                DEEP,
                "Skipped: utter copies your words, and you press ⌘V.\nTo set it up later: `utter setup`.",
            )?;
        } else if !allowed {
            say(
                ctx,
                DEEP,
                &format!(
                    "Skipped. Later: `open \"{}\"`,\nswitch utter on, then `utter restart`.",
                    w.pane.url()
                ),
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

/// The model setup offers: the first speech model of the list.
pub fn default_model(list: &[Entry]) -> Option<&Entry> {
    list.iter().find(|e| e.kind == Kind::Speech)
}

/// The model step: downloads (or adopts) the chosen model, or the default one, and makes it
/// the active model when none is chosen. What is not done goes to `left`.
fn model_steps(
    ctx: &mut Ctx<'_>,
    yes: bool,
    mac: &Mac,
    chosen: Option<&str>,
    left: &mut Vec<String>,
) -> Result<(), CmdError> {
    section(ctx, "SPEECH MODEL")?;
    let list = ctx.list;
    let entry = match chosen {
        None => choose_model(ctx, yes)?,
        Some(id) => match list.iter().find(|e| e.id == id) {
            Some(e) => e,
            None => {
                let id = crate::cmd::printable(id);
                say(
                    ctx,
                    PAD,
                    &format!(
                        "You chose {id}, which this utter does not know; see `utter models list`."
                    ),
                )?;
                left.push("utter models list".into());
                return Ok(());
            }
        },
    };
    let id = entry.id;
    let language = match entry.languages {
        ["en"] => "English".to_owned(),
        codes => codes.join(", "),
    };
    say(
        ctx,
        PAD,
        &format!(
            "{} · {language} · {} MB",
            ctx.look.bold(id),
            models_cmd::mb(entry.size)
        ),
    )?;
    let mut done = "Already downloaded";
    // The silence detector counts too: without it silence is not cut out.
    let there = match models_cmd::files(ctx.list, ctx.engine, id) {
        Ok(files) => files
            .iter()
            .all(|e| utter_core::download::is_verified(ctx.home, e)),
        Err(_) => utter_core::download::is_verified(ctx.home, entry),
    };
    if !there {
        match get_model(ctx, yes, mac, entry)? {
            Some(Done::Downloaded) => done = "Downloaded, checked",
            Some(_) => done = "Found on disk and checked",
            None => {
                left.push(format!("utter models download {id}"));
                if chosen.is_none() {
                    left.push(format!("utter models use {id}"));
                }
                return Ok(());
            }
        }
    }
    let and = if done.contains(',') { ", and" } else { " and" };
    let good = if chosen.is_some() {
        ctx.look.good(&done.replace(", ", " and "))
    } else {
        models_cmd::activate(ctx, id)?;
        ctx.look.good(&format!("{done}{and} set as your model"))
    };
    say(ctx, PAD, &good)
}

/// Asks which of setup's models to get; Return alone, `--yes` and a run without a terminal
/// take the recommended one. It is shown on the side the question is on.
fn choose_model<'a>(ctx: &mut Ctx<'a>, yes: bool) -> Result<&'a Entry, CmdError> {
    let list = ctx.list;
    let first =
        default_model(list).ok_or_else(|| CmdError("this utter lists no speech model".into()))?;
    let offered: Vec<&Entry> = utter_core::models::in_setup(list).collect();
    if yes || !ctx.interactive || offered.len() < 2 {
        return Ok(first);
    }
    for (i, e) in offered.iter().enumerate() {
        let tag = if e.id == first.id {
            " (recommended)"
        } else {
            ""
        };
        writeln!(
            ctx.err,
            "{PAD}{}  {}{tag}\n{PAD}   {} MB, about {} MB of memory while in use\n{PAD}   {}",
            i + 1,
            ctx.look.bold(e.name),
            models_cmd::mb(e.size),
            e.memory_mb,
            e.about
        )?;
    }
    writeln!(ctx.err)?;
    let question = format!("{PAD}Which one, 1 to {}? [1]", offered.len());
    loop {
        // Ctrl-D takes the first one too: nothing is downloaded before the next question.
        let Some(a) = answer(ctx, &question)?.filter(|a| !a.is_empty()) else {
            writeln!(ctx.err)?;
            return Ok(first);
        };
        let picked = a.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
        if let Some(e) = picked.and_then(|i| offered.get(i)) {
            writeln!(ctx.err)?;
            return Ok(e);
        }
        writeln!(
            ctx.err,
            "{PAD}Please type a number from 1 to {}.",
            offered.len()
        )?;
    }
}

/// Asks once, for the download and the licences not accepted yet, then downloads. `None`: not
/// downloaded, and it said why.
fn get_model(
    ctx: &mut Ctx<'_>,
    yes: bool,
    mac: &Mac,
    entry: &Entry,
) -> Result<Option<Done>, CmdError> {
    let files = match models_cmd::files(ctx.list, ctx.engine, entry.id) {
        Ok(files) => files,
        Err(CmdError(why)) => {
            let bad = ctx.look.bad(&format!("Not downloaded: {why}"));
            say(ctx, PAD, &bad)?;
            return Ok(None);
        }
    };
    say(
        ctx,
        PAD,
        &format!(
            "utter downloads it once ({} GB are free), and uses it for your dictation.",
            mac.free_mb / 1024
        ),
    )?;
    let pending = models_cmd::pending(ctx.home, &files);
    if pending.is_empty() {
        writeln!(ctx.out)?;
        if !ask(ctx, "Download it?", yes)? {
            say(ctx, PAD, "Skipped.")?;
            return Ok(None);
        }
    } else {
        show_licences(ctx, &pending)?;
        if !ctx.interactive {
            say(
                ctx,
                PAD,
                &format!(
                    "Not downloaded: only you can accept a licence, at a terminal. Run\n`utter models download {}`, then `utter setup` again.",
                    entry.id
                ),
            )?;
            return Ok(None);
        }
        // Asked whatever `--yes` says (m12), and Return alone is no.
        if !accepts(ctx, "Accept the licences and download?")? {
            say(ctx, PAD, "Skipped.")?;
            return Ok(None);
        }
        models_cmd::accept(ctx.home, &files)?;
    }
    let mut speech = None;
    for e in &files {
        let label = if e.kind == Kind::Speech {
            "  Speech model"
        } else {
            "  Silence detector"
        };
        let result = models_cmd::fetch_one(ctx, e, label);
        if ctx.interactive {
            // The line is only of use while it runs.
            write!(ctx.err, "\r{:60}\r", "")?;
        }
        match result {
            Ok(done) => {
                speech.get_or_insert(done);
            }
            Err(CmdError(why)) => {
                let bad = ctx.look.bad(&format!("Not downloaded: {why}"));
                say(ctx, PAD, &bad)?;
                return Ok(None);
            }
        }
    }
    Ok(speech)
}

/// Shows the licences on the side the question is on, so that nobody accepts what they did
/// not see (as with `utter setup > setup.log`).
fn show_licences(ctx: &mut Ctx<'_>, pending: &[&Entry]) -> Result<(), CmdError> {
    let mut text = format!("\n{PAD}Its licences (utter does not redistribute it):\n");
    for e in pending {
        let what = if e.kind == Kind::Speech {
            "the speech model"
        } else {
            "the small part that finds silence"
        };
        let url = ctx.look.grey(e.licence_url);
        text += &format!("{PAD}  {}, for {what}\n{PAD}  {url}\n", e.licence);
    }
    if ctx.interactive {
        writeln!(ctx.err, "{text}")?;
    } else {
        writeln!(ctx.out, "{text}")?;
    }
    Ok(())
}

/// The answer to a question; `None` at the end of input (Ctrl-D).
fn answer(ctx: &mut Ctx<'_>, question: &str) -> Result<Option<String>, CmdError> {
    write!(ctx.err, "{question} ")?;
    ctx.err.flush()?;
    let mut answer = String::new();
    if ctx.input.read_line(&mut answer)? == 0 {
        writeln!(ctx.err)?;
        return Ok(None);
    }
    Ok(Some(answer.trim().to_lowercase()))
}

/// Asks a yes-or-no question whose answer defaults to yes; `--yes` answers it. The end of
/// input is no: only an empty line takes the default.
fn ask(ctx: &mut Ctx<'_>, question: &str, yes: bool) -> Result<bool, CmdError> {
    if yes {
        writeln!(ctx.err, "{PAD}{question} yes (--yes)")?;
        return Ok(true);
    }
    let a = answer(ctx, &format!("{PAD}{question} [Y/n]"))?;
    Ok(matches!(a.as_deref(), Some("" | "y" | "yes")))
}

/// Asks a yes-or-no question that needs a typed yes.
fn accepts(ctx: &mut Ctx<'_>, question: &str) -> Result<bool, CmdError> {
    let a = answer(ctx, &format!("{PAD}{question} [y/N]"))?;
    Ok(matches!(a.as_deref(), Some("y" | "yes")))
}

/// "Press Return to ..., or s to skip:": whether to go on.
fn go_on(ctx: &mut Ctx<'_>, question: &str) -> Result<bool, CmdError> {
    let a = answer(ctx, &format!("{DEEP}{question}"))?;
    Ok(matches!(a.as_deref(), Some("" | "y" | "yes")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::Look;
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

    /// A run with one model to offer.
    fn run(
        home: &UtterHome,
        answers: &str,
        interactive: bool,
        yes: bool,
        mac: Mac,
        service: bool,
    ) -> Run {
        run_with(&test_list(), home, answers, interactive, yes, mac, service)
    }

    /// A run with two models to offer: m-small and m-other.
    fn run_two(home: &UtterHome, answers: &str, interactive: bool, yes: bool) -> Run {
        let mut list = test_list();
        for e in list.iter_mut().filter(|e| e.kind == Kind::Speech) {
            e.in_setup = true;
        }
        run_with(&list, home, answers, interactive, yes, MAC, true)
    }

    fn run_with(
        list: &[Entry],
        home: &UtterHome,
        answers: &str,
        interactive: bool,
        yes: bool,
        mac: Mac,
        service: bool,
    ) -> Run {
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
                list,
                out: &mut out,
                err: &mut err,
                input: &mut input,
                interactive,
                base: Some(base),
                engine: "e",
                look: Look::PLAIN,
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
        assert_eq!(
            how_to(&home),
            "hold Right Option in any text field and speak."
        );
        home.ensure().expect("home");
        std::fs::write(
            home.config_file(),
            "dictation_key = \"fn\"\ndictation_mode = \"tap\"\n",
        )
        .expect("write");
        assert_eq!(
            how_to(&home),
            "tap Fn in any text field, speak, and tap it again."
        );
    }

    #[test]
    fn a_fresh_mac_is_set_up_step_by_step() {
        let (_d, home) = home();
        // Accept the licences and download? y. Start? yes (empty = yes).
        let r = run(&home, "y\n\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(home.clients_dir().join("cli.token").exists());
        assert_eq!(chosen(&home).as_deref(), Some("m-small"));
        assert_eq!(r.started, 1);
        // One question for the download, its licences and its use; the last one is the start.
        assert_eq!(r.err.matches('?').count(), 2, "{}", r.err);
        assert!(
            r.err.contains("Accept the licences and download? [y/N]"),
            "{}",
            r.err
        );
        for said in [
            "m-small",
            "uses it for your dictation",
            "✓ Downloaded, checked, and set as your model",
        ] {
            assert!(r.out.contains(said), "{said}: {}", r.out);
        }
        // Said only when something is wrong with them.
        for hidden in ["token", "Folder", "utter models use"] {
            assert!(!r.out.contains(hidden), "{hidden}: {}", r.out);
        }
        assert!(r.out.contains("Background Activity"), "{}", r.out);
        // Again: everything is in place; nothing asked but the start.
        let r = run(&home, "\n", true, false, MAC, true);
        r.result.expect("again");
        assert!(r.out.contains("✓ Already downloaded"), "{}", r.out);
        assert!(!r.err.contains("download"), "{}", r.err);
        assert!(r.out.contains("Setup done."), "{}", r.out);
    }

    #[test]
    fn a_model_is_picked_by_its_number() {
        let (_d, home) = home();
        // Two answers that are no model, then the second one; its licence; the start.
        let r = run_two(&home, "0\nx\n2\ny\n\n", true, false);
        r.result.expect("setup");
        assert_eq!(
            r.err.matches("Please type a number from 1 to 2.").count(),
            2
        );
        assert!(r.err.contains("Which one, 1 to 2? [1]"), "{}", r.err);
        assert!(r.err.contains("(recommended)"), "{}", r.err);
        assert_eq!(chosen(&home).as_deref(), Some("m-other"), "{}", r.out);
        // It stays: the next run does not ask again.
        let r = run_two(&home, "\n", true, false);
        assert!(!r.err.contains("Which one"), "{}", r.err);
        assert_eq!(chosen(&home).as_deref(), Some("m-other"));
    }

    #[test]
    fn return_alone_takes_the_recommended_model_but_no_licence() {
        let (_d, home) = home();
        let r = run_two(&home, "\ny\n\n", true, false);
        r.result.expect("setup");
        assert_eq!(chosen(&home).as_deref(), Some("m-small"));
        let (_d, home) = self::home();
        let r = run_two(&home, "\n\n\n", true, false);
        r.result.expect("setup");
        assert_eq!(chosen(&home), None, "{}", r.out);
    }

    #[test]
    fn yes_and_scripts_are_not_asked_which_model() {
        for (interactive, yes) in [(true, true), (false, true)] {
            let (_d, home) = home();
            let r = run_two(&home, "", interactive, yes);
            assert!(!r.err.contains("Which one"), "{}", r.err);
            assert!(r.out.contains("m-small"), "{}", r.out);
        }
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
            r.out.ends_with(
                "STILL TO DO\n  → utter models download m-small\n  → utter models use m-small\n  → utter enable\n"
            ),
            "{}",
            r.out
        );
    }

    #[test]
    fn the_licences_are_shown_where_the_question_is() {
        // As with `utter setup > setup.log`: only the question's side is on screen.
        let (_d, home) = home();
        let r = run(&home, "y\n\n", true, false, MAC, true);
        r.result.expect("setup");
        let question = r.err.find("Accept the licences").expect("asked");
        for said in ["Model Licence", "https://example.com/l", "MIT"] {
            let at = r.err.find(said);
            assert!(at.is_some_and(|at| at < question), "{said}: {}", r.err);
        }
    }

    #[test]
    fn a_missing_silence_detector_is_downloaded_again() {
        let (_d, home) = home();
        run(&home, "y\n\n", true, false, MAC, true)
            .result
            .expect("setup");
        let list = test_list();
        let vad = list
            .iter()
            .find(|e| e.kind == Kind::SilenceDetector)
            .expect("vad");
        std::fs::remove_file(home.models_dir().join(vad.file)).expect("remove");
        let r = run(&home, "\n\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(r.err.contains("Download it?"), "{}", r.err);
        assert!(utter_core::download::is_verified(&home, vad), "{}", r.out);
    }

    #[test]
    fn return_alone_does_not_accept_a_licence() {
        let (_d, home) = home();
        let r = run(&home, "\n\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(!home.models_dir().join("m-small.gguf").exists());
        assert!(!utter_core::licences::load(&utter_core::licences::path(&home)).has("m-small"));
        assert_eq!(chosen(&home), None);
    }

    #[test]
    fn a_model_already_downloaded_is_used_without_a_question() {
        let (_d, home) = home();
        run(&home, "y\nn\n", true, false, MAC, true)
            .result
            .expect("setup");
        std::fs::remove_file(home.config_file()).expect("no model chosen");
        // Only the start is asked.
        let r = run(&home, "n\n", true, false, MAC, true);
        r.result.expect("again");
        assert_eq!(chosen(&home).as_deref(), Some("m-small"));
        assert_eq!(r.err.matches('?').count(), 1, "{}", r.err);
        assert!(r.out.contains("set as your model"), "{}", r.out);
    }

    #[test]
    fn with_the_licences_accepted_only_the_download_is_asked() {
        let (_d, home) = home();
        home.ensure().expect("home");
        let mut accepted = utter_core::licences::Accepted::default();
        accepted.add("m-small");
        accepted.add("vad");
        utter_core::licences::save(&utter_core::licences::path(&home), &accepted).expect("lic");
        let r = run(&home, "\nn\n", true, false, MAC, true);
        r.result.expect("setup");
        assert!(r.err.contains("Download it? [Y/n]"), "{}", r.err);
        assert!(!r.err.contains("licences"), "{}", r.err);
        assert_eq!(chosen(&home).as_deref(), Some("m-small"));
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
        assert!(r.out.contains("Found on disk"), "{}", r.out);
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
        let r = run(&home, "y\n\n", true, false, MAC, true);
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
                .contains("→ utter models download m-small\n  → utter models use m-small"),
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
        assert!(r.out.contains("new token"), "{}", r.out);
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
        assert!(!r.out.contains("m-small"), "{}", r.out);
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
                    look: Look::PLAIN,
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
            assert!(r.asked.is_empty() && r.err.is_empty(), "{}", r.err);
            assert_eq!(r.out.matches("✓ Already allowed").count(), 3, "{}", r.out);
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
            assert_eq!(r.err.matches("or s to skip").count(), 3, "{}", r.err);
            assert_eq!(r.err.matches("Press Return when").count(), 3, "{}", r.err);
            for title in [
                "1 of 3  Input Monitoring",
                "2 of 3  Microphone",
                "3 of 3  Accessibility",
            ] {
                assert!(r.out.contains(title), "{title}: {}", r.out);
            }
            assert!(
                r.out.contains("Click Allow"),
                "the microphone's own window: {}",
                r.out
            );
            assert!(
                r.out.contains("full control of the user interface"),
                "L8: {}",
                r.out
            );
            assert_eq!(r.out.matches("✓ Allowed").count(), 3, "{}", r.out);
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
            // macOS shows its window only once per app: the address is there from the start.
            assert!(
                r.out.contains(utter_app::menu::Pane::InputMonitoring.url()),
                "{}",
                r.out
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
                r.err
                    .contains("Still off. Press Return to try again (2 of 3), or s to skip:"),
                "{}",
                r.err
            );
            assert!(!r.out.contains("after 3 tries"), "{}", r.out);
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
            assert!(r.err.contains("try again (3 of 3)"), "{}", r.err);
            assert!(!r.err.contains("4 of 3"), "{}", r.err);
            assert!(
                r.out
                    .contains("Still off after 3 tries. To try again: `utter setup`."),
                "{}",
                r.out
            );
            assert!(
                r.out.contains("3 of 3  Accessibility"),
                "the next one is still asked: {}",
                r.out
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
            assert!(!r.out.contains("If macOS shows a window"), "{}", r.out);
            assert!(
                r.err
                    .contains("Press Return to open System Settings, or s to skip:"),
                "{}",
                r.err
            );
            for text in [
                "Find utter in the list and switch it on",
                "your Mac password",
                "System & App Protection Override",
                "Recently Requested",
                "Click Choose Apps",
                "do not need Override System Protections",
                "Always",
            ] {
                assert!(r.out.contains(text), "{text}: {}", r.out);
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
                "s\n",
                true,
                true,
            );
            assert!(r.asked.is_empty());
            assert!(r.out.contains("Paste for you (optional)"), "{}", r.out);
            assert!(r.out.contains("you press ⌘V"), "{}", r.out);
            assert!(r.changed, "it works, by copying");
            assert!(r.left.is_empty(), "a choice, not a task: {:?}", r.left);
        }

        #[test]
        fn on_macos_27_3_pasting_still_off_after_three_tries_is_not_a_task() {
            let states = vec![Some(perms(Allowed, Allowed, Denied))];
            let r = run_on(true, states, "\n\n\n\n\n\n", true, true);
            assert_eq!(r.asked, vec![Perm::Accessibility; 3], "{}", r.err);
            assert!(r.out.contains("after 3 tries"), "{}", r.out);
            assert!(r.out.contains("you press ⌘V"), "{}", r.out);
            assert!(r.changed && r.left.is_empty(), "{:?}", r.left);
        }

        #[test]
        fn on_macos_27_3_the_steps_help_when_utter_is_not_in_the_list() {
            let states = vec![Some(perms(Allowed, Denied, Allowed))];
            let r = run_on(true, states, "\n\nn\n", true, true);
            assert!(r.out.contains("Not in the list? Click +"), "{}", r.out);
            assert!(r.out.contains("third is optional"), "{}", r.out);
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
            assert!(!r.out.contains("after 3 tries"), "{}", r.out);
        }

        #[test]
        fn a_refused_microphone_points_to_settings() {
            let r = run(vec![Some(perms(Denied, Allowed, Allowed))], "", true, true);
            assert!(r.asked.is_empty(), "macOS will not ask again");
            assert!(r.err.is_empty(), "{}", r.err);
            assert!(r.out.contains("Refused earlier"), "{}", r.out);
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
            assert!(r.asked.is_empty() && r.err.is_empty(), "{}", r.err);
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
                    look: Look::PLAIN,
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

        // Answers: accept the licences and download? y. Start? yes.
        const SETUP: &str = "y\n\n";

        #[test]
        fn permissions_come_before_the_model_and_the_start() {
            let (out, _, _) = go(Some(all(Allowed)), None, SETUP, false);
            let at = |text: &str| out.find(text).unwrap_or_else(|| panic!("{text}: {out}"));
            assert!(at("PERMISSIONS") < at("SPEECH MODEL"), "{out}");
            assert!(at("SPEECH MODEL") < at("START"), "{out}");
            assert!(at("START") < at("READY"), "{out}");
            assert!(out.lines().all(|l| l.chars().count() <= 80), "{out}");
        }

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
            let (out, _, _) = go(Some(copies), None, "s\ny\n\n", false);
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
                out.contains("STILL TO DO") && out.contains("utter restart"),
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
