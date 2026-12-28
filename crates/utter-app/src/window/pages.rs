//! What each page of the window says, from the facts. Texts may mark **bold** words and
//! `code` (see [`super::layout::spans`]); a user's own words are never put in such a text.

use std::path::Path;
use std::sync::LazyLock;

use utter_core::config::{Config, DictationMode, LogLevel, MAX_WAIT_SECONDS, Output, wait_key};
use utter_core::models::{self, Entry};
use utter_daemon::app_status::DictationSettings;

use super::*;

/// The titles of the two memory settings, which must fit together.
pub(super) const NORMAL_MEMORY: &str = "Normal memory";
pub(super) const MOST_MEMORY: &str = "Most memory";

/// This build's version.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The folder this build was made in.
pub fn source_folder() -> &'static Path {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"));
    app.ancestors().nth(2).unwrap_or(app)
}

/// The line that updates utter, for Terminal: in the folder this build was made in. Each
/// part runs only if the one before it worked.
pub fn update_lines() -> &'static str {
    static LINES: LazyLock<String> = LazyLock::new(|| lines_for(source_folder()));
    &LINES
}

/// [`update_lines`] for the source folder `source`.
pub(super) fn lines_for(source: &Path) -> String {
    let quoted = source.display().to_string().replace('\'', r"'\''");
    format!("cd '{quoted}' && git pull && ./install.sh")
}

impl Row {
    pub(super) fn new(title: impl Into<String>, control: Control) -> Row {
        Row {
            tile: None,
            radio: None,
            title: title.into(),
            look: Title::Plain,
            sub: None,
            problem: None,
            control,
            enabled: true,
        }
    }

    pub(super) fn sub(self, text: impl Into<String>) -> Row {
        Row {
            sub: Some(Sub::Text(text.into())),
            ..self
        }
    }

    pub(super) fn tile(self, symbol: &'static str, tint: Tint) -> Row {
        Row {
            tile: Some((symbol, tint)),
            ..self
        }
    }

    pub(super) fn enabled(self, enabled: bool) -> Row {
        Row { enabled, ..self }
    }

    /// The setting it changes.
    fn key(&self) -> Option<&str> {
        match &self.control {
            Control::Number(n) => Some(&n.key),
            Control::PopUp { key, .. }
            | Control::Switch {
                switch: Switch::Setting(key) | Switch::Not(key),
                ..
            } => Some(key),
            _ => None,
        }
    }
}

impl Button {
    pub(super) const fn new(label: &'static str, press: Press, look: Look) -> Button {
        Button {
            label,
            press,
            look,
            enabled: true,
        }
    }

    /// A push button for `action`.
    pub(super) const fn act(label: &'static str, action: Action) -> Button {
        Button::new(label, Press::Act(action), Look::Plain)
    }

    /// A lower one.
    pub(super) const fn small(label: &'static str, action: Action) -> Button {
        Button::new(label, Press::Act(action), Look::Small)
    }
}

pub(super) fn one(button: Button) -> Control {
    Control::Buttons(vec![button])
}

pub(super) fn group(title: impl Into<Option<&'static str>>, rows: Vec<Row>) -> Item {
    Item::Group {
        title: title.into(),
        rows,
    }
}

pub(super) fn note(text: impl Into<String>) -> Item {
    Item::Note {
        text: text.into(),
        problem: false,
        button: None,
    }
}

pub(super) fn trouble(text: String) -> Item {
    Item::Note {
        text,
        problem: true,
        button: None,
    }
}

/// The window for `facts` with `section` chosen.
pub fn view(facts: &Facts, section: Section) -> View {
    let (title, detail) = match facts.state.run {
        Run::Running { model_loaded } => (
            "utter is running",
            match &facts.state.unready {
                Some(Unready::Trouble(_)) => "It cannot transcribe",
                Some(Unready::Loading) => "Getting ready…",
                None if model_loaded => "Model loaded",
                None => "Model not loaded",
            },
        ),
        Run::Stopped => ("utter is stopped", "Dictation is off"),
        Run::Changing(change) => (
            match change {
                Change::Start => "utter is starting…",
                Change::Stop => "utter is stopping…",
                Change::Restart => "utter is restarting…",
            },
            "Dictation is off",
        ),
    };
    let trouble_now = matches!(facts.state.unready, Some(Unready::Trouble(_)));
    let status = Status {
        running: matches!(facts.state.run, Run::Running { .. }) && !trouble_now,
        title,
        detail,
    };
    let config = facts.settings.clone().unwrap_or_default();
    let p = Pages {
        facts,
        config,
        usable: facts.settings.is_ok(),
    };
    let mut items = match section {
        Section::General => p.general(status),
        Section::Dictation => p.dictation(),
        Section::Recordings => recording::page(&facts.state, &p.config, p.usable),
        Section::Words => p.words(),
        Section::Model => p.model(status),
        Section::Privacy => p.privacy(),
        Section::About => p.about(),
        Section::Advanced => p.advanced(),
    };
    if let Some(problem) = &facts.problem
        && !show_at_its_row(&mut items, problem)
    {
        items.insert(0, trouble(format!("That did not work. {}", problem.text)));
    }
    // These pages have no settings; that of recordings shows some once it has a recording.
    let without = match section {
        Section::About | Section::Words => true,
        Section::Recordings => facts.state.recording.is_none(),
        _ => false,
    };
    if let (Err(why), false) = (&facts.settings, without) {
        items.insert(
            0,
            trouble(format!(
                "The settings file has a mistake, so settings cannot be changed here. {why}"
            )),
        );
    }
    View {
        page: Page {
            title: match section {
                Section::Words => "Words (Beta)",
                _ => section.title(),
            },
            items,
        },
        status,
    }
}

