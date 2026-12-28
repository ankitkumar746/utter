//! What utter's window shows (the page, its rows, their controls) and what a click does.
//! What is outside the settings file is behind [`Daemon`]: `utter window` brings the real one.
//! Plain Rust, tested without a Mac session; `macos/window.rs` draws it. The window is its
//! own short-lived process: it reads and writes `config.toml`, as `utter config` does, and
//! the running utter applies the change.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use utter_core::clients::{ClientName, ClientStore};
use utter_core::config::{
    Config, ConfigError, ConfigProblem, DictationKey, DictationMode, SetError, parse_config,
    read_settings_text, set_setting, setting, value_text,
};
use utter_core::models;
use utter_core::paths::UtterHome;
use utter_core::words::{self, Words, WordsError};

use crate::menu::{self, Choice};
use crate::permissions::Grant;

pub mod layout;
pub mod open;
mod pages;
pub mod recording;
#[cfg(test)]
mod recording_tests;
pub mod removal;
pub mod screen;
pub mod setup;
#[cfg(test)]
mod setup_tests;
#[cfg(test)]
mod tests;
pub mod trial;
#[cfg(test)]
mod words_tests;

pub use pages::{Sheet, source_folder, uninstall_sheet, update_lines, view};

/// How often the settings file and utter's state are read again.
const POLL: Duration = Duration::from_secs(1);

/// The pages in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// State, start at login, feedback.
    General,
    /// The trigger key and live words.
    Dictation,
    /// Files that become text.
    Recordings,
    /// The word list.
    Words,
    /// The speech model.
    Model,
    /// Permissions and history.
    Privacy,
    /// Updates, checks, uninstall.
    About,
    /// Settings hardly anyone needs.
    Advanced,
}

/// A coloured tile's colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    /// Light grey.
    Grey,
    /// Darker grey.
    Slate,
    /// Indigo.
    Indigo,
    /// Purple.
    Purple,
    /// Blue.
    Blue,
    /// Green.
    Green,
    /// Orange.
    Orange,
    /// Teal.
    Teal,
    /// Red.
    Red,
}

/// A white symbol (an SF Symbols name) on a coloured tile.
pub type Tile = (&'static str, Tint);

impl Section {
    /// Every section, in the sidebar's order.
    pub const ALL: [Section; 8] = [
        Section::General,
        Section::Dictation,
        Section::Recordings,
        Section::Words,
        Section::Model,
        Section::Privacy,
        Section::About,
        Section::Advanced,
    ];

    /// Its name, in the sidebar and above the page.
    pub fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Dictation => "Dictation",
            Section::Recordings => "Recordings",
            Section::Words => "Words",
            Section::Model => "Model",
            Section::Privacy => "Privacy & History",
            Section::About => "About",
            Section::Advanced => "Advanced",
        }
    }

    /// Its word in `utter window --page`.
    pub fn word(self) -> &'static str {
        match self {
            Section::General => "general",
            Section::Dictation => "dictation",
            Section::Recordings => "recordings",
            Section::Words => "words",
            Section::Model => "model",
            Section::Privacy => "privacy",
            Section::About => "about",
            Section::Advanced => "advanced",
        }
    }

    /// The section with this [`Section::word`].
    pub fn from_word(word: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.word() == word)
    }

    /// Its tile in the sidebar.
    pub fn tile(self) -> Tile {
        match self {
            Section::General => ("slider.horizontal.3", Tint::Grey),
            Section::Dictation => ("mic", Tint::Indigo),
            Section::Recordings => ("waveform", Tint::Orange),
            Section::Words => ("text.book.closed", Tint::Teal),
            Section::Model => ("cpu", Tint::Purple),
            Section::Privacy => ("checkmark.shield", Tint::Blue),
            Section::About => ("info.circle", Tint::Slate),
            Section::Advanced => ("gearshape", Tint::Grey),
        }
    }
}

/// Whether utter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    /// Running.
    Running {
        /// The speech model is in memory.
        model_loaded: bool,
    },
    /// Not running.
    Stopped,
    /// Between the two, because the user asked.
    Changing(Change),
}

/// What utter is being made to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Start.
    Start,
    /// Stop.
    Stop,
    /// Stop and start.
    Restart,
}

/// Why a running utter does not transcribe now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unready {
    /// It is starting, or getting the model ready.
    Loading,
    /// Something is wrong; its own words.
    Trouble(String),
}

/// A speech model's file on this Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disk {
    /// Not here.
    Missing,
    /// Being downloaded: this many MB so far.
    Getting(u32),
    /// The file is being compared with the one utter knows.
    Checking,
    /// Here and checked.
    Here,
}

