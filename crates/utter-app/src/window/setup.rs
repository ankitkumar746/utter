//! The first-run setup in the window: Welcome, Permissions, Model, Try it (user, 2026-12-24:
//! the permissions come before the model). How far the user is ([`Progress`], kept in
//! `state/`), and what each step says ([`screen`]). What the steps do is behind
//! [`super::Daemon`], as for the settings pages.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use utter_core::config::{Config, DictationMode, Output};
use utter_core::models::{self, Entry};

use super::pages::mb;
use super::*;

/// How often one permission is asked for before setup goes on without it.
pub const MAX_TRIES: u32 = 3;

/// The file in the state folder; it is there only until setup is done.
pub const FILE: &str = "window-setup.json";
/// Read at most this much: the file is below two hundred bytes.
const MAX_BYTES: u64 = 4096;

/// What the buttons beside the models set. It is no setting: setup keeps it until the end.
pub const CHOOSE: &str = "setup.model";

/// The steps, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// What utter does.
    Welcome,
    /// What macOS must allow.
    Permissions,
    /// The speech model.
    Model,
    /// A first dictation.
    TryIt,
}

impl Step {
    /// Every step, in order.
    pub const ALL: [Step; 4] = [Step::Welcome, Step::Permissions, Step::Model, Step::TryIt];

    /// Its place, from 0.
    pub fn index(self) -> usize {
        self as usize
    }

    /// The next one.
    pub fn next(self) -> Option<Step> {
        Step::ALL.get(self.index() + 1).copied()
    }

    /// The one before.
    pub fn back(self) -> Option<Step> {
        Step::ALL.get(self.index().checked_sub(1)?).copied()
    }
}

impl Permission {
    /// The three, in setup's order.
    pub const ALL: [Permission; 3] = [Permission::Mic, Permission::Keys, Permission::Paste];
}

impl Grants {
    /// Nothing is known.
    pub const UNKNOWN: Grants = Grants {
        mic: Grant::Unknown,
        keys: Grant::Unknown,
        paste: Grant::Unknown,
    };

    /// macOS's answer for one of them.
    pub fn of(&self, what: Permission) -> Grant {
        match what {
            Permission::Mic => self.mic,
            Permission::Keys => self.keys,
            Permission::Paste => self.paste,
        }
    }

    /// Whether macOS allows it.
    pub fn allows(&self, what: Permission) -> bool {
        self.of(what) == Grant::Allowed
    }
}

/// How far one permission is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ask {
    /// How often it was asked for.
    pub tries: u32,
    /// The user goes on without it.
    pub later: bool,
}

/// What the user did in setup so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// The step on screen.
    pub step: Step,
    /// The permissions, in the order of [`Permission::ALL`].
    asks: [Ask; 3],
    /// The speech model picked here, by its ID.
    pub model: Option<&'static str>,
    /// The box about that model's licences is ticked.
    pub accepted: bool,
    /// The box about starting at login is ticked.
    pub login: bool,
    /// utter finished a dictation in the last step, and words arrived in its box.
    pub tried: bool,
}

/// What is kept of it: a new window starts with new tries, as `utter setup` does.
#[derive(Serialize, Deserialize)]
struct Saved {
    step: Step,
    later: Vec<Permission>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default = "yes")]
    login: bool,
}

/// The box about starting at login is ticked at first.
fn yes() -> bool {
    true
}

impl Default for Progress {
    fn default() -> Self {
        Progress {
            step: Step::Welcome,
            asks: [Ask::default(); 3],
            model: None,
            accepted: false,
            login: yes(),
            tried: false,
        }
    }
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE)
}

impl Progress {
    /// Where the last window left off; `None` without a file that can be read.
    pub fn load(state_dir: &Path) -> Option<Progress> {
        let bytes = utter_core::statefile::read_capped(&path(state_dir), MAX_BYTES).ok()?;
        let saved: Saved = serde_json::from_slice(&bytes).ok()?;
        let mut progress = Progress {
            step: saved.step,
            model: saved.model.and_then(|id| models::find(&id)).map(|e| e.id),
            login: saved.login,
            ..Progress::default()
        };
        for what in saved.later {
            progress.leave(what);
        }
        Some(progress)
    }

    /// Keeps the step for the next window.
    pub fn save(&self, state_dir: &Path) -> std::io::Result<()> {
        let saved = Saved {
            step: self.step,
            later: Permission::ALL
                .into_iter()
                .filter(|what| self.ask(*what).later)
                .collect(),
            model: self.model.map(Into::into),
            login: self.login,
        };
        let bytes = serde_json::to_vec(&saved).map_err(std::io::Error::other)?;
        utter_core::statefile::write_atomic(&path(state_dir), &bytes)
    }