/// Puts `problem` on the row of its setting; whether there is one.
fn show_at_its_row(items: &mut [Item], problem: &Problem) -> bool {
    let Some(key) = &problem.key else {
        return false;
    };
    if key == WORDS {
        let form = items.iter_mut().find_map(|item| match item {
            Item::NewWord(new) => Some(new),
            _ => None,
        });
        return form
            .map(|new| {
                new.hint.clone_from(&problem.text);
                new.problem = true;
            })
            .is_some();
    }
    let row = items
        .iter_mut()
        .filter_map(|item| match item {
            Item::Group { rows, .. } => Some(rows),
            _ => None,
        })
        .flatten()
        .find(|row| row.key() == Some(key.as_str()));
    match row {
        Some(row) => {
            row.problem = Some(problem.text.clone());
            true
        }
        None => false,
    }
}

/// The languages of a model, in words. The model itself is shown by its real name (user,
/// 2026-12-24).
pub(super) fn languages(entry: &Entry) -> String {
    let names = entry.languages.iter().map(|code| match *code {
        "en" => "English",
        other => other,
    });
    names.collect::<Vec<_>>().join(", ")
}

/// A size as people read it: "731 MB", "1.2 GB".
pub(super) fn mb(bytes: u64) -> String {
    let mb = bytes / 1_000_000;
    if mb < 1000 {
        return format!("{mb} MB");
    }
    let gb = format!("{:.1}", mb as f64 / 1000.0);
    format!("{} GB", gb.strip_suffix(".0").unwrap_or(&gb))
}

pub(super) fn speech_models() -> impl Iterator<Item = &'static Entry> {
    models::LIST
        .iter()
        .filter(|e| e.kind == models::Kind::Speech)
}

/// The pairs with the same right word one below the other, else in the file's order.
fn by_word(pairs: &[words::Entry]) -> Vec<words::Entry> {
    let first = |pair: &words::Entry| pairs.iter().position(|p| p.typed == pair.typed);
    let mut sorted = pairs.to_vec();
    sorted.sort_by_cached_key(first);
    sorted
}

/// The part where a pair is entered, with `pair` in it.
fn new_word(words: &Words, pair: &words::Entry) -> NewWord {
    let new = |label, enabled, problem, hint: String| NewWord {
        pair: pair.clone(),
        button: Button {
            enabled,
            ..Button::new(label, Press::AddWord, Look::Plain)
        },
        hint,
        problem,
    };
    if missing(pair).is_some() {
        let hint =
            "An ordinary word on this list, such as “get”, would be changed in every dictation.";
        return new("Add", false, false, hint.into());
    }
    let refused = |p: words::Problem| {
        let hint = format!("utter cannot take this: {p}.");
        new("Add", false, true, hint)
    };
    // As it would be on the list. Only this is shown: it has nothing that cannot be seen.
    let checked = Words::new([(as_said(&pair.heard).to_owned(), pair.typed.clone())]);
    let entry = match checked.as_ref().map(|w| w.entries().first()) {
        Ok(Some(entry)) => entry,
        Ok(None) => return refused(words::Problem::NothingHeard),
        Err(p) => return refused(*p),
    };
    let words::Entry { heard, typed } = entry;
    match words.find(heard) {
        // Said into the field, a word that is on the list comes out right.
        _ if heard == typed => new(
            "Add",
            false,
            false,
            "utter gets this right already. There is nothing to add.".into(),
        ),
        Some(old) if old == entry => {
            new("Add", false, false, "This is already on your list.".into())
        }
        Some(old) => {
            let hint = format!(
                "On your list, “{}” becomes “{}”. Replace makes every “{heard}” become \
                 “{typed}”.",
                old.heard, old.typed
            );
            new("Replace", true, false, hint)
        }
        None if words.entries().len() >= words::MAX_ENTRIES => refused(words::Problem::TooMany),
        None => {
            let hint = format!("Every “{heard}” becomes “{typed}”, in every dictation.");
            new("Add", true, false, hint)
        }
    }
}

struct Pages<'a> {
    facts: &'a Facts,
    /// The settings; the defaults if the file has a mistake.
    config: Config,
    /// The settings can be changed.
    usable: bool,
}