/// What macOS lets utter do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grants {
    /// The mic.
    pub mic: Grant,
    /// Input Monitoring: seeing the trigger key.
    pub keys: Grant,
    /// Pressing ⌘V.
    pub paste: Grant,
}

/// One of the [`Grants`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// The mic.
    Mic,
    /// Input Monitoring.
    Keys,
    /// Pasting.
    Paste,
}

/// A kept dictation.
#[derive(Clone, PartialEq, Eq)]
pub struct Kept {
    /// Which one it is, for [`Action::Copy`]; no other ever gets this number.
    pub number: usize,
    /// What was said, safe to show.
    pub text: String,
    /// When, for people.
    pub when: String,
}

/// Shows the size only, never the text.
impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Kept([{} chars])", self.text.chars().count())
    }
}

/// The last check for a new version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// None yet.
    NotAsked,
    /// Going on now.
    Asking,
    /// This is the newest version; checked at this time of day.
    Newest(String),
    /// GitHub could not be reached.
    NoAnswer,
    /// GitHub answered without a version.
    NotSaid,
    /// This newer version is out.
    Out(String),
}

/// The last check of utter for problems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkup {
    /// None yet.
    NotRun,
    /// Going on now.
    Running,
    /// What it found.
    Done {
        /// What is wrong or worth knowing, problems first.
        found: Vec<Found>,
        /// How many other checks were fine.
        fine: usize,
    },
}

/// Something `utter doctor` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// What it is about.
    pub title: &'static str,
    /// It must be fixed; otherwise it is only worth knowing.
    pub problem: bool,
    /// What was found.
    pub text: String,
    /// How to fix it.
    pub fix: Option<String>,
}

/// What the window knows about the running utter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// Whether it runs.
    pub run: Run,
    /// Why it cannot transcribe, if it runs and cannot.
    pub unready: Option<Unready>,
    /// The version of the running utter, if that is another build than this window.
    pub other_build: Option<String>,
    /// Whether it starts at login.
    pub at_login: bool,
    /// The time of day at which the model unloads by itself, if utter says so.
    pub unloads_at: Option<String>,
    /// The speech models' files, by model ID; one not listed is missing.
    pub disk: Vec<(&'static str, Disk)>,
    /// The permissions.
    pub grants: Grants,
    /// The kept dictations, newest first.
    pub history: Vec<Kept>,
    /// The last check for a new version.
    pub update: Update,
    /// The last check for problems.
    pub checkup: Checkup,
    /// macOS lets the user pick the apps utter may paste in (27.3 and later).
    pub chosen_apps: bool,
    /// The first-run setup, while it is not done: the window then shows its steps instead
    /// of the settings.
    pub setup: Option<setup::Setup>,
    /// Uninstalling, once the user asked for it: the window then shows nothing else.
    pub removal: Option<removal::Removal>,
    /// The recording on the Recordings page, once one was chosen.
    pub recording: Option<recording::Recording>,
}