    /// Setup is done: nothing is left to go on with.
    pub fn forget(state_dir: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(path(state_dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Whether setup is not done yet, as far as the file says.
    pub fn is_kept(state_dir: &Path) -> bool {
        path(state_dir).symlink_metadata().is_ok()
    }

    /// How far `what` is.
    pub fn ask(&self, what: Permission) -> Ask {
        self.asks[what as usize]
    }

    /// The user picks a speech model. Its licences are other ones, so they are accepted anew.
    pub fn choose(&mut self, model: &'static str) {
        if self.model != Some(model) {
            self.model = Some(model);
            self.accepted = false;
        }
    }

    /// `what` is asked for once more; `false` when that was done often enough.
    pub fn try_once_more(&mut self, what: Permission) -> bool {
        let ask = &mut self.asks[what as usize];
        if ask.tries >= MAX_TRIES {
            return false;
        }
        ask.tries += 1;
        ask.later = false;
        true
    }

    /// The user goes on without `what`; asked again, it has all its tries.
    pub fn leave(&mut self, what: Permission) {
        self.asks[what as usize] = Ask {
            tries: 0,
            later: true,
        };
    }

    /// The permission to deal with now: the first one neither allowed nor left.
    pub fn open(&self, grants: &Grants) -> Option<Permission> {
        Permission::ALL
            .into_iter()
            .find(|what| !grants.allows(*what) && !self.ask(*what).later)
    }

    /// The user is on their way to allow something, so macOS should be looked at again.
    pub fn is_waiting(&self, grants: &Grants) -> bool {
        self.step == Step::Permissions
            && Permission::ALL
                .into_iter()
                .any(|what| !grants.allows(what) && self.ask(what).tries > 0)
    }
}

/// What a look at the permissions with a fresh utter.app said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// Not back yet.
    Looking,
    /// It could not tell.
    Failed,
    /// What macOS allows.
    Grants(Grants),
}

/// What setup needs to know about this Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThisMac {
    /// utter can run on it (Apple Silicon).
    pub fits: bool,
    /// It has less memory than utter is made for.
    pub small: bool,
    /// Free space, in GB.
    pub free_gb: u64,
}

/// Everything setup's screens are made from, besides the rest of [`State`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    /// What the user did.
    pub progress: Progress,
    /// The Mac.
    pub mac: ThisMac,
    /// The permissions, looked at by a fresh utter.app.
    pub seen: Seen,
    /// The speech model to get.
    pub model: &'static str,
    /// It is on this Mac and checked, with the silence detector.
    pub ready: bool,
    /// A file with its name and size is on this Mac, not checked yet.
    pub found: bool,
    /// The download's last minutes, if that can be told.
    pub minutes: Option<u32>,
}

impl Setup {
    /// What macOS allows, as far as it is known.
    pub fn grants(&self) -> Grants {
        match self.seen {
            Seen::Grants(grants) => grants,
            Seen::Looking | Seen::Failed => Grants::UNKNOWN,
        }
    }

    /// Whether the step on screen is done, so that the user can go on. `dictation` is the
    /// setting with that name.
    pub fn may_go_on(&self, dictation: bool) -> bool {
        match self.progress.step {
            Step::Welcome => self.mac.fits,
            Step::Permissions => {
                !dictation
                    || match self.seen {
                        Seen::Looking => false,
                        // Nobody shall be stuck here because the look failed.
                        Seen::Failed => true,
                        Seen::Grants(grants) => self.progress.open(&grants).is_none(),
                    }
            }
            Step::Model => self.ready,
            Step::TryIt => true,
        }
    }

    /// Why `action` cannot be done now, whatever the screen offered: nothing is downloaded
    /// before the permissions step was passed and the licences were accepted.
    pub fn refuses(&self, action: Action, dictation: bool) -> Option<&'static str> {
        match action {
            Action::Next if !self.may_go_on(dictation) => Some("This step is not finished yet."),
            Action::Download(_) | Action::ChooseModel(_) if self.progress.step != Step::Model => {
                Some("The model comes after the permissions.")
            }
            // What was accepted are the licences of the model on screen.
            Action::Download(id) if !self.progress.accepted || id != self.model => {
                Some("Accept the licences first.")
            }
            _ => None,
        }
    }
}

/// One of setup's screens, or the steps for pasting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    /// Its parts, top to bottom.
    pub parts: Vec<Part>,
    /// The bar at the bottom.
    pub foot: Foot,
}