impl Pages<'_> {
    fn switch(&self, title: &str, key: &'static str, on: bool, sub: &str) -> Row {
        self.switch_for(title, Switch::Setting(key), on, sub)
    }

    fn switch_for(&self, title: &str, switch: Switch, on: bool, sub: &str) -> Row {
        Row::new(title, Control::Switch { switch, on })
            .sub(sub)
            .enabled(self.usable)
    }

    fn number(&self, number: Number) -> Row {
        Row::new(number.title.clone(), Control::Number(number)).enabled(self.usable)
    }

    fn popup(&self, title: &str, key: &'static str, choices: Vec<Choice>) -> Row {
        Row::new(title, Control::PopUp { key, choices }).enabled(self.usable)
    }

    /// The menu's choices, for the settings as they are.
    fn menus(&self) -> [menu::SettingMenu; 4] {
        let c = &self.config;
        let dictation = DictationSettings {
            key: c.dictation_key,
            mode: c.dictation_mode,
            live: c.dictation_live,
            capturable: c.indicator_in_screen_capture,
            ..DictationSettings::default()
        };
        menu::choices(&dictation, c.idle_unload_minutes)
    }

    fn general(&self, status: Status) -> Vec<Item> {
        let (facts, config) = (self.facts, &self.config);
        let state = &facts.state;
        let buttons = match state.run {
            Run::Running { .. } => Control::Buttons(vec![
                Button::act("Restart", Action::Restart),
                Button::act("Stop", Action::Stop),
            ]),
            Run::Stopped => one(Button::act("Start", Action::Start)),
            Run::Changing(_) => Control::Spinner,
        };
        let mut trouble = None;
        let mut now = match (state.run, &state.unready) {
            (Run::Running { .. }, Some(Unready::Trouble(why))) => {
                trouble = Some(self.no_model().map_or_else(|| why.clone(), str::to_owned));
                "It runs, but it cannot transcribe right now."
            }
            (Run::Running { .. }, Some(Unready::Loading)) => {
                "It is getting the speech model ready. This can take half a minute."
            }
            (Run::Running { .. }, None) if config.dictation => {
                "Ready to dictate. Stop turns dictation off until you start utter again."
            }
            (Run::Running { .. }, None) => {
                "Other apps can use it. The trigger key is off, on the Dictation page."
            }
            (Run::Stopped, _) => "Dictation is off until you start utter again.",
            (Run::Changing(Change::Stop | Change::Restart), _) => {
                "A dictation in progress gets up to 15 seconds to finish."
            }
            (Run::Changing(Change::Start), _) => "This takes a few seconds.",
        }
        .to_owned();
        if let (Run::Running { .. }, Some(other)) = (state.run, &state.other_build) {
            now = if other == VERSION {
                format!("{now} It is another build than this window: **Restart** to use this one.")
            } else {
                format!(
                    "{now} It is version {other}, and this window is {VERSION}: **Restart** to use \
                     {VERSION}."
                )
            };
        }
        let power = if status.running {
            Tint::Green
        } else {
            Tint::Grey
        };
        let changing = matches!(state.run, Run::Changing(_));
        let login = Control::Switch {
            switch: Switch::Login,
            on: state.at_login,
        };
        let mut login = Row::new("Start utter when I log in", login).enabled(!changing);
        if state.run == Run::Stopped && !state.at_login {
            // As `utter enable` does.
            login = login.sub("Turning this on also starts utter now.");
        }
        let seconds = self.number(Number {
            key: "indicator_message_seconds".into(),
            title: "Show a problem in the capsule for".into(),
            value: config.indicator_message_seconds,
            min: 1,
            max: 30,
            step: 1,
            unit: "seconds",
        });
        let file = Button::new("Show in Finder", Press::ShowFile, Look::Plain);
        vec![
            group(
                None,
                vec![
                    Row {
                        problem: trouble,
                        ..Row::new(status.title, buttons).tile("power", power)
                    }
                    .sub(now),
                    login,
                ],
            ),
            group(
                "Feedback",
                vec![
                    self.switch(
                        "Play sounds",
                        "sounds",
                        config.sounds,
                        "When dictation starts, stops, or fails.",
                    ),
                    self.switch(
                        "Show the capsule",
                        "dictation_indicator",
                        config.dictation_indicator,
                        "A small capsule at the bottom of the screen while you dictate.",
                    ),
                    self.switch_for(
                        "Hide the capsule in screen sharing",
                        Switch::Not("indicator_in_screen_capture"),
                        !config.indicator_in_screen_capture,
                        "Also in screenshots and screen recordings. In the menu bar menu: “Hide \
                         capsule in screen sharing”.",
                    ),
                    seconds,
                    self.switch(
                        "Notify me when utter has a problem",
                        "notifications",
                        config.notifications,
                        "A macOS notification, at most once every 10 minutes per problem.",
                    ),
                ],
            ),
            group(
                "More settings",
                vec![Row {
                    sub: Some(Sub::Path(format!("{}/config.toml", facts.folder))),
                    ..Row::new("Settings file", one(file)).tile("doc.text", Tint::Slate)
                }],
            ),
            note(
                "Every setting here is also in this file. Changes made in the file or with the \
                 `utter` command show up here within 2 seconds.",
            ),
        ]
    }

    fn dictation(&self) -> Vec<Item> {
        let [keys, modes, live, ..] = self.menus();
        let live_texts = [
            "Moving bars only. The accurate text is typed when you finish.",
            "The accurate text is still what gets typed.",
            "The live words are typed. In utter’s own test 1.8% of words came out wrong, \
             against 1.1% normally.",
        ];
        let live_rows = live
            .choices
            .into_iter()
            .zip(live_texts)
            .map(|(c, text)| Row {
                radio: Some(Radio {
                    key: live.key,
                    value: plain_value(&c.value),
                    on: c.checked,
                }),
                ..Row::new(c.label, Control::Nothing)
                    .sub(text)
                    .enabled(self.usable && c.enabled)
            });
        let output = |label: &str, value: Output| Choice {
            label: label.into(),
            value: value.as_str().into(),
            checked: self.config.dictation_output == value,
            enabled: true,
        };
        vec![
            group(
                None,
                vec![
                    Row {
                        sub: None,
                        ..self.switch(
                            "Dictate with the trigger key",
                            "dictation",
                            self.config.dictation,
                            "",
                        )
                    },
                    self.popup(keys.title, keys.key, keys.choices),
                    self.popup(modes.title, modes.key, modes.choices).sub(
                        "Tap to start, tap to stop suits long dictations. fn works with hold only.",
                    ),
                ],
            ),
            group(live.title, live_rows.collect()),
            group(
                "When you finish speaking",
                vec![self.popup(
                    "With the text",
                    "dictation_output",
                    vec![
                        output("Type it where my cursor is", Output::Type),
                        output("Only copy it", Output::Clipboard),
                        output("Type it and keep a copy", Output::TypeAndCopy),
                    ],
                )],
            ),
            note(
                "utter pastes the text, then puts your clipboard back half a second later. The \
                 other choices: **Only copy it**, or **Type it and keep a copy** on the clipboard.",
            ),
        ]
    }

    fn words(&self) -> Vec<Item> {
        let words = match &self.facts.words {
            Ok(words) => words,
            Err(why) => {
                return vec![Item::Note {
                    text: format!(
                        "The file with your word list has a mistake ({why}). Until it is fixed, \
                         the list cannot be changed here, and utter keeps using the list from \
                         before the mistake, or none if utter was started since."
                    ),
                    problem: true,
                    button: Some(Button::new("Show in Finder", Press::ShowWords, Look::Small)),
                }];
            }
        };
        let list = if words.entries().is_empty() {
            let row = Row::new("Nothing is on the list yet.", Control::Nothing)
                .sub("An example: you say “kubectl”, and utter hears “cube control”.");
            group(None, vec![row])
        } else {
            Item::Words(by_word(words.entries()))
        };
        let press = match self.config.dictation_mode {
            DictationMode::Hold => "hold your dictation key and say the word",
            DictationMode::Tap => "tap your dictation key, say the word and tap again",
        };
        vec![
            note(format!(
                "For names utter keeps getting wrong. Type the right word. Then click the \
                 second field, {press}: utter writes there what it hears. If that is not what \
                 you see in your dictations, change it by hand.\nThis page is new and may still \
                 change."
            )),
            list,
            Item::NewWord(new_word(words, &self.facts.draft)),
            note(format!(
                "Used for your dictations and for `utter transcribe`. Other apps get their text \
                 unchanged unless they ask for your list to be used. It is kept only on this \
                 Mac, in `{}/words.toml`.",
                self.facts.folder
            )),
        ]
    }

    /// The model in the settings, if utter knows it.
    fn chosen(&self) -> Option<&'static Entry> {
        models::find(self.config.model.as_ref()?.as_str())
    }

    fn is_here(&self, entry: &Entry) -> bool {
        self.facts.state.disk.contains(&(entry.id, Disk::Here))
    }

    /// Why utter has no model to use, if that is so and this window can help.
    fn no_model(&self) -> Option<&'static str> {
        if !self.usable {
            return None;
        }
        match &self.config.model {
            None => Some("No speech model is chosen. Get or choose one on the Model page."),
            Some(_) => self.chosen().filter(|e| !self.is_here(e)).map(
                |_| "The chosen speech model is not on this Mac. Download it on the Model page.",
            ),
        }
    }

    fn model_row(&self, i: usize, entry: &'static Entry) -> Row {
        let on = self.chosen() == Some(entry);
        let disk = self
            .facts
            .state
            .disk
            .iter()
            .find(|(id, _)| *id == entry.id)
            .map_or(Disk::Missing, |(_, disk)| *disk);
        // A download keeps every model file as it is.
        let busy = (self.facts.state.disk.iter())
            .any(|(_, disk)| matches!(disk, Disk::Getting(_) | Disk::Checking));
        let size = match disk {
            Disk::Missing => format!("{} to download", mb(entry.size)),
            Disk::Getting(done) => format!("Downloading… {done} of {}", mb(entry.size)),
            Disk::Checking => format!("Checking the file… {}", mb(entry.size)),
            Disk::Here => format!("{} on disk", mb(entry.size)),
        };
        let wrong = entry.words_wrong_per_mille.map(|n| {
            let clips = if i == 0 {
                "utter’s test clips"
            } else {
                "the same clips"
            };
            format!(" · {:.1}% of words wrong on {clips}", f64::from(n) / 10.0)
        });
        let control = match disk {
            // One at a time.
            Disk::Missing if busy => Control::Nothing,
            Disk::Here if busy && !on => Control::Nothing,
            Disk::Missing => one(Button::act("Download", Action::Download(entry.id))),
            Disk::Getting(_) => one(Button::act("Cancel", Action::StopDownload)),
            Disk::Checking => Control::Spinner,
            Disk::Here if on => Control::Badge(Mark::Good, "In use".into()),
            Disk::Here => one(Button::act("Remove…", Action::RemoveModel(entry.id))),
        };
        Row {
            radio: Some(Radio {
                key: "model",
                value: entry.id.into(),
                on,
            }),
            look: Title::Bold,
            ..Row::new(entry.id, control)
        }
        .sub(format!(
            "{} · {size} · about {} of memory while in use{}{}",
            languages(entry),
            mb(u64::from(entry.memory_mb) * 1_000_000),
            wrong.unwrap_or_default(),
            match disk {
                Disk::Getting(_) => ".\nClosing this window stops the download.",
                _ => "",
            }
        ))
        .enabled(self.usable && disk == Disk::Here && !busy)
    }

    fn model(&self, status: Status) -> Vec<Item> {
        let state = &self.facts.state;
        let [.., unload] = self.menus();
        let used = self.chosen().unwrap_or_else(models::default_model);
        let used = mb(u64::from(used.memory_mb) * 1_000_000);
        let press = match self.config.dictation_mode {
            DictationMode::Hold => "hold",
            DictationMode::Tap => "tap",
        };
        let now = match state.run {
            Run::Running { model_loaded: true } => {
                let title = format!("Loaded now, using about {used}");
                if self.config.idle_unload_minutes == 0 {
                    // Unloaded, it would load again at once.
                    Row::new(title, Control::Nothing).sub("It stays loaded until utter stops.")
                } else {
                    let until = state.unloads_at.as_ref().map(|at| {
                        format!("Unloads by itself at {at} if you do not dictate before then. ")
                    });
                    Row::new(title, one(Button::act("Unload Now", Action::Unload))).sub(format!(
                        "{}**Unload Now** also stops a transcription in progress.",
                        until.unwrap_or_default()
                    ))
                }
                .tile("cpu", Tint::Purple)
            }
            Run::Running {
                model_loaded: false,
            } => Row::new("Not loaded now", Control::Nothing)
                .tile("cpu", Tint::Grey)
                .sub(match (&state.unready, self.no_model()) {
                    (Some(Unready::Trouble(_)), Some(_)) => "There is no model to load yet.".into(),
                    (Some(Unready::Trouble(_)), None) => {
                        "utter cannot use it right now. The General page says why.".into()
                    }
                    _ => format!("It loads in a few seconds when you next {press} the key."),
                }),
            Run::Stopped | Run::Changing(_) => Row::new("Not loaded now", Control::Nothing)
                .tile("cpu", Tint::Grey)
                .sub(format!("{}.", status.title.trim_end_matches('…'))),
        };
        vec![
            group(
                "Speech model",
                speech_models()
                    .enumerate()
                    .map(|(i, entry)| self.model_row(i, entry))
                    .collect(),
            ),
            note(
                "Each model comes from its maker under its own licence (NVIDIA Open Model \
                 License). utter asks you to accept it before a download, and checks every file \
                 before use.",
            ),
            group(
                "Memory",
                vec![
                    now,
                    self.popup("Unload the model after", unload.key, unload.choices)
                        .sub(format!(
                            "Without dictating. It loads again in a few seconds when you next \
                             {press} the key. **Never** keeps about {used} in use."
                        )),
                ],
            ),
            group(
                "Transcribing",
                vec![self.switch(
                    "Cut silence before transcribing",
                    "trim_silence",
                    self.config.trim_silence,
                    "Quiet parts of a recording are removed first.",
                )],
            ),
        ]
    }

    fn permission(&self, title: &str, grant: Grant, what: Permission, without: &str) -> Row {
        match grant {
            Grant::Allowed => Row::new(title, Control::Badge(Mark::Good, "Allowed".into())),
            Grant::Unknown => {
                let state = &self.facts.state;
                Row::new(title, Control::Nothing).sub(match (state.run, &state.other_build) {
                    (Run::Running { .. }, Some(_)) => "Not known until you restart utter.",
                    (Run::Running { .. }, None) => "Not known right now.",
                    _ => "Not known while utter is not running.",
                })
            }
            Grant::NotAsked | Grant::Denied | Grant::Restricted => {
                Row::new(title, one(Button::act("Set Up…", Action::SetUp(what))))
                    .sub(format!("Not allowed. {without}"))
            }
        }
    }

    fn privacy(&self) -> Vec<Item> {
        let state = &self.facts.state;
        let grants = state.grants;
        let promise = |text: &str| (Mark::Good, text.to_owned());
        let sandbox = if self.config.worker_sandbox {
            promise(
                "The part that runs the speech model is shut in a sandbox: no internet, none of \
                 your files.",
            )
        } else {
            (
                Mark::Warn,
                "The part that runs the speech model is not in its sandbox, because \
                 `worker_sandbox` is off in the settings file."
                    .to_owned(),
            )
        };
        let mut kept = vec![
            self.number(Number {
                key: "keep_recordings".into(),
                title: "Keep my last".into(),
                value: u32::from(self.config.keep_recordings),
                min: 0,
                max: 10,
                step: 1,
                unit: "dictations",
            })
            .sub("So you can copy one again. 0 keeps none."),
        ];
        kept.extend(state.history.iter().map(|k| {
            Row {
                look: Title::OneLine,
                ..Row::new(
                    format!("“{}”", k.text),
                    one(Button::small("Copy", Action::Copy(k.number))),
                )
            }
            .sub(k.when.clone())
        }));
        if state.history.is_empty() {
            kept.push(Row::new(
                "No dictations are kept right now.",
                Control::Nothing,
            ));
        }
        vec![
            Item::Points(vec![
                promise("Your speech and your text stay on this Mac."),
                promise("The mic is on only while you dictate."),
                promise(
                    "utter goes online only when you ask: to download a model, or to check for \
                     an update.",
                ),
                sandbox,
            ]),
            group(
                "What macOS lets utter do",
                vec![
                    self.permission(
                        "Microphone",
                        grants.mic,
                        Permission::Mic,
                        "utter cannot hear you.",
                    )
                    .tile("mic", Tint::Orange),
                    self.permission(
                        "Input Monitoring",
                        grants.keys,
                        Permission::Keys,
                        "utter cannot see the trigger key.",
                    )
                    .tile("keyboard", Tint::Indigo),
                    self.permission(
                        "Paste for you",
                        grants.paste,
                        Permission::Paste,
                        "utter copies your words, and you press ⌘V.",
                    )
                    .tile("list.clipboard", Tint::Teal),
                ],
            ),
            note(
                "If one still says “Not allowed” after you allowed it, restart utter on the \
                 General page. To take one away, switch utter off in System Settings › Privacy & \
                 Security.",
            ),
            group("Recent dictations", kept),
            Item::Note {
                text: format!(
                    "Kept only on this Mac, in `{}/history`. Audio sent by other apps is never \
                     kept.",
                    self.facts.folder
                ),
                problem: false,
                button: (!state.history.is_empty())
                    .then_some(Button::small("Clear History…", Action::ClearHistory)),
            },
        ]
    }

    fn update(&self) -> Vec<Row> {
        let ask = |label| one(Button::small(label, Action::CheckForUpdate));
        match &self.facts.state.update {
            Update::NotAsked => vec![
                Row::new(
                    "Check for a new version",
                    one(Button::act("Check for Updates", Action::CheckForUpdate)),
                )
                .tile("arrow.clockwise", Tint::Blue)
                .sub("Not checked since you opened this window."),
            ],
            Update::Asking => vec![
                Row::new("Asking GitHub for the newest version…", Control::Spinner)
                    .tile("arrow.clockwise", Tint::Blue),
            ],
            Update::Newest(when) => vec![
                Row::new("You have the newest version", ask("Check Again"))
                    .tile("checkmark", Tint::Green)
                    .sub(format!("utter {VERSION}. Checked at {when}.")),
            ],
            Update::NoAnswer => vec![
                Row::new("Could not reach GitHub", ask("Try Again"))
                    .tile("exclamationmark.triangle", Tint::Grey)
                    .sub(
                        "Check your internet connection and try again. utter works the same \
                         either way.",
                    ),
            ],
            Update::NotSaid => vec![
                Row::new(
                    "GitHub did not say which version is newest",
                    ask("Try Again"),
                )
                .tile("exclamationmark.triangle", Tint::Grey)
                .sub("Try again later. utter works the same either way."),
            ],
            Update::Out(new) => vec![
                Row::new(
                    format!("utter {new} is out. You have {VERSION}."),
                    one(Button::small("What’s New", Action::Open(Link::Changes))),
                )
                .tile("arrow.down.to.line", Tint::Blue)
                .sub(
                    "utter was built on this Mac, so it cannot update itself yet. To update, \
                     paste this line into Terminal. It takes a few minutes and asks for your \
                     signing password.",
                ),
                Row {
                    sub: Some(Sub::Code(update_lines())),
                    ..Row::new(
                        "",
                        Control::Buttons(vec![
                            Button::small("Copy", Action::CopyUpdateLines),
                            Button::small("Open Terminal", Action::OpenTerminal),
                        ]),
                    )
                },
            ],
        }
    }

    fn checkup(&self) -> Vec<Row> {
        let row =
            |title: &str, control| Row::new(title, control).tile("waveform.path.ecg", Tint::Green);
        let run = |label| one(Button::act(label, Action::CheckUp));
        let (found, fine) = match &self.facts.state.checkup {
            Checkup::NotRun => {
                return vec![row("Check utter for problems", run("Run Check")).sub(
                    "Looks at the model file, permissions, memory and the sandbox, and says how to \
                     fix what it finds.",
                )];
            }
            Checkup::Running => {
                return vec![
                    row("Checking utter…", Control::Spinner)
                        .sub("Reading the whole model file takes a few seconds."),
                ];
            }
            Checkup::Done { found, fine } => (found, fine),
        };
        let title = match found.iter().filter(|f| f.problem).count() {
            0 => "No problems found".to_owned(),
            1 => "1 problem found".to_owned(),
            n => format!("{n} problems found"),
        };
        let fine = if found.is_empty() {
            format!("All {fine} checks were fine.")
        } else {
            format!("{fine} other checks were fine.")
        };
        let mut rows = vec![row(&title, run("Check Again")).sub(fine)];
        rows.extend(found.iter().map(|f| {
            let control = if f.problem {
                Control::Badge(Mark::Warn, "Problem".into())
            } else {
                Control::Nothing
            };
            let fix = f.fix.as_ref().map(|fix| format!("\nTo fix it: {fix}"));
            Row {
                sub: Some(Sub::Plain(f.text.clone() + &fix.unwrap_or_default())),
                ..Row::new(f.title, control)
            }
        }));
        rows
    }

    fn about(&self) -> Vec<Item> {
        let open = |title: &str, link| {
            let button = Button::new("Open", Press::Act(Action::Open(link)), Look::More);
            Row::new(title, one(button))
        };
        let mut help = self.checkup();
        help.extend([
            open("Guide", Link::Guide).tile("book.closed", Tint::Orange),
            open("Source code and licences", Link::Source)
                .tile("chevron.left.forwardslash.chevron.right", Tint::Slate),
        ]);
        let uninstall = Button::new(
            "Uninstall…",
            Press::Act(Action::Uninstall { keychain: false }),
            Look::Danger,
        );
        vec![
            Item::App,
            group("Updates", self.update()),
            note(
                "utter never checks by itself. When you click, it asks GitHub for the newest \
                 version number. Nothing about you or your dictations is sent. GitHub sees your \
                 internet address, as any website does.",
            ),
            group("Help", help),
            group(
                "Uninstall",
                vec![
                    Row::new("Remove utter from this Mac", one(uninstall))
                        .tile("trash", Tint::Red)
                        .sub(
                            "The app, its permissions, the speech model, your settings and your \
                             kept dictations.",
                        ),
                ],
            ),
        ]
    }

    fn advanced(&self) -> Vec<Item> {
        let c = &self.config;
        let number = |key: &str, title: &str, value, (min, max, step), unit, sub: &str| {
            self.number(Number {
                key: key.into(),
                title: title.into(),
                value,
                min,
                max,
                step,
                unit,
            })
            .sub(sub)
        };
        let level = |label: &str, level: LogLevel| Choice {
            label: label.into(),
            value: level.as_str().into(),
            checked: c.log_level == level,
            enabled: true,
        };
        // Any size is allowed; this is about 100 GB.
        let sizes = (0, 99_999, 50);
        let mut apps = vec![
            number(
                "max_connections",
                "Apps connecting at once",
                c.max_connections,
                (2, 64, 1),
                "apps",
                "How many may be connected before they have sent their request. More are turned \
                 away. Default: 3.",
            ),
            number(
                "max_queued",
                "Requests waiting in line",
                c.max_queued,
                (1, 10, 1),
                "requests",
                "utter does one at a time, and the others wait. More are turned away. Default: 10.",
            ),
        ];
        apps.extend(self.facts.apps.iter().map(|app| {
            let name = match app.as_str() {
                "cli" => "the utter command",
                name => name,
            };
            number(
                &wait_key(app),
                &format!("Longest wait for {name}"),
                c.wait_of(app).as_secs() as u32,
                (0, MAX_WAIT_SECONDS, 5),
                "seconds",
                "How long its request waits for its turn. 0 answers “busy” at once. Default: 10 \
                 seconds.",
            )
        }));
        let sandbox = if c.worker_sandbox {
            Control::Badge(Mark::Good, "On".into())
        } else {
            Control::Badge(Mark::Warn, "Off".into())
        };
        let mut items = vec![
            group(
                "Speech model",
                vec![
                    number(
                        "idle_unload_active_percent",
                        "Keep it loaded longer while I am at the Mac",
                        c.idle_unload_active_percent,
                        (100, 400, 10),
                        "%",
                        "A share of “Unload the model after”: 150% makes 5 minutes 7½, and 100% \
                         adds nothing. Default: 150%.",
                    ),
                    self.switch(
                        "Use word hints from apps",
                        "use_hints",
                        c.use_hints,
                        "An app can send names and terms it expects, to help the model spell \
                         them. utter has not measured yet how well this works. Default: off.",
                    ),
                ],
            ),
            group(
                "Memory",
                vec![
                    number(
                        "memory_target_mb",
                        NORMAL_MEMORY,
                        c.memory_target_mb,
                        sizes,
                        "MB",
                        "What the speech part may use on top of the model’s own size. Above it, \
                         utter only writes a line in its log. Default: 600 MB.",
                    ),
                    number(
                        "memory_limit_mb",
                        MOST_MEMORY,
                        c.memory_limit_mb,
                        sizes,
                        "MB",
                        "Above this, utter ends the speech part and starts a new one. It must be \
                         more than the normal memory. Default: 1300 MB.",
                    ),
                ],
            ),
            group(
                "Log",
                vec![
                    self.popup(
                        "What to write down",
                        "log_level",
                        vec![
                            level("Failures only", LogLevel::Error),
                            level("Failures and warnings", LogLevel::Warn),
                            level("The normal amount", LogLevel::Info),
                            level("Everything", LogLevel::Debug),
                        ],
                    )
                    .sub("The log never has your voice or your words in it. Default: The normal amount."),
                    number(
                        "log_max_files",
                        "Log files to keep",
                        c.log_max_files,
                        (1, 50, 1),
                        "files",
                        "The oldest is deleted when there are more. Default: 5.",
                    ),
                    number(
                        "log_max_size_mb",
                        "Size of a log file",
                        c.log_max_size_mb,
                        (1, 100, 1),
                        "MB",
                        "utter starts a new file when this one is full. Default: 5 MB.",
                    ),
                ],
            ),
            group("Other apps that use utter", apps),
        ];
        if self.facts.apps.is_empty() {
            items.push(note(
                "No app is set up to use utter, so there is no waiting time to choose.",
            ));
        }
        items.push(group(
            "Safety",
            vec![Row::new("Sandbox for the speech part", sandbox).sub(
                "Keeps the part that runs the speech model away from the internet and your \
                     files. Only the settings file can turn it off. Default: on.",
            )],
        ));
        items.push(Item::Note {
            text: "Puts every setting on this page back to its default. Your other settings stay."
                .into(),
            problem: false,
            button: self.usable.then_some(Button::new(
                "Reset to Defaults…",
                Press::Reset,
                Look::Small,
            )),
        });
        items
    }
}