/// Something only the service code can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// `utter start`.
    Start,
    /// `utter stop`.
    Stop,
    /// `utter restart`.
    Restart,
    /// `utter enable`.
    LoginOn,
    /// `utter disable`.
    LoginOff,
    /// `utter cancel`: takes the model out of memory.
    Unload,
    /// `utter models use`: transcribes with this model from now on.
    UseModel(&'static str),
    /// Downloads this model; its licence was accepted.
    Download(&'static str),
    /// Gives up the download.
    StopDownload,
    /// Deletes this model's file.
    RemoveModel(&'static str),
    /// Helps the user to allow this in macOS.
    SetUp(Permission),
    /// Puts the kept dictation with this [`Kept::number`] on the clipboard.
    Copy(usize),
    /// Deletes the kept dictations.
    ClearHistory,
    /// Asks GitHub for the newest version.
    CheckForUpdate,
    /// Puts the lines that update utter on the clipboard.
    CopyUpdateLines,
    /// Opens Terminal.
    OpenTerminal,
    /// Looks for problems, as `utter doctor` does.
    CheckUp,
    /// Opens a page in the browser.
    Open(Link),
    /// Removes utter, and its signing keychain if `keychain`.
    Uninstall {
        /// The box about the keychain was ticked.
        keychain: bool,
    },
    /// The Recordings page: what its buttons do with the recording on it.
    Recording(recording::Order),
    /// Setup: does what belongs to the end of this step, and goes to the next one.
    Next,
    /// Setup: goes one step back.
    Back,
    /// Setup: goes on without this permission.
    Later(Permission),
    /// Setup: the box about the model's licences was ticked, or the tick taken away.
    Accept(bool),
    /// Setup: the same for starting at login, which happens when setup is done.
    AtLoginLater(bool),
    /// Setup: words arrived in the box of the last step, from utter or from anywhere else.
    Tried,
}

/// A page on the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// What the newest version changes.
    Changes,
    /// The guide.
    Guide,
    /// The source code.
    Source,
    /// utter's licence.
    Licence,
    /// The licence of the model with this ID.
    ModelLicence(&'static str),
}

/// The running utter, as the window sees it. Called on the window's worker thread.
pub trait Daemon: Send {
    /// Its state now.
    fn state(&self) -> State;
    /// Does `action`, or starts it if it takes long; `Err` is shown to the user.
    fn act(&mut self, action: Action) -> Result<(), String>;
    /// Puts this file on the Recordings page, in the place of the one there.
    fn open_recording(&mut self, file: PathBuf) -> Result<(), String> {
        let _ = file;
        Err("utter cannot open recordings here.".into())
    }
    /// Why something that [`Daemon::act`] started did not work, told once.
    fn failure(&mut self) -> Option<String> {
        None
    }
}

/// Something that did not work, in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The setting it is about.
    pub key: Option<String>,
    /// What to tell the user.
    pub text: String,
}

/// Everything a page is made from.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    /// The settings, or what is wrong with the file.
    pub settings: Result<Config, String>,
    /// The running utter.
    pub state: State,
    /// utter's folder, for people.
    pub folder: String,
    /// The folder this build was made in, for people.
    pub source: String,
    /// The apps that may use utter.
    pub apps: Vec<ClientName>,
    /// The word list, or what is wrong with its file.
    pub words: Result<Words, String>,
    /// Goes up when a pair was put on the word list.
    pub added: u32,
    /// The pair being entered on the Words page. Only the window knows it: the worker's facts
    /// have an empty one, until [`Facts::keep_draft`].
    pub draft: words::Entry,
    /// Why the last change did not work.
    pub problem: Option<Problem>,
    /// Goes up when the user's changes were dealt with: controls then show these facts,
    /// whatever was typed.
    pub answers: u32,
}

/// The key of a [`Problem`] with the word list.
pub(crate) const WORDS: &str = "words";

impl Facts {
    /// Takes over what was being entered in `before`, unless it is on the list now.
    pub fn keep_draft(&mut self, before: &Facts) {
        let words::Entry { heard, typed } = &before.draft;
        let heard = as_said(heard);
        let listed = self.added != before.added
            && self.words.as_ref().is_ok_and(|w| {
                w.find(heard)
                    .is_some_and(|e| e.heard == heard && e.typed == typed.trim())
            });
        if !listed {
            self.draft = before.draft.clone();
        }
        // Dismissed by typing on; the worker does not know.
        if self.answers == before.answers && before.problem.is_none() {
            self.forget_words_problem();
        }
    }

    fn forget_words_problem(&mut self) {
        self.problem.take_if(|p| p.key.as_deref() == Some(WORDS));
    }

    /// The user entered `pair` so far: a problem with an earlier one is over.
    pub fn enter(&mut self, pair: words::Entry) {
        self.draft = pair;
        self.forget_words_problem();
    }
}

/// One of the two sides of a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// What utter hears.
    Heard,
    /// What it types.
    Typed,
}

impl Side {
    /// What goes in its field, for the field itself and for VoiceOver.
    pub fn name(self) -> &'static str {
        match self {
            Side::Heard => "How utter hears it",
            Side::Typed => "The right word",
        }
    }
}

/// The first side of `pair` that is still empty.
pub fn missing(pair: &words::Entry) -> Option<Side> {
    let empty = |text: &str| text.trim().is_empty();
    if empty(&pair.typed) {
        Some(Side::Typed)
    } else {
        empty(&pair.heard).then_some(Side::Heard)
    }
}

/// `heard` without the full stop that utter puts after a word dictated into its field: with it,
/// the pair would only count at the end of a sentence.
pub(crate) fn as_said(heard: &str) -> &str {
    let heard = heard.trim();
    let said = heard.trim_end_matches(['.', ',', '!', '?', '…', '。', '，', '！', '？']);
    // Of "..." nothing would be left.
    if said.is_empty() { heard } else { said }
}