/// The bar at the bottom of a screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foot {
    /// Which step this is; `None` outside setup.
    pub step: Option<Step>,
    /// Small text in the middle.
    pub note: &'static str,
    /// The buttons at the right.
    pub buttons: Vec<Button>,
}

/// One part of a screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// utter's icon with a title and a text, in the middle.
    Hero(&'static str, &'static str),
    /// The title and what the step is about.
    Title(&'static str, String),
    /// Lines on the page itself.
    Lines(Vec<Line>),
    /// Lines on a rounded background; with `true` the one to look at now.
    Card(bool, Vec<Line>),
}

/// One line of a part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// What the lines below are about.
    Head {
        /// The tile at its left.
        tile: Tile,
        /// The name.
        title: String,
        /// A word beside it; `true` stands out.
        tag: Option<(&'static str, bool)>,
        /// More about it.
        text: String,
        /// How it is.
        state: Shown,
    },
    /// A text, with marks for [`layout::spans`].
    Text(String),
    /// The same with a sign.
    Sign(Mark, String),
    /// Words that are not the window's own, with a sign.
    Plain(Mark, String),
    /// Something utter waits for.
    Wait(String),
    /// What to do, one after the other.
    Numbered(Vec<&'static str>),
    /// Short hints.
    Hints(Vec<&'static str>),
    /// Small text.
    Fine(String),
    /// What did not work.
    Problem(String),
    /// Buttons side by side.
    Buttons(Vec<Button>),
    /// A text with a link after it.
    Link(&'static str, Button),
    /// Bold words at the left and more at the right.
    Pair(&'static str, String),
    /// How much is done, in percent.
    Bar(u8),
    /// A box to tick.
    Tick {
        /// What it is for.
        tick: Tick,
        /// Its words.
        title: &'static str,
        /// It is ticked.
        on: bool,
    },
    /// A speech model to pick.
    Model {
        /// Picks it.
        radio: Radio,
        /// Its name.
        title: &'static str,
        /// A word beside it.
        tag: Option<&'static str>,
        /// Its size, and what it can and cannot do.
        text: String,
    },
    /// The box for the first dictation.
    TryBox,
}

/// How a permission is, at the right of its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// Nothing to say.
    Nothing,
    /// Only a word.
    Word(&'static str),
    /// A sign and a word.
    Sign(Mark, &'static str),
    /// Something is going on.
    Busy(&'static str),
}

/// A box to tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// The licences are accepted.
    Licences,
    /// utter starts at login.
    Login,
}

impl Tick {
    /// What ticking it, or taking the tick away, does.
    pub fn action(self, on: bool) -> Action {
        match self {
            Tick::Licences => Action::Accept(on),
            Tick::Login => Action::AtLoginLater(on),
        }
    }
}

/// One step back.
const BACK: Button = Button::act("Back", Action::Back);

/// The button that goes on, grey while it cannot.
fn go_on(label: &'static str, action: Action, enabled: bool) -> Button {
    Button {
        enabled,
        look: if enabled { Look::Default } else { Look::Plain },
        ..Button::act(label, action)
    }
}

/// The screen for `setup`, which is in `facts`.
pub fn screen(facts: &Facts, setup: &Setup) -> Screen {
    let config = facts.settings.clone().unwrap_or_default();
    let s = Steps {
        facts,
        setup,
        config,
    };
    let (mut parts, note, buttons) = match setup.progress.step {
        Step::Welcome => s.welcome(),
        Step::Permissions => s.permissions(),
        Step::Model => s.model(),
        Step::TryIt => s.try_it(),
    };
    let mut wrong = Vec::new();
    if let Err(why) = &facts.settings {
        wrong.push(Line::Problem(format!(
            "The settings file has a mistake, which must be corrected first. {why}"
        )));
    }
    if let Some(problem) = &facts.problem {
        wrong.push(Line::Problem(format!(
            "That did not work. {}",
            problem.text
        )));
    }
    if !wrong.is_empty() {
        parts.insert(1.min(parts.len()), Part::Lines(wrong));
    }
    Screen {
        parts,
        foot: Foot {
            step: Some(setup.progress.step),
            note,
            buttons,
        },
    }
}

/// A step's parts, the note at the bottom and the buttons.
type Made = (Vec<Part>, &'static str, Vec<Button>);

struct Steps<'a> {
    facts: &'a Facts,
    setup: &'a Setup,
    /// The settings; the defaults if the file has a mistake.
    config: Config,
}

pub(super) fn tile_of(what: Permission) -> Tile {
    match what {
        Permission::Mic => ("mic", Tint::Orange),
        Permission::Keys => ("keyboard", Tint::Indigo),
        Permission::Paste => ("list.clipboard", Tint::Teal),
    }
}

impl Steps<'_> {
    fn continues(&self) -> Button {
        let may = self.setup.may_go_on(self.config.dictation);
        go_on("Continue", Action::Next, may)
    }

    fn welcome(&self) -> Made {
        let point = |symbol, tint, title: &str, text: &str| Line::Head {
            tile: (symbol, tint),
            title: title.into(),
            tag: None,
            text: text.into(),
            state: Shown::Nothing,
        };
        let mut lines = vec![
            point(
                "lock",
                Tint::Blue,
                "Your voice stays on this Mac",
                "The speech model runs here. No account, no cloud. Nothing you say is sent \
                 anywhere.",
            ),
            point(
                "mic",
                Tint::Orange,
                "The mic is on only while you dictate",
                "macOS shows an orange dot in the menu bar whenever it is on.",
            ),
            point(
                "globe",
                Tint::Grey,
                "Online only when you ask",
                "utter uses the internet for two things: to download its speech model, and to \
                 look for a new version when you click the button. Nothing on the internet can \
                 connect to utter.",
            ),
        ];
        if !self.setup.mac.fits {
            lines = vec![Line::Sign(
                Mark::Warn,
                "**utter cannot run on this Mac.** It needs Apple Silicon (M1 or later).".into(),
            )];
        } else if self.setup.mac.small {
            lines.push(Line::Sign(
                Mark::Warn,
                "utter is made for Macs with 8 GB of memory or more. On this one, close other \
                 apps while it works."
                    .into(),
            ));
        }
        let parts = vec![
            Part::Hero(
                "Welcome to utter",
                "Hold a key, speak, let go.\nutter types what you said, wherever your cursor is.",
            ),
            Part::Lines(lines),
        ];
        let note = "utter understands English for now.";
        (parts, note, vec![self.continues()])
    }

    fn permissions(&self) -> Made {
        let title = Part::Title(
            "Allow utter in macOS",
            "macOS protects your mic and keyboard. Only you can allow these, one at a time. \
             utter opens the right place each time, and ticks each one off when it is done."
                .into(),
        );
        let buttons = vec![BACK, self.continues()];
        if !self.config.dictation {
            let off = "**Dictation is off** in your settings, so utter needs nothing here. You \
                       can turn it on later in Settings, on the Dictation page.";
            let part = Part::Card(false, vec![Line::Sign(Mark::Good, off.into())]);
            return (vec![title, part], "", buttons);
        }
        let grants = self.setup.grants();
        let open = match self.setup.seen {
            Seen::Looking => None,
            _ => self.setup.progress.open(&grants),
        };
        let mut parts = vec![title];
        for what in Permission::ALL {
            parts.push(self.card(what, &grants, open == Some(what)));
        }
        if let Some((mark, text)) = self.verdict(&grants, open) {
            parts.push(Part::Card(false, vec![Line::Sign(mark, text.into())]));
        }
        (parts, "", buttons)
    }

    /// What it all means, once every permission was dealt with.
    fn verdict(&self, grants: &Grants, open: Option<Permission>) -> Option<(Mark, &'static str)> {
        if self.setup.seen == Seen::Failed {
            return Some((
                Mark::Warn,
                "**utter could not look at its permissions.** You can go on. Later, **Run Check** \
                 on the About page of Settings shows them.",
            ));
        }
        if open.is_some() || self.setup.seen == Seen::Looking {
            return None;
        }
        let needed = grants.allows(Permission::Mic) && grants.allows(Permission::Keys);
        Some(match (needed, grants.allows(Permission::Paste)) {
            (true, true) => (
                Mark::Good,
                "**All three are allowed.** You can change any of these later in System Settings.",
            ),
            (true, false) => (
                Mark::Good,
                "**That is all utter needs.** You can allow pasting later in Settings, under \
                 Privacy & History.",
            ),
            (false, _) => (
                Mark::Warn,
                "**Dictation will not work yet.** You can go on, and allow the rest later in \
                 Settings, under Privacy & History.",
            ),
        })
    }

    /// One permission.
    fn card(&self, what: Permission, grants: &Grants, open: bool) -> Part {
        let ask = self.setup.progress.ask(what);
        let refused = matches!(grants.of(what), Grant::Denied | Grant::Restricted);
        let left = ask.later && !grants.allows(what);
        let state = match (grants.of(what), self.setup.seen) {
            (_, Seen::Looking) => Shown::Busy("Looking"),
            (Grant::Allowed, _) => Shown::Sign(Mark::Good, "Allowed"),
            _ if ask.later && what == Permission::Paste => Shown::Sign(Mark::Left, "Skipped"),
            _ if ask.later => Shown::Sign(Mark::Left, "Later"),
            _ if ask.tries > 0 && !(what == Permission::Mic && refused) => {
                Shown::Busy("Waiting for you")
            }
            _ => Shown::Word("Not yet"),
        };
        let needed = ("Needed", true);
        let (title, tag, text) = match what {
            Permission::Mic => (
                "Microphone",
                needed,
                if left {
                    "Left for later. Without it utter cannot hear you, so you cannot dictate."
                } else {
                    "So utter can hear you while you dictate."
                },
            ),
            Permission::Keys => (
                "Input Monitoring",
                needed,
                if left {
                    "Left for later. Without it utter does not notice your key, so you cannot \
                     dictate."
                } else {
                    "So utter notices when you press the key for dictating."
                },
            ),
            Permission::Paste => (
                "Paste for you",
                ("Optional", false),
                if left {
                    "Skipped. utter will copy your words, and you press ⌘V to paste them."
                } else {
                    "So your words land at the cursor. Without it, utter copies them and you \
                     press ⌘V."
                },
            ),
        };
        let mut lines = vec![Line::Head {
            tile: tile_of(what),
            title: title.into(),
            tag: Some(tag),
            text: text.into(),
            state,
        }];
        if left {
            let label = match what {
                Permission::Paste => "Allow It After All…",
                _ => "Allow It Now…",
            };
            lines.push(Line::Buttons(vec![Button::small(
                label,
                Action::SetUp(what),
            )]));
        } else if open {
            lines.extend(match what {
                Permission::Mic => mic_lines(ask, refused),
                Permission::Keys => self.keys_lines(ask),
                Permission::Paste => paste_lines(self.facts.state.chosen_apps),
            });
            if ask.tries >= MAX_TRIES {
                lines.push(Line::Text(
                    "**That was the third time.** Still off? You can go on without it and try \
                     again later."
                        .into(),
                ));
            } else if what == Permission::Paste && ask.tries > 0 {
                lines.push(Line::Wait("Waiting for you in System Settings.".into()));
            }
            lines.push(Line::Buttons(self.card_buttons(what, ask, refused)));
        }
        Part::Card(open, lines)
    }

    fn keys_lines(&self, ask: Ask) -> Vec<Line> {
        if ask.tries == 0 {
            return vec![Line::Text(
                "**What it allows:** an app with Input Monitoring can see key presses. utter asks \
                 macOS only about keys such as Option and Command. For every other key it sees a \
                 count, never which key. It does not record what you type."
                    .into(),
            )];
        }
        let first = if self.facts.state.chosen_apps {
            "In System Settings, switch"
        } else {
            "If macOS shows a window first, click **Open System Settings** in it. Then switch"
        };
        vec![Line::Wait(format!(
            "{first} on **utter** in the Input Monitoring list. macOS asks for your Mac \
             password. Not in the list? Click **+** and pick utter in Applications. If macOS \
             offers Quit & Reopen, choose **Later** in that window."
        ))]
    }

    fn card_buttons(&self, what: Permission, ask: Ask, refused: bool) -> Vec<Button> {
        let first = match what {
            Permission::Mic if !refused => "Allow Microphone…",
            Permission::Keys if !self.facts.state.chosen_apps => "Allow Input Monitoring…",
            _ => "Open System Settings",
        };
        let again = match what {
            Permission::Mic if !refused => "Ask Again",
            _ => "Open It Again",
        };
        let leave = match what {
            _ if ask.tries >= MAX_TRIES => "Go On Without It",
            Permission::Paste => "Skip, I Will Paste Myself",
            _ => "Later",
        };
        let mut buttons = Vec::new();
        if ask.tries == 0 {
            buttons.push(Button {
                look: Look::Default,
                ..Button::act(first, Action::SetUp(what))
            });
        } else if ask.tries < MAX_TRIES {
            buttons.push(Button::act(again, Action::SetUp(what)));
        }
        buttons.push(Button::act(leave, Action::Later(what)));
        buttons
    }

    fn model(&self) -> Made {
        let setup = self.setup;
        let title = Part::Title(
            "Get the speech model",
            "The model is what turns your voice into text. It is downloaded once and kept on \
             this Mac. You can change it later in Settings."
                .into(),
        );
        let entry = models::find(setup.model);
        let disk = (self.facts.state.disk.iter())
            .find(|(id, _)| *id == setup.model)
            .map_or(Disk::Missing, |(_, disk)| *disk);
        let mut parts = vec![title];
        if matches!(disk, Disk::Getting(_) | Disk::Checking) {
            parts.push(Part::Card(
                false,
                vec![Line::Head {
                    tile: ("cpu", Tint::Purple),
                    title: entry.map_or(setup.model, |e| e.name).into(),
                    tag: None,
                    text: entry.map(|e| e.about.to_owned()).unwrap_or_default(),
                    state: Shown::Nothing,
                }],
            ));
        } else {
            parts.push(Part::Card(false, self.choices()));
        }
        let size = entry.map_or(0, |e| e.size);
        match disk {
            Disk::Getting(done) => {
                parts.push(downloading(done, size, setup.minutes));
                return (parts, "", vec![BACK, self.continues()]);
            }
            Disk::Checking => {
                parts.push(Part::Card(
                    false,
                    vec![Line::Wait(
                        "**Checking the file…** utter makes sure that it is exactly the one it \
                         expects."
                            .into(),
                    )],
                ));
                return (parts, "", vec![BACK, self.continues()]);
            }
            Disk::Missing | Disk::Here => {}
        }
        if setup.ready {
            parts.push(Part::Card(
                false,
                vec![Line::Sign(
                    Mark::Good,
                    "**The model is on this Mac, and checked.** utter starts when you click \
                     Continue."
                        .into(),
                )],
            ));
            return (parts, "", vec![BACK, self.continues()]);
        }
        parts.push(Part::Lines(vec![Line::Sign(
            if setup.found { Mark::Good } else { Mark::Safe },
            if setup.found {
                "**A file of this model is on this Mac already.** utter checks it first, and \
                 downloads it again only if it is damaged."
            } else {
                "It comes from huggingface.co over a secure connection. utter checks that the \
                 file is exactly the one it expects before it is ever used."
            }
            .into(),
        )]));
        parts.push(licences(entry, setup.progress.accepted));
        parts.push(Part::Lines(vec![Line::Fine(format!(
            "You have {} GB free.",
            setup.mac.free_gb
        ))]));
        let label = match (&self.facts.problem, setup.found) {
            (Some(_), _) => "Try Again",
            (None, true) => "Check the File",
            (None, false) => "Download",
        };
        let get = go_on(
            label,
            Action::Download(setup.model),
            setup.progress.accepted,
        );
        (parts, "", vec![BACK, get])
    }

    /// The models to pick from: those that setup offers, and the one in use.
    fn choices(&self) -> Vec<Line> {
        let setup = self.setup;
        super::pages::speech_models()
            .filter(|e| e.in_setup || e.id == setup.model)
            .map(|e| {
                let here = self.facts.state.disk.contains(&(e.id, Disk::Here));
                let place = if here { "on this Mac" } else { "to download" };
                Line::Model {
                    radio: Radio {
                        key: CHOOSE,
                        value: e.id.into(),
                        on: e.id == setup.model,
                    },
                    title: e.name,
                    tag: (e == models::default_model()).then_some("Recommended"),
                    text: format!(
                        "{} {place}, about {} of memory while in use.\n{}",
                        mb(e.size),
                        mb(u64::from(e.memory_mb) * 1_000_000),
                        e.about
                    ),
                }
            })
            .collect()
    }

    /// The model is not ready for the first dictation: there is no box yet, only why.
    fn not_yet(&self) -> Option<&'static str> {
        let state = &self.facts.state;
        match (state.run, &state.unready) {
            _ if self.setup.progress.tried => None,
            (Run::Changing(_), _) => Some("utter is starting…"),
            (Run::Running { .. }, Some(Unready::Loading)) => {
                Some("utter is getting the speech model ready. This can take half a minute.")
            }
            (Run::Running { .. }, Some(Unready::Checking { long: false, .. })) => Some(
                "utter is checking the speech model. This usually takes less than half a minute.",
            ),
            (Run::Running { .. }, Some(Unready::Checking { long: true, .. })) => {
                Some("Your Mac seems busy. The check is taking longer than usual.")
            }
            _ => None,
        }
    }

    fn try_it(&self) -> Made {
        let key = self.config.dictation_key.name();
        let taps = self.config.dictation_mode == DictationMode::Tap;
        let title = Part::Title(
            "Try it now",
            if taps {
                format!(
                    "Click in the box. Tap the **{key}** key, say a sentence, then tap it again."
                )
            } else {
                format!("Click in the box. Hold the **{key}** key, say a sentence, then let go.")
            },
        );
        let progress = &self.setup.progress;
        let hints: Vec<&str> = if progress.tried {
            vec![
                "utter lives in the menu bar, at the top of the screen.",
                "Another key, or tap instead of hold? Both are in Settings, which open after \
                 this.",
            ]
        } else if taps {
            vec!["The first dictation waits a few seconds while the model loads."]
        } else {
            vec![
                "A quick tap does nothing. That is on purpose, so the key still works for typing.",
                "The first dictation waits a few seconds while the model loads.",
            ]
        };
        let mut parts = match self.not_yet() {
            Some(why) => vec![
                Part::Title(
                    "Almost ready",
                    "You can try your first dictation here as soon as the speech model is ready."
                        .into(),
                ),
                Part::Lines(vec![Line::Wait(why.into())]),
            ],
            None => vec![
                title,
                Part::Lines(vec![Line::TryBox]),
                Part::Lines(self.ready_lines()),
                Part::Lines(vec![Line::Hints(hints)]),
            ],
        };
        parts.push(Part::Card(
            false,
            vec![
                Line::Tick {
                    tick: Tick::Login,
                    title: "Start utter when I log in",
                    on: progress.login,
                },
                Line::Fine(
                    "macOS shows a one-time “Background Activity” notice. That notice is \
                         about this."
                        .into(),
                ),
            ],
        ));
        // Never grey: without the mic, for example, there is nothing to try yet.
        let done = Button {
            look: if progress.tried {
                Look::Default
            } else {
                Look::Plain
            },
            ..Button::act("Done", Action::Next)
        };
        (parts, "", vec![BACK, done])
    }

    /// The user set utter to copy the words, never to type them.
    fn only_copies(&self) -> bool {
        self.config.dictation_output == Output::Clipboard
    }

    /// What happens to the words in the box, for which utter needs no permission, and then in
    /// other apps.
    fn where_words_go(&self) -> String {
        if self.only_copies() {
            return "It copies your words. Press ⌘V to paste them here.".into();
        }
        let here = "Your words appear here by themselves";
        match self.elsewhere() {
            Some(elsewhere) => format!("{here}. {elsewhere}"),
            None if self.facts.state.chosen_apps => {
                format!("{here}, and in the apps you allowed.")
            }
            None => format!("{here}."),
        }
    }

    /// What is different in other apps while utter may not paste there.
    fn elsewhere(&self) -> Option<&'static str> {
        let paste = self.facts.state.grants.of(Permission::Paste);
        (!matches!(paste, Grant::Unknown | Grant::Allowed)).then_some(
            "**In other apps, press ⌘V yourself:** utter may not paste there yet, so it only \
             copies your words.",
        )
    }

    /// Whether utter is ready for the first dictation, and what will happen.
    fn ready_lines(&self) -> Vec<Line> {
        let state = &self.facts.state;
        if self.setup.progress.tried {
            let text = "**It works.** Try another sentence, or click Done.";
            let text = match self.elsewhere() {
                Some(elsewhere) if !self.only_copies() => format!("{text} {elsewhere}"),
                _ => text.into(),
            };
            return vec![Line::Sign(Mark::Good, text)];
        }
        match (state.run, &state.unready) {
            (Run::Stopped, _) => {
                return vec![
                    Line::Sign(Mark::Warn, "**utter is not running.**".into()),
                    Line::Buttons(vec![Button::small("Start utter", Action::Start)]),
                ];
            }
            (Run::Running { .. }, Some(Unready::Trouble(why))) => {
                return vec![Line::Plain(Mark::Warn, why.clone())];
            }
            // The others are told in `not_yet`.
            _ => {}
        }
        if !self.config.dictation {
            let text = "Dictation is off. You can turn it on in Settings, on the Dictation page.";
            return vec![Line::Sign(Mark::Warn, text.into())];
        }
        let no = |what| !matches!(state.grants.of(what), Grant::Unknown | Grant::Allowed);
        let missing = match (no(Permission::Mic), no(Permission::Keys)) {
            (true, true) => Some("the mic and Input Monitoring are"),
            (true, false) => Some("the mic is"),
            (false, true) => Some("Input Monitoring is"),
            (false, false) => None,
        };
        let (mark, text) = match missing {
            Some(what) => (
                Mark::Warn,
                format!(
                    "**You cannot dictate yet:** {what} not allowed. Go back to change that, or \
                     do it later in Settings, under Privacy & History."
                ),
            ),
            None => (
                Mark::Good,
                format!("**utter is ready.** {}", self.where_words_go()),
            ),
        };
        vec![Line::Sign(mark, text)]
    }
}

fn mic_lines(ask: Ask, refused: bool) -> Vec<Line> {
    if refused {
        // macOS asks only once; after "Don't Allow" only Settings can change it.
        return vec![Line::Text(
            "macOS asks only once, and the answer was no. In System Settings, find **utter** in \
             the Microphone list and switch it on."
                .into(),
        )];
    }
    if ask.tries > 0 {
        return vec![Line::Wait(
            "macOS shows a small window. Click **Allow** in it.".into(),
        )];
    }
    vec![Line::Text(
        "**What it allows:** recording sound. utter records only while you dictate, and the \
         orange dot in the menu bar shows it."
            .into(),
    )]
}

/// How to let utter paste. On macOS 27.3 and later (`chosen_apps`) macOS shows no window for
/// it, and the user picks the apps.
fn paste_lines(chosen_apps: bool) -> Vec<Line> {
    if chosen_apps {
        return vec![
            Line::Text(
                "utter puts your words on the clipboard and presses ⌘V for you. To press a key in \
                 another app, macOS asks which apps utter may control."
                    .into(),
            ),
            Line::Numbered(vec![
                "Click **Open System Settings** below. The page is called **System & App \
                 Protection Override**.",
                "Click **+** and pick **utter** under Recently Requested. Not there? Click \
                 **Choose App…** and pick it in Applications.",
                "Click **Choose Apps**. You do not need Override System Protections.",
                "Add the apps you dictate into, such as Notes, Mail or your browser, and set each \
                 one to **Always**. With **Ask First**, utter can only copy your words.",
            ]),
            Line::Text(
                "**What it allows:** in the apps you add, utter may press keys and click. utter \
                 presses ⌘V, once per dictation. Only if you turn on Quick actions does it also \
                 press ⌘Z, when you ask it to take your words back. In every other app it copies \
                 your words and you press ⌘V. You can add more apps later."
                    .into(),
            ),
        ];
    }
    vec![
        Line::Text(
            "utter puts your words on the clipboard and presses ⌘V for you. macOS calls this \
             **Accessibility**."
                .into(),
        ),
        Line::Numbered(vec![
            "Click **Open System Settings** below. If macOS shows a window first, click **Open \
             System Settings** in it.",
            "Switch on **utter** in the Accessibility list. macOS asks for your Mac password.",
        ]),
        Line::Text(
            "**What it allows:** an app with Accessibility may press keys and click in every app. \
             utter presses ⌘V, once per dictation. Only if you turn on Quick actions does it also \
             press ⌘Z, when you ask it to take your words back."
                .into(),
        ),
    ]
}

/// The steps for pasting, for the Privacy & History page. Its first button opens System
/// Settings, its second one closes the steps.
pub fn paste_steps(facts: &Facts) -> Screen {
    let mut lines = vec![Line::Head {
        tile: tile_of(Permission::Paste),
        title: "Paste for you".into(),
        tag: Some(("Optional", false)),
        text: "So your words land at the cursor.".into(),
        state: Shown::Nothing,
    }];
    lines.extend(paste_lines(facts.state.chosen_apps));
    Screen {
        parts: vec![Part::Lines(lines)],
        foot: Foot {
            step: None,
            note: "",
            buttons: vec![
                Button::new("Close", Press::Answer(false), Look::Plain),
                Button::new("Open System Settings", Press::Answer(true), Look::Default),
            ],
        },
    }
}

fn downloading(done: u32, size: u64, minutes: Option<u32>) -> Part {
    let percent = u64::from(done) * 100_000_000 / size.max(1);
    let left = match minutes {
        None => String::new(),
        Some(0 | 1) => " · about 1 minute left".into(),
        Some(n) => format!(" · about {n} minutes left"),
    };
    Part::Card(
        false,
        vec![
            Line::Pair("Downloading…", format!("{done} of {}{left}", mb(size))),
            Line::Bar(percent.min(100) as u8),
            Line::Text(
                "Keep this window open: closing it stops the download. A file that is not \
                 complete is never used."
                    .into(),
            ),
            Line::Buttons(vec![Button::small("Cancel", Action::StopDownload)]),
        ],
    )
}

/// The licences to accept.
fn licences(entry: Option<&'static Entry>, accepted: bool) -> Part {
    let silence = entry.and_then(|e| models::silence_for(models::LIST, e));
    let link = |what, e: &'static Entry| {
        let link = Action::Open(Link::ModelLicence(e.id));
        Line::Link(what, Button::new(e.licence, Press::Act(link), Look::Link))
    };
    let mut lines = vec![Line::Tick {
        tick: Tick::Licences,
        title: "I accept the licences",
        on: accepted,
    }];
    lines.extend(entry.map(|e| link("The speech model:", e)));
    lines.extend(silence.map(|e| link("The small part that finds silence:", e)));
    // The one thing to do here before the download.
    Part::Card(!accepted, lines)
}