/// What the uninstall sheet says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sheet {
    /// The question.
    pub title: &'static str,
    /// What it means.
    pub text: &'static str,
    /// What goes.
    pub points: Vec<(Mark, String)>,
    /// The box about the keychain, and what is under it.
    pub tick: (&'static str, &'static str),
    /// What stays.
    pub stays: String,
    /// The two answers.
    pub buttons: [Button; 2],
}

/// The uninstall sheet for `facts`: only what is really there is listed.
pub fn uninstall_sheet(facts: &Facts) -> Sheet {
    let here: Vec<u64> = speech_models()
        .filter(|e| facts.state.disk.contains(&(e.id, Disk::Here)))
        .map(|e| e.size)
        .collect();
    let mut inside = Vec::new();
    match here[..] {
        [] => {}
        [size] => inside.push(format!("the speech model ({})", mb(size))),
        _ => inside.push(format!("the speech models ({})", mb(here.iter().sum()))),
    }
    inside.push("your settings".into());
    match facts.state.history.len() {
        0 => {}
        1 => inside.push("your last dictation".into()),
        n => inside.push(format!("your last {n} dictations")),
    }
    let points = [
        "**The login item**, so utter no longer starts when you log in".to_owned(),
        "**Its macOS permissions**: Microphone, Input Monitoring, pasting".to_owned(),
        "**The app** `/Applications/utter.app` and the `utter` command".to_owned(),
        format!(
            "**Your utter folder** `{}`: {}, and the keys other apps use to reach utter",
            facts.folder,
            inside.join(", ")
        ),
        "**What macOS keeps for utter**: its caches and preferences".to_owned(),
    ];
    Sheet {
        title: "Uninstall utter?",
        text: "This removes utter and everything it keeps on this Mac. It cannot be undone.",
        points: points.map(|text| (Mark::Gone, text)).into(),
        tick: (
            "Also delete utter’s signing keychain",
            "It is only needed to install utter again. Leave it if you might.",
        ),
        stays: format!(
            "**Not removed:** the source folder you downloaded (`{}`), the build tools \
             (Homebrew, Rust, cmake), and texts of recordings you saved.",
            facts.source
        ),
        buttons: [
            Button::new("Uninstall", Press::Answer(true), Look::Danger),
            Button::new("Cancel", Press::Answer(false), Look::Default),
        ],
    }
}