/// The part of the Words page where a pair is entered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWord {
    /// What was entered so far.
    pub pair: words::Entry,
    /// Adds it, or replaces the one on the list.
    pub button: Button,
    /// What that would do, or why it cannot be done. Without marks: it has the user's words.
    pub hint: String,
    /// The hint says what is wrong.
    pub problem: bool,
}

/// What pressing a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// Asks the service code.
    Act(Action),
    /// Shows the settings file in Finder.
    ShowFile,
    /// Shows the word list's file in Finder.
    ShowWords,
    /// Puts the pair that was entered on the word list.
    AddWord,
    /// Takes the pair of its row off the word list.
    RemoveWord,
    /// Puts the Advanced page's settings back to their defaults.
    Reset,
    /// Answers the uninstall sheet: go ahead, or not.
    Answer(bool),
    /// Asks for a file for the Recordings page.
    ChooseRecording,
    /// Asks for the folder recordings' texts are saved in.
    ChooseFolder,
    /// Closes the window.
    Quit,
}

/// How a button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// A push button.
    Plain,
    /// A lower push button.
    Small,
    /// A push button with red text.
    Danger,
    /// The one Return presses.
    Default,
    /// Grey text with an arrow.
    More,
    /// Text in the accent colour.
    Link,
}

/// A push button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Button {
    /// What it says.
    pub label: &'static str,
    /// What it does.
    pub press: Press,
    /// How it looks.
    pub look: Look,
    /// Whether it can be pressed.
    pub enabled: bool,
}

/// What a switch turns on and off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// Start at login.
    Login,
    /// The `true`/`false` setting with this key.
    Setting(&'static str),
    /// The same, the other way round: on writes `false`.
    Not(&'static str),
}

/// A number setting with its field and stepper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Number {
    /// The setting.
    pub key: String,
    /// The row's title.
    pub title: String,
    /// Its value.
    pub value: u32,
    /// The smallest value.
    pub min: u32,
    /// The largest value.
    pub max: u32,
    /// What one click on the stepper adds.
    pub step: u32,
    /// The word after it.
    pub unit: &'static str,
}

/// A small round sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// A tick on green.
    Good,
    /// An exclamation mark on yellow.
    Warn,
    /// A minus on red.
    Gone,
    /// A minus on grey.
    Left,
    /// A lock on green: a promise about safety, not something done.
    Safe,
}

/// What is at the right of a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Nothing.
    Nothing,
    /// Push buttons, side by side.
    Buttons(Vec<Button>),
    /// An on/off switch.
    Switch {
        /// What it switches.
        switch: Switch,
        /// Whether it is on.
        on: bool,
    },
    /// A number field with a stepper.
    Number(Number),
    /// A pop-up menu.
    PopUp {
        /// The setting.
        key: &'static str,
        /// Its choices.
        choices: Vec<Choice>,
    },
    /// A sign and a word or two.
    Badge(Mark, String),
    /// Something is going on.
    Spinner,
    /// How much is done, in percent, as wide as the row, which has nothing else.
    Bar(u8),
}

/// The round button at the left of a row that is one choice of several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Radio {
    /// The setting.
    pub key: &'static str,
    /// The value it sets.
    pub value: String,
    /// Whether it is the one in use.
    pub on: bool,
}

/// How a row's title looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Title {
    /// Plain.
    Plain,
    /// Bold, with a radio button beside it and not in the row's middle.
    Bold,
    /// On one line, cut at the end.
    OneLine,
}

/// The small text under a row's title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sub {
    /// A sentence or two, on as many lines as needed, with marks for [`layout::spans`].
    Text(String),
    /// The same without marks, for words that are not the window's own.
    Plain(String),
    /// A path, on one line, cut in the middle.
    Path(String),
    /// Lines to copy into Terminal, in a box.
    Code(&'static str),
}

/// One row of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The tile at its left.
    pub tile: Option<Tile>,
    /// The radio button at its left.
    pub radio: Option<Radio>,
    /// What it is about.
    pub title: String,
    /// How that looks.
    pub look: Title,
    /// More about it.
    pub sub: Option<Sub>,
    /// Why the last change to its setting did not work.
    pub problem: Option<String>,
    /// Its control.
    pub control: Control,
    /// Whether the control can be used.
    pub enabled: bool,
}

/// One part of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// Rows on one rounded background, with an optional title above.
    Group {
        /// The title.
        title: Option<&'static str>,
        /// The rows.
        rows: Vec<Row>,
    },
    /// Sentences on one rounded background, each with its sign.
    Points(Vec<(Mark, String)>),
    /// The word list's pairs, on one rounded background.
    Words(Vec<words::Entry>),
    /// Two fields and a button for one more pair.
    NewWord(NewWord),
    /// A recording's text, in paragraphs.
    Text(Vec<Arc<str>>),
    /// utter's icon, name and version.
    App,
    /// Small text on the page itself.
    Note {
        /// What it says.
        text: String,
        /// It reports a problem.
        problem: bool,
        /// A button at its right.
        button: Option<Button>,
    },
}

/// A page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The title above it.
    pub title: &'static str,
    /// Its parts, top to bottom.
    pub items: Vec<Item>,
}

/// The state at the bottom of the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// The dot is green, else grey.
    pub running: bool,
    /// The first line.
    pub title: &'static str,
    /// The second line.
    pub detail: &'static str,
}

/// Everything the window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The page at the right.
    pub page: Page,
    /// The bottom of the sidebar.
    pub status: Status,
}

/// `path` as people write it: `~` for their home folder.
pub fn short_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Writes `bytes` to `file`, which must not be there yet, readable only by the user.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn write_new(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    // `create_new` never follows a link.
    options.write(true).create_new(true).mode(0o600);
    options.open(file)?.write_all(bytes)
}

/// What the user did to a control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    /// Pressed a button.
    Press(Press),
    /// Turned a switch on or off.
    Switch(Switch, bool),
    /// Entered a number or used its stepper.
    Number {
        /// The field.
        number: Number,
        /// What it says now.
        text: String,
    },
    /// Chose from a pop-up menu, or one of several radio buttons.
    Choice {
        /// The setting.
        key: &'static str,
        /// Its new value, as TOML or plain.
        value: String,
    },
    /// Entered a pair for the word list.
    AddWord(words::Entry),
    /// Took the pair with this left side off the list.
    RemoveWord(String),
    /// Chose or dropped this file for the Recordings page.
    Recording(PathBuf),
    /// Chose this folder for recordings' texts.
    Folder(PathBuf),
}

/// Work for the worker thread ([`serve`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// Write a setting.
    Set {
        /// The setting.
        key: String,
        /// Its new value, as people write it.
        value: String,
    },
    /// Tell the user why their change was not made.
    Refuse(Problem),
    /// Put the settings of the Advanced page back to their defaults.
    Reset,
    /// Ask the running utter.
    Act(Action),
    /// Show the settings file in Finder.
    ShowFile,
    /// Show the word list's file in Finder.
    ShowWords,
    /// Put this pair on the word list.
    AddWord(words::Entry),
    /// Take the pair with this left side off it.
    RemoveWord(String),
    /// Put this file on the Recordings page.
    Recording(PathBuf),
    /// Only put the controls back to what is true.
    Refresh,
    /// Whether the user can see the window (not while it is covered or in the Dock).
    Watch(bool),
    /// utter.app was opened while the window is open: utter runs from then on.
    Opened,
}

/// A value without the quotes TOML puts around words.
fn plain_value(value: &str) -> String {
    value.trim_matches('"').to_owned()
}

/// What a click asks for.
pub fn job(click: Click) -> Job {
    match click {
        Click::Press(Press::Act(action)) => Job::Act(action),
        Click::Press(Press::ShowFile) => Job::ShowFile,
        Click::Press(Press::Reset) => Job::Reset,
        Click::Press(Press::ShowWords) => Job::ShowWords,
        Click::AddWord(pair) => Job::AddWord(words::Entry {
            heard: as_said(&pair.heard).to_owned(),
            typed: pair.typed,
        }),
        Click::RemoveWord(heard) => Job::RemoveWord(heard),
        Click::Recording(file) => Job::Recording(file),
        Click::Folder(folder) => folder_job(&folder),
        // The window itself does these, or knows what they are about.
        Click::Press(
            Press::Answer(_)
            | Press::Quit
            | Press::AddWord
            | Press::RemoveWord
            | Press::ChooseRecording
            | Press::ChooseFolder,
        ) => Job::Refresh,
        Click::Switch(Switch::Login, true) => Job::Act(Action::LoginOn),
        Click::Switch(Switch::Login, false) => Job::Act(Action::LoginOff),
        Click::Switch(Switch::Setting(key), on) => Job::Set {
            key: key.to_owned(),
            value: on.to_string(),
        },
        Click::Switch(Switch::Not(key), on) => Job::Set {
            key: key.to_owned(),
            value: (!on).to_string(),
        },
        // Not just a setting: the file is checked first.
        Click::Choice {
            key: "model",
            value,
        } => match models::find(&plain_value(&value)) {
            Some(entry) => Job::Act(Action::UseModel(entry.id)),
            None => Job::Refresh,
        },
        Click::Choice { key, value } => Job::Set {
            key: key.to_owned(),
            value: plain_value(&value),
        },
        Click::Number { number, text } => match text.trim().parse::<u32>() {
            Ok(n) if (number.min..=number.max).contains(&n) => Job::Set {
                key: number.key,
                value: n.to_string(),
            },
            _ => Job::Refuse(Problem {
                text: format!(
                    "“{}” takes a whole number from {} to {}.",
                    number.title, number.min, number.max
                ),
                key: Some(number.key),
            }),
        },
    }
}

/// Saves recordings' texts in `folder` from now on.
fn folder_job(folder: &Path) -> Job {
    let key = recording::FOLDER.to_owned();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match folder.to_str() {
        // A setting's value has no spaces around it.
        Some(name) if name.trim() == name => Job::Set {
            key,
            value: short_path(folder, home.as_deref()),
        },
        _ => Job::Refuse(Problem {
            key: Some(key),
            text: "utter cannot write this folder’s name in its settings file. Choose another."
                .into(),
        }),
    }
}

/// Something to ask before a click is acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// The menu's own window about "Paste live".
    PasteLive,
    /// A question with two answers.
    Alert(Alert),
    /// The sheet that lists what uninstalling removes.
    Uninstall,
    /// The sheet with the steps that let utter paste.
    PasteSteps,
}

/// A question with two answers, the second one Cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    /// The question.
    pub title: String,
    /// What would happen.
    pub text: String,
    /// The first answer.
    pub yes: &'static str,
    /// It takes something away, so Return does not choose it.
    pub danger: bool,
}

/// What to ask before acting on `click`, if anything.
pub fn question(click: &Click, facts: &Facts) -> Option<Question> {
    let alert = |title: String, text: String, yes, danger| {
        Some(Question::Alert(Alert {
            title,
            text,
            yes,
            danger,
        }))
    };
    // Setup's screens say all of this themselves.
    if facts.state.setup.is_some() {
        return None;
    }
    match click {
        Click::Choice { key, value } => {
            let now = facts.settings.as_ref().ok()?.dictation_live;
            // The menu's values have TOML's quotes.
            let value = format!("\"{}\"", plain_value(value));
            menu::needs_paste_window(key, &value, now).then_some(Question::PasteLive)
        }
        Click::Press(Press::Reset) => alert(
            "Put the Advanced settings back to their defaults?".into(),
            "This changes every setting on this page, and each app’s wait. Your settings on \
             the other pages stay as they are."
                .into(),
            "Reset",
            true,
        ),
        Click::Press(Press::Act(Action::ClearHistory)) => alert(
            "Delete your kept dictations?".into(),
            "Their text and their recordings are deleted from this Mac. This cannot be undone."
                .into(),
            "Delete",
            true,
        ),
        Click::Press(Press::Act(Action::RemoveModel(id))) => {
            let entry = models::find(id)?;
            alert(
                format!("Remove “{id}”?"),
                format!(
                    "This frees {} on this Mac. You can download it again at any time.",
                    pages::mb(entry.size)
                ),
                "Remove",
                true,
            )
        }
        Click::Press(Press::Act(Action::Download(id))) => {
            let entry = models::find(id)?;
            // As in `utter models download`: it comes with every model.
            let silence = models::LIST
                .iter()
                .find(|e| e.kind == models::Kind::SilenceDetector)
                .map(|e| {
                    format!(
                        "\n\nWith it comes the small part that finds silence ({}), under the {} \
                         licence: {}",
                        pages::mb(e.size),
                        e.licence,
                        e.licence_url
                    )
                });
            alert(
                format!("Download “{id}”?"),
                format!(
                    "{} from huggingface.co. To use it you must accept its licence, the {}, \
                     which you can read at {}{}",
                    pages::mb(entry.size),
                    entry.licence,
                    entry.licence_url,
                    silence.unwrap_or_default()
                ),
                "Accept and Download",
                false,
            )
        }
        // Before the user looks for a file; one that was dropped asks the same.
        Click::Press(Press::ChooseRecording) | Click::Recording(_) => {
            recording::replacing(facts.state.recording.as_ref()).map(Question::Alert)
        }
        Click::Press(Press::Act(Action::Uninstall { .. })) => Some(Question::Uninstall),
        Click::Press(Press::Act(Action::SetUp(Permission::Paste))) => Some(Question::PasteSteps),
        _ => None,
    }
}

fn settings(file: &Path) -> Result<Config, String> {
    let text = read_settings_text(file).map_err(|_| "config.toml cannot be read".to_owned())?;
    parse_config(&text).map_err(|e| e.detail())
}

/// The apps with a key to utter, and those with a wait of their own in the settings.
fn known_apps(file: &Path, config: Option<&Config>) -> Vec<ClientName> {
    let store = file
        .parent()
        .map(|home| ClientStore::new(&UtterHome::at(home)));
    let mut names = store.and_then(|s| s.list().ok()).unwrap_or_default();
    names.extend(
        config
            .iter()
            .flat_map(|c| c.clients.keys())
            .filter_map(|n| n.parse().ok()),
    );
    // utter's own dictations go by this name and never wait.
    names.retain(|n| n.as_str() != utter_core::clients::RESERVED);
    names.sort();
    names.dedup();
    names
}

/// The worker thread: does the jobs in order, reads the settings file and utter's state
/// again every second, and calls `show` at the start, after jobs, and when something
/// changed. Returns when the window has gone and every job it left is done.
pub fn serve(
    jobs: &Receiver<Job>,
    file: &Path,
    mut daemon: impl Daemon,
    show_file: &mut dyn FnMut(&Path),
    show: &mut dyn FnMut(Facts),
) {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let folder = file.parent().unwrap_or(Path::new("."));
    let folder = short_path(folder, home.as_deref());
    let source = short_path(source_folder(), home.as_deref());
    let words_file = UtterHome::at(file.parent().unwrap_or(Path::new("."))).words_file();
    let look = |daemon: &dyn Daemon, problem: Option<Problem>, answers: u32, added: u32| {
        let settings = settings(file);
        Facts {
            apps: known_apps(file, settings.as_ref().ok()),
            settings,
            state: daemon.state(),
            folder: folder.clone(),
            source: source.clone(),
            problem,
            answers,
            words: words::load(&words_file).map_err(|e| e.to_string()),
            added,
            draft: words::Entry::default(),
        }
    };
    let mut facts = look(&daemon, None, 0, 0);
    show(facts.clone());
    let mut removing = false;
    let mut watched = true;
    loop {
        // Setup and uninstalling go on beside System Settings, which may cover the window.
        // So does a recording, which the user may look at beside other windows.
        let recording = facts.state.recording.as_ref();
        let under_way = recording.is_some_and(recording::Recording::is_moving);
        let idle =
            !watched && !under_way && facts.state.setup.is_none() && facts.state.removal.is_none();
        let next = if idle {
            jobs.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            jobs.recv_timeout(POLL)
        };
        let mut next = match next {
            Ok(job) => Some(job),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // Not something the user did to a control: it answers nothing.
        loop {
            match next {
                Some(Job::Watch(now)) => watched = now,
                Some(Job::Opened) => {
                    watched = true;
                    if is_stopped(&daemon.state()) {
                        next = Some(Job::Act(Action::Start));
                        break;
                    }
                }
                _ => break,
            }
            next = jobs.try_recv().ok();
        }
        let (mut problem, mut answers) = (facts.problem.clone(), facts.answers);
        let mut added = facts.added;
        if next.is_some() {
            problem = None;
            answers = answers.wrapping_add(1);
        }
        // Every waiting job first: showing the file between two quick clicks on one switch
        // would flip it back and forth.
        while let Some(job) = next {
            // Whoever uses the window sees it, whatever macOS said last.
            watched = true;
            let done = match job {
                // A number that was still being typed, for example, must not make utter's
                // folder again.
                _ if removing => Ok(()),
                Job::Set { key, value } => {
                    set(file, &key, &value).map_err(|text| (Some(key), text))
                }
                Job::Refuse(p) => Err((p.key, p.text)),
                Job::Reset => reset(file).map_err(|text| (None, text)),
                Job::Act(action) => {
                    let done = daemon.act(action);
                    removing = matches!(action, Action::Uninstall { .. }) && done.is_ok();
                    done.map_err(|text| (None, text))
                }
                Job::ShowFile => {
                    show_file(file);
                    Ok(())
                }
                Job::ShowWords => {
                    show_file(&words_file);
                    Ok(())
                }
                Job::AddWord(pair) => words::add(&words_file, &pair.heard, &pair.typed)
                    .map(|_| added = added.wrapping_add(1))
                    .map_err(|e| (Some(WORDS.to_owned()), words_problem(&e))),
                Job::Recording(file) => daemon.open_recording(file).map_err(|text| (None, text)),
                // One that is gone already is fine.
                Job::RemoveWord(heard) => words::remove(&words_file, &heard)
                    .map(|_| ())
                    .map_err(|e| (Some(WORDS.to_owned()), words_problem(&e))),
                Job::Refresh => Ok(()),
                Job::Watch(now) => {
                    watched = now;
                    Ok(())
                }
                Job::Opened if is_stopped(&daemon.state()) => {
                    daemon.act(Action::Start).map_err(|text| (None, text))
                }
                Job::Opened => Ok(()),
            };
            if let Err((key, text)) = done {
                // The first one: a later change that worked must not hide it.
                problem.get_or_insert(Problem { key, text });
            }
            next = jobs.try_recv().ok();
        }
        if let Some(text) = daemon.failure() {
            problem.get_or_insert(Problem { key: None, text });
        }
        let now = look(&daemon, problem, answers, added);
        // It may not have started after all.
        removing = now.state.removal.is_some();
        if now != facts {
            facts = now;
            show(facts.clone());
        }
    }
}

/// Whether opening utter.app should start utter. Setup starts it itself, at its end.
fn is_stopped(state: &State) -> bool {
    state.run == Run::Stopped && state.setup.is_none() && state.removal.is_none()
}

/// Why the word list was not changed.
fn words_problem(e: &WordsError) -> String {
    format!("Your word list was not changed: {e}.")
}

/// The app in the name of a wait setting.
fn app_of(key: &str) -> Option<ClientName> {
    let name = key
        .strip_prefix("clients.")?
        .strip_suffix(".wait_seconds")?;
    name.parse().ok()
}

/// A setting's value now, as people write it.
fn value_now(config: &Config, key: &str) -> Option<String> {
    match app_of(key) {
        Some(app) => Some(config.wait_of(&app).as_secs().to_string()),
        None => config.value_of(key),
    }
}

/// Writes one setting, unless it has that value already.
fn set(file: &Path, key: &str, value: &str) -> Result<(), String> {
    let config = settings(file)?;
    if value_now(&config, key).as_deref() == Some(value) {
        return Ok(());
    }
    // As in the menu: a tap on fn also opens the emoji picker.
    let taps = config.dictation_mode == DictationMode::Tap;
    let with_fn = config.dictation_key == DictationKey::Fn;
    if (key == "dictation_key" && value == DictationKey::Fn.as_str() && taps)
        || (key == "dictation_mode" && value == DictationMode::Tap.as_str() && with_fn)
    {
        return Err("fn works with “Hold while speaking” only.".into());
    }
    let text = match setting(key) {
        Some(s) => value_text(s, value)?,
        None => value.to_owned(),
    };
    set_setting(file, key, &text).map_err(|e| match e {
        SetError::Invalid(p) => format!("The settings file has a mistake. {}", p.detail()),
        SetError::WouldBreak(p) if p.key.as_deref() == Some("memory_limit_mb") => format!(
            "“{}” (now {} MB) must stay above “{}” (now {} MB).",
            pages::MOST_MEMORY,
            config.memory_limit_mb,
            pages::NORMAL_MEMORY,
            config.memory_target_mb
        ),
        // Two lines for one setting, for example: the file sets it in another way.
        SetError::WouldBreak(ConfigError {
            kind: ConfigProblem::Syntax,
            ..
        })
        | SetError::NotOnlyThis(_) => "The settings file is laid out in a way utter cannot \
                                       change safely. Change it in the file."
            .into(),
        SetError::WouldBreak(p) => format!("utter does not take this value. {}", p.detail()),
        SetError::Io(e) => format!("The settings file could not be changed ({e})."),
    })
}

/// The Advanced page's settings, besides each app's wait.
pub const ADVANCED: [&str; 9] = [
    "idle_unload_active_percent",
    "use_hints",
    "memory_target_mb",
    "memory_limit_mb",
    "log_level",
    "log_max_files",
    "log_max_size_mb",
    "max_connections",
    "max_queued",
];

/// Puts the Advanced page's settings back to their defaults.
fn reset(file: &Path) -> Result<(), String> {
    let config = settings(file)?;
    let default = Config::default();
    let mut keys = ADVANCED.map(str::to_owned).to_vec();
    if config.memory_limit_mb <= default.memory_target_mb {
        // The limit first: it must be above the target at every step.
        keys.sort_by_key(|k| k != "memory_limit_mb");
    }
    for name in config.clients.keys().filter_map(|n| n.parse().ok()) {
        keys.push(utter_core::config::wait_key(&name));
    }
    for key in keys {
        let value = value_now(&default, &key).unwrap_or_default();
        set(file, &key, &value)?;
    }
    Ok(())
}
