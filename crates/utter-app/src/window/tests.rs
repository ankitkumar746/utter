use std::sync::mpsc;

use super::layout::{Face, Piece, Rect, Ruler, Style, place, place_sheet, spans};
use super::trial::{Pretend, TrialDaemon};
use super::*;
use crate::menu;
use utter_core::config::{Kind, setting, with_setting};
use utter_core::models;

pub(super) const BIG: &str = "parakeet-unified-en-0.6b-Q8_0";
const SMALL: &str = "parakeet-unified-en-0.6b-Q4_K_M";
/// How the Model page calls them.
const BIG_NAME: &str = "Parakeet Unified";
const SMALL_NAME: &str = "Parakeet Unified, small";
/// A model without live words and word hints.
pub(super) const COHERE: &str = "cohere-transcribe-2.0-nano-Q8_0";

pub(super) fn facts(settings: &str) -> Facts {
    Facts {
        settings: parse_config(settings).map_err(|e| e.detail()),
        state: TrialDaemon::default().state(),
        folder: "~/.utter".into(),
        source: "~/code/utter".into(),
        apps: Vec::new(),
        problem: None,
        answers: 0,
    }
}

pub(super) fn page(settings: &str, section: Section) -> Page {
    view(&facts(settings), section).page
}

pub(super) fn rows(page: &Page) -> Vec<&Row> {
    page.items
        .iter()
        .flat_map(|item| match item {
            Item::Group { rows, .. } => rows.iter().collect(),
            _ => Vec::new(),
        })
        .collect()
}

pub(super) fn titles(page: &Page) -> Vec<&str> {
    rows(page).iter().map(|r| r.title.as_str()).collect()
}

/// Everything written on a page, for "does it say so" checks.
pub(super) fn words(page: &Page) -> String {
    format!("{page:?}")
}

pub(super) fn buttons(row: &Row) -> Vec<(&'static str, Press)> {
    match &row.control {
        Control::Buttons(b) => b.iter().map(|b| (b.label, b.press)).collect(),
        _ => Vec::new(),
    }
}

pub(super) fn row<'a>(page: &'a Page, title: &str) -> &'a Row {
    rows(page)
        .into_iter()
        .find(|r| r.title == title)
        .unwrap_or_else(|| panic!("no row {title}"))
}

fn is_on(page: &Page, title: &str) -> bool {
    match &row(page, title).control {
        Control::Switch { on, .. } => *on,
        other => panic!("{title} is not a switch: {other:?}"),
    }
}

#[test]
fn general_has_the_rows_of_the_design_in_order() {
    let page = view(&facts(""), Section::General).page;
    assert_eq!(page.title, "General");
    assert_eq!(
        titles(&page),
        [
            "utter is running",
            "Start utter when I log in",
            "Play sounds",
            "Show the capsule",
            "Hide the capsule in screen sharing",
            "Show a problem in the capsule for",
            "Notify me when utter has a problem",
            "Settings file",
        ]
    );
}

#[test]
fn switches_show_the_settings_file() {
    let page = view(&facts(""), Section::General).page;
    assert!(is_on(&page, "Play sounds"));
    assert!(is_on(&page, "Hide the capsule in screen sharing"));
    let page = view(
        &facts("sounds = false\nindicator_in_screen_capture = true\nindicator_message_seconds = 7"),
        Section::General,
    )
    .page;
    assert!(!is_on(&page, "Play sounds"));
    assert!(!is_on(&page, "Hide the capsule in screen sharing"));
    assert!(is_on(&page, "Show the capsule"));
    assert_eq!(number(&page, "Show a problem in the capsule for").value, 7);
}

fn number(page: &Page, title: &str) -> Number {
    match &row(page, title).control {
        Control::Number(n) => n.clone(),
        other => panic!("{title} is not a number: {other:?}"),
    }
}

/// Every setting in the window exists and shows its default, so a click cannot write an
/// unknown key; and together the pages have every setting there is.
#[test]
fn every_control_names_a_real_setting_and_none_is_missing() {
    let mut found = Vec::new();
    let mut f = facts("");
    // Its settings are there once a recording is.
    f.state.recording = TrialDaemon::pretending(Pretend::RecordingReady)
        .state()
        .recording;
    for section in Section::ALL {
        for r in rows(&view(&f, section).page) {
            let (key, kind, shown) = match (&r.control, &r.radio) {
                (_, Some(radio)) => {
                    let kind = setting(radio.key).expect("setting").kind;
                    if radio.on {
                        let value = Config::default().value_of(radio.key);
                        assert_eq!(value.as_ref(), Some(&radio.value));
                    }
                    (radio.key.to_owned(), kind, None)
                }
                (
                    Control::Switch {
                        switch: Switch::Setting(key),
                        on,
                    },
                    _,
                ) => ((*key).to_owned(), Kind::Bool, Some(on.to_string())),
                (
                    Control::Switch {
                        switch: Switch::Not(key),
                        on,
                    },
                    _,
                ) => ((*key).to_owned(), Kind::Bool, Some((!on).to_string())),
                (Control::Number(n), _) => (n.key.clone(), Kind::Number, Some(n.value.to_string())),
                (Control::PopUp { key, choices }, _) => {
                    let on: Vec<_> = choices.iter().filter(|c| c.checked).collect();
                    assert_eq!(on.len(), 1, "{key}");
                    let kind = setting(key).expect("setting").kind;
                    ((*key).to_owned(), kind, Some(plain_value(&on[0].value)))
                }
                _ if buttons(r).contains(&("Change…", Press::ChooseFolder)) => {
                    let Some(Sub::Path(folder)) = &r.sub else {
                        panic!("{r:?}");
                    };
                    let key = recording::FOLDER.to_owned();
                    (key, Kind::Folder, Some(folder.clone()))
                }
                _ => continue,
            };
            assert_eq!(setting(&key).map(|s| s.kind), Some(kind), "{key}");
            if shown.is_some() {
                assert_eq!(Config::default().value_of(&key), shown, "{key}");
            }
            found.push(key);
        }
    }
    found.sort();
    found.dedup();
    let mut all: Vec<_> = utter_core::config::SETTINGS
        .iter()
        .map(|s| s.key)
        // Only its state is shown (user call).
        .filter(|k| *k != "worker_sandbox")
        .collect();
    all.sort_unstable();
    assert_eq!(found, all);
}

/// Each number field's range is the settings file's own.
#[test]
fn the_ranges_are_what_the_file_accepts() {
    let mut seen = 0;
    for section in Section::ALL {
        let mut f = facts("");
        f.apps = vec!["myapp".parse().expect("name")];
        for r in rows(&view(&f, section).page) {
            let Control::Number(n) = &r.control else {
                continue;
            };
            // Any number of MB is allowed; that the two fit together is checked on writing.
            if n.key.starts_with("memory_") {
                continue;
            }
            seen += 1;
            let accepts = |v: u32| with_setting("", &n.key, &v.to_string()).is_ok();
            assert!(accepts(n.min) && accepts(n.max), "{}", n.key);
            assert!(!accepts(n.max + 1), "{}", n.key);
            assert!(n.min == 0 || !accepts(n.min - 1), "{}", n.key);
        }
    }
    assert_eq!(seen, 8);
}

#[test]
fn stopped_offers_start_and_running_offers_restart_and_stop() {
    let mut f = facts("");
    let page = view(&f, Section::General).page;
    assert_eq!(
        buttons(row(&page, "utter is running")),
        [
            ("Restart", Press::Act(Action::Restart)),
            ("Stop", Press::Act(Action::Stop))
        ]
    );
    f.state.run = Run::Stopped;
    let v = view(&f, Section::General);
    assert_eq!(
        buttons(row(&v.page, "utter is stopped")),
        [("Start", Press::Act(Action::Start))]
    );
    assert_eq!(v.status.title, "utter is stopped");
    assert!(!v.status.running);
}

#[test]
fn a_broken_settings_file_locks_the_settings_and_says_why() {
    for section in Section::ALL {
        let page = page("sounds = maybe", section);
        let mut settings = 0;
        for r in rows(&page) {
            let setting = r.radio.is_some()
                || matches!(
                    r.control,
                    Control::Number(_)
                        | Control::PopUp { .. }
                        | Control::Switch {
                            switch: Switch::Setting(_) | Switch::Not(_),
                            ..
                        }
                );
            if setting {
                assert!(!r.enabled, "{}", r.title);
                settings += 1;
            }
        }
        let says = page.items.iter().any(
            |i| matches!(i, Item::Note { problem: true, text, .. } if text.contains("line 1")),
        );
        assert_eq!(says, settings > 0, "{section:?}");
    }
}

fn trouble(key: Option<&str>, text: &str) -> Option<Problem> {
    Some(Problem {
        key: key.map(str::to_owned),
        text: text.into(),
    })
}

#[test]
fn a_problem_shows_at_its_setting_or_else_on_top() {
    let mut f = facts("");
    f.problem = trouble(None, "no space left");
    let on_top = |page: &Page| matches!(&page.items[0], Item::Note { problem: true, text, .. } if text.contains("no space left"));
    assert!(on_top(&view(&f, Section::General).page));
    f.problem = trouble(Some("keep_recordings"), "no space left");
    let page = view(&f, Section::Privacy).page;
    assert!(!on_top(&page));
    assert_eq!(
        row(&page, "Keep my last").problem.as_deref(),
        Some("no space left")
    );
    // Its row is on another page.
    assert!(on_top(&view(&f, Section::General).page));
}

/// "Hide" is on when the setting that shows the capsule is off.
#[test]
fn hiding_the_capsule_writes_the_setting_the_other_way_round() {
    let page = page("", Section::General);
    let hide = row(&page, "Hide the capsule in screen sharing");
    let Some(Sub::Text(text)) = &hide.sub else {
        panic!("no text");
    };
    assert!(
        text.contains("“Hide capsule in screen sharing”"),
        "the menu's line: {text}"
    );
    let Control::Switch { switch, .. } = hide.control else {
        panic!("no switch");
    };
    assert_eq!(
        job(Click::Switch(switch, true)),
        set("indicator_in_screen_capture", "false")
    );
    assert_eq!(
        job(Click::Switch(switch, false)),
        set("indicator_in_screen_capture", "true")
    );
    // A refused change shows at its row.
    let mut f = facts("");
    f.problem = trouble(Some("indicator_in_screen_capture"), "no");
    let page = view(&f, Section::General).page;
    assert!(
        row(&page, "Hide the capsule in screen sharing")
            .problem
            .is_some()
    );
}

/// The window says "ready" only when utter is.
#[test]
fn the_state_row_says_what_utter_can_do_now() {
    let chosen = format!("model = \"{BIG}\"");
    let mut f = facts(&chosen);
    let general = |f: &Facts| view(f, Section::General);
    assert!(words(&general(&f).page).contains("Ready to dictate"));

    f.state.unready = Some(Unready::Trouble("no `model` is chosen".into()));
    let v = general(&f);
    let state = row(&v.page, "utter is running");
    assert_eq!(state.problem.as_deref(), Some("no `model` is chosen"));
    assert!(!words(&v.page).contains("Ready to dictate"));
    assert!(!v.status.running, "no green dot");

    // What this window can help with is said in its own words.
    let problem = |f: &Facts| {
        let v = general(f);
        row(&v.page, "utter is running").problem.clone()
    };
    let here = std::mem::take(&mut f.state.disk);
    assert!(problem(&f).is_some_and(|p| p.contains("not on this Mac")));
    f.settings = parse_config("").map_err(|e| e.detail());
    f.state.disk = here;
    assert!(problem(&f).is_some_and(|p| p.contains("No speech model is chosen")));
    f.state.run = Run::Running {
        model_loaded: false,
    };
    assert!(words(&view(&f, Section::Model).page).contains("no model to load yet"));

    f.state.unready = Some(Unready::Loading);
    let v = general(&f);
    assert!(words(&v.page).contains("getting the speech model ready"));
    assert!(v.status.running);

    f.state.unready = None;
    f.settings = parse_config("dictation = false").map_err(|e| e.detail());
    assert!(!words(&general(&f).page).contains("Ready to dictate"));
}

#[test]
fn the_check_of_the_model_says_what_it_means_for_dictation() {
    let mut f = facts(&format!("model = \"{BIG}\""));
    let name = utter_core::models::find(BIG).expect("listed").name;
    let mut at = |first, long| {
        f.state.unready = Some(Unready::Checking { first, long });
        let v = view(&f, Section::General);
        assert!(v.status.running);
        assert_eq!(v.status.detail, "Checking the model…");
        let general = words(&v.page);
        let page = view(&f, Section::Model).page;
        assert_eq!(row(&page, name).control, Control::Spinner, "not in use yet");
        (general, words(&page))
    };
    for (first, long) in [(true, false), (true, true), (false, false), (false, true)] {
        for text in <[String; 2]>::from(at(first, long)) {
            assert_eq!(text.contains("Dictation is off"), first, "{text}");
            assert_eq!(text.contains("You can dictate"), !first, "{text}");
            assert_eq!(text.contains("Your Mac seems busy"), long, "{text}");
        }
    }
}

#[test]
fn another_build_running_is_told() {
    let mut f = facts("");
    f.state.other_build = Some("1.0.7".into());
    let says = words(&view(&f, Section::General).page);
    assert!(says.contains("It is version 1.0.7"), "{says}");
    f.state.other_build = Some(env!("CARGO_PKG_VERSION").into());
    let says = words(&view(&f, Section::General).page);
    assert!(says.contains("another build"), "{says}");
    f.state.grants.keys = Grant::Unknown;
    let page = view(&f, Section::Privacy).page;
    assert!(words(&page).contains("Not known until you restart utter."));
    f.state.run = Run::Stopped;
    assert!(!words(&view(&f, Section::General).page).contains("another build"));
}

/// While utter starts or stops there is nothing to press twice.
#[test]
fn a_change_under_way_shows_a_spinner() {
    let mut f = facts("");
    for (change, title) in [
        (Change::Start, "utter is starting…"),
        (Change::Stop, "utter is stopping…"),
        (Change::Restart, "utter is restarting…"),
    ] {
        f.state.run = Run::Changing(change);
        let v = view(&f, Section::General);
        assert_eq!(row(&v.page, title).control, Control::Spinner);
        assert!(!row(&v.page, "Start utter when I log in").enabled);
        assert_eq!(v.status.title, title);
        assert!(!words(&view(&f, Section::Model).page).contains("Unload Now"));
    }
}

/// `utter enable` starts utter too.
#[test]
fn the_login_switch_says_when_it_also_starts_utter() {
    let mut f = facts("");
    let says = |f: &Facts| words(&view(f, Section::General).page).contains("also starts utter");
    f.state.at_login = false;
    assert!(!says(&f), "it runs already");
    f.state.run = Run::Stopped;
    assert!(says(&f));
}

#[test]
fn dictation_offers_what_the_menu_offers() {
    let page = page("dictation_mode = \"tap\"\n", Section::Dictation);
    assert_eq!(
        titles(&page),
        [
            "Dictate with the trigger key",
            "Trigger key",
            "Hold or tap",
            "Off",
            "Preview: see words as you speak",
            "Paste live: faster, more mistakes",
            "Throw away or undo with Control",
            "With the text",
        ]
    );
    let tap = utter_daemon::app_status::DictationSettings {
        mode: utter_core::config::DictationMode::Tap,
        ..Default::default()
    };
    let [keys, modes, ..] = menu::choices(&tap, 5);
    for m in [keys, modes] {
        let Control::PopUp { key, choices } = &row(&page, m.title).control else {
            panic!("not a pop-up");
        };
        assert_eq!((*key, choices), (m.key, &m.choices));
    }
}

/// The steps name the user's own key, and how they use it.
#[test]
fn quick_actions_are_beta_and_say_what_to_press() {
    let says = |settings: &str| words(&page(settings, Section::Dictation));
    let hold = says("");
    for text in [
        "Quick actions (beta)",
        "hold Control while you let go of Right Option",
        "hold Control and quickly tap Right Option",
    ] {
        assert!(hold.contains(text), "{text}: {hold}");
    }
    let tap = says("dictation_mode = \"tap\"\ndictation_key = \"right_command\"\n");
    for text in [
        "hold Control while you tap Right Command to stop",
        "hold Control and quickly tap Right Command",
    ] {
        assert!(tap.contains(text), "{text}: {tap}");
    }
}

#[test]
fn live_words_are_one_choice_of_three() {
    let page = page("dictation_live = \"preview\"\n", Section::Dictation);
    let on: Vec<bool> = rows(&page)
        .iter()
        .filter_map(|r| r.radio.as_ref().map(|c| c.on))
        .collect();
    assert_eq!(on, [false, true, false]);
}

#[test]
fn a_model_is_used_downloaded_or_removed() {
    let text = format!("model = \"{BIG}\"\n");
    let mut f = facts(&text);
    let v = view(&f, Section::Model).page;
    let (big, small) = (row(&v, BIG_NAME), row(&v, SMALL_NAME));
    assert!(big.radio.as_ref().is_some_and(|r| r.on));
    assert!(matches!(&big.control, Control::Badge(Mark::Good, t) if t == "In use"));
    assert_eq!(
        buttons(small),
        [("Download", Press::Act(Action::Download(SMALL)))]
    );
    // It cannot be chosen before it is here.
    assert!(!small.enabled);
    assert!(
        words(&v).contains("English · 731 MB on disk · about 1 GB of memory while in use · 1.3%")
    );
    assert!(
        words(&v)
            .contains("English · 477 MB to download · about 720 MB of memory while in use · 1.3%")
    );

    f.state.disk = vec![(BIG, Disk::Here), (SMALL, Disk::Getting(120))];
    let v = view(&f, Section::Model).page;
    assert!(words(&v).contains("120 of 477 MB"));
    assert!(words(&v).contains("Closing this window stops the download"));
    assert_eq!(
        buttons(row(&v, SMALL_NAME)),
        [("Cancel", Press::Act(Action::StopDownload))]
    );
    f.state.disk = vec![(BIG, Disk::Here), (SMALL, Disk::Here)];
    let v = view(&f, Section::Model).page;
    let small = row(&v, SMALL_NAME);
    assert!(small.enabled);
    assert_eq!(
        buttons(small),
        [("Remove…", Press::Act(Action::RemoveModel(SMALL)))]
    );
}

/// The download holds the models folder: nothing there can be chosen or removed meanwhile.
#[test]
fn a_download_locks_the_other_models() {
    let mut f = facts("");
    for getting in [Disk::Getting(5), Disk::Checking] {
        f.state.disk = vec![(BIG, Disk::Here), (SMALL, getting)];
        let page = view(&f, Section::Model).page;
        let big = row(&page, BIG_NAME);
        assert!(!big.enabled);
        assert_eq!(big.control, Control::Nothing);
    }
    f.state.disk = vec![(SMALL, Disk::Getting(5))];
    let page = view(&f, Section::Model).page;
    assert_eq!(row(&page, BIG_NAME).control, Control::Nothing);
}

/// Choosing a model goes through the check of its file, not straight into the settings.
#[test]
fn choosing_a_model_is_an_action() {
    let choose = |value: &str| {
        job(Click::Choice {
            key: "model",
            value: value.into(),
        })
    };
    assert_eq!(choose(SMALL), Job::Act(Action::UseModel(SMALL)));
    assert_eq!(choose("no-such-model"), Job::Refresh);
}

/// In setup nothing is in use yet, so another model needs no file and changes no setting.
#[test]
fn picking_a_model_in_setup_only_picks_it() {
    let pick = |value: &str| {
        job(Click::Choice {
            key: setup::CHOOSE,
            value: value.into(),
        })
    };
    assert_eq!(pick(COHERE), Job::Act(Action::ChooseModel(COHERE)));
    assert_eq!(pick("no-such-model"), Job::Refresh);
}

#[test]
fn a_model_without_live_words_or_hints_is_told_where_they_are_chosen() {
    let says = |model: &str, section| words(&page(&format!("model = \"{model}\"\n"), section));
    let live = "**Cohere Transcribe 2 Nano** cannot show words while you speak";
    assert!(says(COHERE, Section::Dictation).contains(live));
    assert!(!says(BIG, Section::Dictation).contains("cannot show words"));
    let hints = "The model in use cannot use them.";
    assert!(says(COHERE, Section::Advanced).contains(hints));
    assert!(!says(BIG, Section::Advanced).contains(hints));
}

#[test]
fn the_model_page_names_every_licence() {
    let says = words(&page("", Section::Model));
    for e in pages::speech_models() {
        assert!(says.contains(e.licence), "{}", e.licence);
    }
}

#[test]
fn every_speech_model_utter_knows_has_a_row() {
    let page = page("", Section::Model);
    let known = models::LIST
        .iter()
        .filter(|e| e.kind == models::Kind::Speech)
        .count();
    let radios = rows(&page).iter().filter(|r| r.radio.is_some()).count();
    assert_eq!(radios, known);
}

#[test]
fn the_memory_row_says_what_is_loaded() {
    let mut f = facts(&format!("model = \"{SMALL}\"\n"));
    let says = |f: &Facts| words(&view(f, Section::Model).page);
    assert!(says(&f).contains("Loaded now, using about 720 MB"));
    assert!(says(&f).contains("Unloads by itself at 14:32"));
    assert!(says(&f).contains("also stops a transcription in progress"));
    f.state.unloads_at = None;
    assert!(!says(&f).contains("Unloads by itself"), "not known");
    assert!(says(&f).contains("Unload Now"));
    f.state.unloads_at = Some("14:32".into());
    f.settings = parse_config("idle_unload_minutes = 0").map_err(|e| e.detail());
    assert!(!says(&f).contains("Unloads by itself"));
    // It would load again at once.
    assert!(!says(&f).contains("Unload Now"));
    f.state.run = Run::Running {
        model_loaded: false,
    };
    assert!(says(&f).contains("Not loaded now"));
    assert!(!says(&f).contains("Unload Now"));
}

#[test]
fn permissions_are_allowed_or_can_be_set_up() {
    use crate::permissions::Grant;
    let mut f = facts("");
    f.state.grants = Grants {
        mic: Grant::Allowed,
        keys: Grant::Denied,
        paste: Grant::NotAsked,
    };
    let page = view(&f, Section::Privacy).page;
    assert!(
        matches!(&row(&page, "Microphone").control, Control::Badge(Mark::Good, t) if t == "Allowed")
    );
    for (title, what) in [
        ("Input Monitoring", Permission::Keys),
        ("Paste for you", Permission::Paste),
    ] {
        assert_eq!(
            buttons(row(&page, title)),
            [("Set Up…", Press::Act(Action::SetUp(what)))]
        );
    }
    f.state.grants.keys = Grant::Unknown;
    let page = view(&f, Section::Privacy).page;
    assert!(buttons(row(&page, "Input Monitoring")).is_empty());
}

/// The promise about the sandbox is made only while it is kept.
#[test]
fn the_sandbox_promise_follows_the_setting() {
    let marks = |text: &str| -> Vec<Mark> {
        page(text, Section::Privacy)
            .items
            .iter()
            .find_map(|i| match i {
                Item::Points(p) => Some(p.iter().map(|(m, _)| *m).collect()),
                _ => None,
            })
            .expect("points")
    };
    assert_eq!(marks(""), [Mark::Good; 4]);
    assert_eq!(marks("worker_sandbox = false")[3], Mark::Warn);
    let status = |text: &str| {
        row(
            &page(text, Section::Advanced),
            "Sandbox for the speech part",
        )
        .control
        .clone()
    };
    assert_eq!(status(""), Control::Badge(Mark::Good, "On".into()));
    assert_eq!(
        status("worker_sandbox = false"),
        Control::Badge(Mark::Warn, "Off".into())
    );
}

#[test]
fn kept_dictations_can_be_copied_and_cleared() {
    let mut f = facts("");
    let page = view(&f, Section::Privacy).page;
    let quote = row(&page, "“Add oat milk and coffee to the shopping list.”");
    assert_eq!(
        buttons(quote),
        [("Copy", Press::Act(Action::Copy(f.state.history[1].number)))]
    );
    let clear = |page: &Page| {
        page.items.iter().any(|i| {
            matches!(i, Item::Note { button: Some(b), .. } if b.press == Press::Act(Action::ClearHistory))
        })
    };
    assert!(clear(&page));
    f.state.history.clear();
    let page = view(&f, Section::Privacy).page;
    assert!(!clear(&page));
}

#[test]
fn the_update_box_has_the_designs_states() {
    let mut f = facts("");
    let mut titles_for = |update| {
        f.state.update = update;
        titles(&view(&f, Section::About).page)[..1].join("")
    };
    let own = env!("CARGO_PKG_VERSION");
    assert_eq!(titles_for(Update::NotAsked), "Check for a new version");
    assert_eq!(
        titles_for(Update::Asking),
        "Asking GitHub for the newest version…"
    );
    assert_eq!(
        titles_for(Update::Newest("14:27".into())),
        "You have the newest version"
    );
    assert_eq!(
        titles_for(Update::NotSaid),
        "GitHub did not say which version is newest"
    );
    assert_eq!(titles_for(Update::NoAnswer), "Could not reach GitHub");
    assert_eq!(
        titles_for(Update::Out("9.2.0".into())),
        format!("utter 9.2.0 is out. You have {own}.")
    );
    assert!(words(&view(&f, Section::About).page).contains("./install.sh"));
}

/// What `utter doctor` says is shown as it is: its words may hold paths and commands.
#[test]
fn the_check_shows_what_it_found() {
    let mut f = facts("");
    f.state.checkup = Checkup::Done {
        found: Vec::new(),
        fine: 14,
    };
    let page = view(&f, Section::About).page;
    assert!(
        row(&page, "No problems found").sub == Some(Sub::Text("All 14 checks were fine.".into()))
    );
    let found = |problem, title| Found {
        title,
        problem,
        text: "it is **odd**.".into(),
        fix: Some("utter restart".into()),
    };
    f.state.checkup = Checkup::Done {
        found: vec![found(true, "Login service"), found(false, "Memory")],
        fine: 12,
    };
    let page = view(&f, Section::About).page;
    assert_eq!(
        buttons(row(&page, "1 problem found")),
        [("Check Again", Press::Act(Action::CheckUp))]
    );
    let service = row(&page, "Login service");
    assert_eq!(
        service.sub,
        Some(Sub::Plain(
            "it is **odd**.\nTo fix it: utter restart".into()
        ))
    );
    assert!(matches!(&service.control, Control::Badge(Mark::Warn, _)));
    assert_eq!(row(&page, "Memory").control, Control::Nothing);
}

#[test]
fn advanced_shows_each_app_or_says_there_is_none() {
    let mut f = facts("clients.notes.wait_seconds = 30\n");
    f.apps = vec!["cli".parse().expect("name"), "notes".parse().expect("name")];
    let page = view(&f, Section::Advanced).page;
    let notes = number(&page, "Longest wait for notes");
    assert_eq!((notes.value, notes.min, notes.max), (30, 0, 120));
    assert_eq!(
        number(&page, "Longest wait for the utter command").value,
        10
    );
    f.apps.clear();
    assert!(words(&view(&f, Section::Advanced).page).contains("No app is set up to use utter"));
}

/// Each row says its default, and says it right.
#[test]
fn advanced_rows_name_their_defaults() {
    let page = page("", Section::Advanced);
    for r in rows(&page) {
        let Some(Sub::Text(text)) = &r.sub else {
            panic!("{} says nothing", r.title);
        };
        let default = text.split("Default: ").nth(1).expect("default");
        match &r.control {
            Control::Number(n) => assert!(default.starts_with(&n.value.to_string()), "{text}"),
            Control::Switch { on, .. } => {
                assert_eq!(default, if *on { "on." } else { "off." });
            }
            Control::PopUp { choices, .. } => {
                let on = choices.iter().find(|c| c.checked).expect("one");
                assert_eq!(default, format!("{}.", on.label));
            }
            _ => assert_eq!(default, "on."),
        }
    }
}

fn set(key: &str, value: &str) -> Job {
    Job::Set {
        key: key.into(),
        value: value.into(),
    }
}

#[test]
fn clicks_become_jobs() {
    assert_eq!(
        job(Click::Switch(Switch::Setting("sounds"), false)),
        set("sounds", "false")
    );
    assert_eq!(
        job(Click::Switch(Switch::Login, true)),
        Job::Act(Action::LoginOn)
    );
    assert_eq!(
        job(Click::Press(Press::Act(Action::Stop))),
        Job::Act(Action::Stop)
    );
    assert_eq!(job(Click::Press(Press::ShowFile)), Job::ShowFile);
    assert_eq!(job(Click::Press(Press::Reset)), Job::Reset);
    // A menu's choice carries the file's own text, quotes and all.
    assert_eq!(
        job(Click::Choice {
            key: "dictation_key",
            value: "\"fn\"".into()
        }),
        set("dictation_key", "fn")
    );
}

#[test]
fn a_number_outside_the_range_is_refused_in_plain_words() {
    let seconds = number(
        &page("", Section::General),
        "Show a problem in the capsule for",
    );
    let typed = |text: &str| {
        job(Click::Number {
            number: seconds.clone(),
            text: text.into(),
        })
    };
    assert_eq!(typed(" 5 "), set("indicator_message_seconds", "5"));
    for wrong in ["0", "31", "two", "-3", "2.5", "", "99999999999"] {
        assert_eq!(
            typed(wrong),
            Job::Refuse(Problem {
                key: Some("indicator_message_seconds".into()),
                text: "“Show a problem in the capsule for” takes a whole number from 1 to 30."
                    .into(),
            }),
            "{wrong}"
        );
    }
}

#[test]
fn what_cannot_be_undone_asks_first() {
    let f = facts("");
    let asks = |press| question(&Click::Press(press), &f);
    let alert = |press| match asks(press) {
        Some(Question::Alert(a)) => a,
        other => panic!("{press:?}: {other:?}"),
    };
    assert!(alert(Press::Act(Action::ClearHistory)).danger);
    assert!(alert(Press::Act(Action::RemoveModel(SMALL))).danger);
    assert!(alert(Press::Reset).danger);
    let licence = alert(Press::Act(Action::Download(SMALL)));
    assert!(!licence.danger);
    // Every licence that is accepted with it.
    let small = models::find(SMALL).expect("listed");
    let silence = models::silence_for(models::LIST, small).expect("listed");
    for e in [small, silence] {
        assert!(licence.text.contains(e.licence), "{}", licence.text);
        assert!(licence.text.contains(e.licence_url), "{}", licence.text);
    }
    assert_eq!(
        asks(Press::Act(Action::Uninstall { keychain: false })),
        Some(Question::Uninstall)
    );
    for press in [
        Press::Act(Action::Stop),
        Press::Act(Action::CheckForUpdate),
        Press::ShowFile,
    ] {
        assert_eq!(asks(press), None);
    }
}

/// The same question as the menu, in the same cases.
#[test]
fn paste_live_asks_as_the_menu_does() {
    let asks = |now: &str, choice: &str| {
        let f = facts(&format!("dictation_live = \"{now}\"\n"));
        let page = view(&f, Section::Dictation).page;
        let radio = rows(&page)
            .into_iter()
            .find(|r| r.title.starts_with(choice))
            .and_then(|r| r.radio.clone())
            .expect(choice);
        let click = Click::Choice {
            key: radio.key,
            value: radio.value,
        };
        question(&click, &f)
    };
    assert_eq!(asks("off", "Paste live"), Some(Question::PasteLive));
    assert_eq!(asks("preview", "Paste live"), Some(Question::PasteLive));
    assert_eq!(asks("paste", "Paste live"), None);
    assert_eq!(asks("off", "Preview"), None);
    assert_eq!(asks("paste", "Off"), None);
}

#[test]
fn uninstall_lists_what_is_really_there() {
    let mut f = facts("");
    let all = |f: &Facts| format!("{:?}", uninstall_sheet(f));
    assert!(all(&f).contains("the speech model (731 MB)"));
    assert!(
        all(&f).contains("(`~/code/utter`)"),
        "what stays: {}",
        all(&f)
    );
    assert!(all(&f).contains("your last 3 dictations"));
    f.state.history.truncate(1);
    f.state.disk = vec![(BIG, Disk::Here), (SMALL, Disk::Here)];
    assert!(
        all(&f).contains("the speech models (1.2 GB)"),
        "{}",
        all(&f)
    );
    assert!(all(&f).contains("your last dictation,"));
    f.state.history.clear();
    f.state.disk.clear();
    assert!(!all(&f).contains("speech model"));
    assert!(!all(&f).contains("dictation"));
}

fn removal_words(f: &Facts) -> String {
    let removal = f.state.removal.as_ref().expect("removing");
    format!("{:?}", removal::screen(f, removal))
}

#[test]
fn uninstalling_says_what_is_still_there() {
    let pretend = |p| {
        let mut f = facts("");
        f.state = TrialDaemon::pretending(p).state();
        f
    };
    let f = pretend(Pretend::Removing);
    let s = removal_words(&f);
    assert!(s.contains("leave this window open"), "{s}");
    assert!(
        !s.contains("Close") && !s.contains("removed"),
        "not yet: {s}"
    );

    let s = removal_words(&pretend(Pretend::Removed));
    for text in [
        "utter is removed",
        "signing keychain",
        "~/code/utter",
        "Quit",
    ] {
        assert!(s.contains(text), "{text}: {s}");
    }
    let s = removal_words(&pretend(Pretend::RemovedPartly));
    for text in [
        "not completely removed",
        "Could not remove /Applications/utter.app",
        "run utter uninstall in Terminal",
        "scripts/uninstall.sh in ~/code/utter",
        "signing keychain",
        "Quit",
    ] {
        assert!(s.contains(text), "{text}: {s}");
    }
    assert!(!s.contains("\"utter is removed\""), "{s}");
}

#[test]
fn nothing_overlaps_while_uninstalling() {
    for p in [Pretend::Removing, Pretend::Removed, Pretend::RemovedPartly] {
        let mut f = facts("");
        f.state = TrialDaemon::pretending(p).state();
        let screen = removal::screen(&f, f.state.removal.as_ref().expect("removing"));
        let placed = screen::place_screen(&screen, 680.0, 60.0, &FakeRuler);
        tidy(&placed.pieces, 680.0, placed.height);
        let foot = screen::place_foot(&screen.foot, 680.0, &FakeRuler);
        tidy(&foot.pieces, 680.0, screen::FOOT);
    }
}

/// Saving a setting would make utter's folder again.
#[test]
fn nothing_is_written_once_uninstalling_began() {
    struct Gone(bool);
    impl Daemon for Gone {
        fn state(&self) -> State {
            State {
                removal: self.0.then_some(removal::Removal::Running),
                ..TrialDaemon::default().state()
            }
        }
        fn act(&mut self, action: Action) -> Result<(), String> {
            assert!(!self.0, "{action:?} after uninstalling began");
            self.0 = matches!(action, Action::Uninstall { .. });
            Ok(())
        }
    }
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("config.toml");
    let (tx, rx) = mpsc::channel();
    let mut tx = Some(tx);
    let uninstall = Job::Act(Action::Uninstall { keychain: false });
    // In one go with it, and once its screen is shown.
    for job in [uninstall, set("sounds", "false"), Job::Act(Action::Start)] {
        tx.as_ref().expect("open").send(job).expect("send");
    }
    let mut shown = 0;
    serve(&rx, &file, Gone(false), &mut |_| {}, &mut |f| {
        shown += 1;
        if f.state.removal.is_some()
            && let Some(tx) = tx.take()
        {
            tx.send(set("sounds", "false")).expect("send");
            tx.send(Job::Reset).expect("send");
        }
    });
    assert!(shown >= 2 && !file.exists());
}

/// A picture may show dictations: only its owner can read it, and it never goes where a
/// link points or over a file that is there.
#[test]
fn a_picture_is_a_new_private_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("a.png");
    write_new(&file, b"picture").expect("written");
    let mode = std::fs::metadata(&file)
        .expect("there")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(write_new(&file, b"again").is_err(), "it is there already");
    assert_eq!(std::fs::read(&file).expect("read"), b"picture");
    let (link, target) = (dir.path().join("b.png"), dir.path().join("target"));
    std::os::unix::fs::symlink(&target, &link).expect("link");
    assert!(write_new(&link, b"picture").is_err());
    assert!(!target.exists());
}

#[test]
fn long_paths_start_at_the_home_folder() {
    let home = Path::new("/Users/x");
    assert_eq!(
        short_path(Path::new("/Users/x/.utter/config.toml"), Some(home)),
        "~/.utter/config.toml"
    );
    assert_eq!(
        short_path(Path::new("/tmp/a/config.toml"), Some(home)),
        "/tmp/a/config.toml"
    );
}

/// Quit in the Dock ends utter too, once everything that waited is done; closing the window
/// does not.
#[test]
fn only_quit_in_the_dock_stops_utter_at_the_end() {
    /// Counts how often it was told to stop utter at its end.
    struct Ends(Spy, std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Daemon for Ends {
        fn state(&self) -> State {
            self.0.state()
        }
        fn act(&mut self, action: Action) -> Result<(), String> {
            self.0.act(action)
        }
        fn stop_at_the_end(&mut self) {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    for (jobs, times) in [
        (vec![Job::Refresh], 0),
        (vec![Job::Act(Action::CheckUp), Job::StopAtTheEnd], 1),
    ] {
        let dir = tempfile::tempdir().expect("dir");
        let (tx, rx) = mpsc::channel();
        for job in jobs {
            tx.send(job).expect("send");
        }
        drop(tx);
        let (spy, told) = (Spy::default(), std::sync::Arc::default());
        let daemon = Ends(spy, std::sync::Arc::clone(&told));
        let file = dir.path().join("config.toml");
        serve(&rx, &file, daemon, &mut |_| {}, &mut |_| {});
        assert_eq!(told.load(std::sync::atomic::Ordering::Relaxed), times);
    }
}

#[test]
fn only_the_docks_own_quit_means_all_of_utter() {
    let dock = Some("com.apple.dock");
    assert!(quits_everything(dock, false));
    // Logging out or shutting down: utter is ended by macOS, and must start at the next login.
    assert!(!quits_everything(dock, true));
    // utter itself (its menu's Quit, or the installer), another app, and ⌘Q or ×.
    for asker in [Some("local.utter"), Some("com.apple.ActivityMonitor"), None] {
        assert!(!quits_everything(asker, false));
    }
}

#[derive(Clone, Default)]
struct Spy(std::sync::Arc<std::sync::Mutex<Vec<Action>>>);

impl Daemon for Spy {
    fn state(&self) -> State {
        State {
            run: Run::Stopped,
            ..TrialDaemon::default().state()
        }
    }
    fn act(&mut self, action: Action) -> Result<(), String> {
        self.0.lock().expect("lock").push(action);
        Err("refused".into())
    }
}

/// Runs `jobs` against a settings file holding `text`; what was shown, what the daemon
/// was asked, and the file afterwards.
fn served(text: &str, jobs: Vec<Job>) -> (Vec<Facts>, Vec<Action>, String) {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("config.toml");
    std::fs::write(&file, text).expect("write");
    let (tx, rx) = mpsc::channel();
    for j in jobs {
        tx.send(j).expect("send");
    }
    drop(tx);
    let spy = Spy::default();
    let mut shown = Vec::new();
    serve(&rx, &file, spy.clone(), &mut |_| {}, &mut |f| shown.push(f));
    let acts = spy.0.lock().expect("lock").clone();
    (shown, acts, std::fs::read_to_string(&file).expect("read"))
}

/// Closing the window right after a click still saves it.
#[test]
fn waiting_changes_are_saved_after_the_window_is_gone() {
    let (_, _, text) = served(
        "# mine\nsounds = true # loud\n",
        vec![
            job(Click::Switch(Switch::Setting("sounds"), false)),
            job(Click::Switch(Switch::Setting("notifications"), false)),
        ],
    );
    assert_eq!(
        text,
        "notifications = false\n# mine\nsounds = false # loud\n"
    );
}

#[test]
fn the_same_value_does_not_rewrite_the_file() {
    let same = job(Click::Switch(Switch::Setting("sounds"), true));
    let (_, _, text) = served("# nothing set\n", vec![same]);
    assert_eq!(text, "# nothing set\n");
}

#[test]
fn a_broken_file_is_left_alone_and_the_controls_go_back() {
    let (shown, _, text) = served(
        "sounds = maybe\n",
        vec![job(Click::Switch(Switch::Setting("sounds"), false))],
    );
    assert_eq!(text, "sounds = maybe\n");
    let last = shown.last().expect("shown");
    assert!(last.settings.is_err());
    // Shown once at the start and once more for the click, though nothing changed.
    assert_eq!(shown.len(), 2);
}

/// Something that takes long fails after its click was dealt with.
#[test]
fn a_late_failure_is_shown_until_the_next_click() {
    struct Late(Option<String>);
    impl Daemon for Late {
        fn state(&self) -> State {
            TrialDaemon::default().state()
        }
        fn act(&mut self, _: Action) -> Result<(), String> {
            self.0 = Some("the disk is full".into());
            Ok(())
        }
        fn failure(&mut self) -> Option<String> {
            self.0.take()
        }
    }
    let dir = tempfile::tempdir().expect("dir");
    let (tx, rx) = mpsc::channel();
    let mut shown = Vec::new();
    tx.send(Job::Act(Action::Start)).expect("send");
    let file = dir.path().join("config.toml");
    let mut tx = Some(tx);
    serve(&rx, &file, Late(None), &mut |_| {}, &mut |f| {
        // One more click once the failure is on screen, then the window closes.
        if f.problem.is_some()
            && let Some(tx) = tx.take()
        {
            tx.send(Job::Refresh).expect("send");
        }
        shown.push(f.problem.map(|p| p.text));
    });
    assert_eq!(shown, [None, Some("the disk is full".into()), None]);
}

/// While nobody can see the window it does not ask utter, so what it knows may be old.
#[test]
fn opening_the_app_again_starts_an_utter_that_stopped_unseen() {
    let (_, acts, _) = served("", vec![Job::Watch(false), Job::Opened]);
    assert_eq!(acts, [Action::Start]);
    // Also right after a click.
    let (_, acts, _) = served("", vec![Job::Refresh, Job::Opened]);
    assert_eq!(acts, [Action::Start]);

    /// `Spy`, in another state.
    struct In(State, Spy);
    impl Daemon for In {
        fn state(&self) -> State {
            self.0.clone()
        }
        fn act(&mut self, action: Action) -> Result<(), String> {
            self.1.act(action)
        }
    }
    let usual = TrialDaemon::default().state();
    let stopped = |s: State| State {
        run: Run::Stopped,
        ..s
    };
    let setup = TrialDaemon::pretending(Pretend::SetupModel).state();
    let removing = TrialDaemon::pretending(Pretend::Removing).state();
    assert!(setup.setup.is_some() && removing.removal.is_some());
    for state in [usual, stopped(setup), stopped(removing)] {
        let dir = tempfile::tempdir().expect("dir");
        let (tx, rx) = mpsc::channel();
        tx.send(Job::Opened).expect("send");
        drop(tx);
        let spy = Spy::default();
        let file = dir.path().join("config.toml");
        serve(&rx, &file, In(state, spy.clone()), &mut |_| {}, &mut |_| {});
        assert!(spy.0.lock().expect("lock").is_empty());
    }
}

#[test]
fn a_refused_action_is_shown() {
    let (shown, acts, _) = served("", vec![Job::Act(Action::Stop)]);
    assert_eq!(acts, [Action::Stop]);
    assert_eq!(
        shown
            .last()
            .and_then(|f| f.problem.clone())
            .map(|p| p.text)
            .as_deref(),
        Some("refused")
    );
}

/// The last thing shown after `jobs`, and the file.
fn after(text: &str, jobs: Vec<Job>) -> (Facts, String) {
    let (shown, _, text) = served(text, jobs);
    (shown.last().expect("shown").clone(), text)
}

#[test]
fn fn_and_tap_are_refused_together() {
    let (f, text) = after(
        "dictation_mode = \"tap\"\n",
        vec![set("dictation_key", "fn")],
    );
    assert_eq!(text, "dictation_mode = \"tap\"\n");
    let p = f.problem.expect("says why");
    assert_eq!(p.key.as_deref(), Some("dictation_key"));
    assert_eq!(p.text, "fn works with “Hold while speaking” only.");
    let (f, text) = after(
        "dictation_key = \"fn\"\n",
        vec![set("dictation_mode", "tap")],
    );
    assert_eq!(text, "dictation_key = \"fn\"\n");
    assert!(f.problem.is_some());
    // Going back to a pair that fits is always possible.
    let both = "dictation_key = \"fn\"\ndictation_mode = \"tap\"\n";
    let (f, text) = after(both, vec![set("dictation_mode", "hold")]);
    assert_eq!(f.problem, None);
    assert!(text.contains("dictation_mode = \"hold\""));
}

#[test]
fn the_most_memory_stays_above_the_normal_memory() {
    for (key, value) in [("memory_limit_mb", "600"), ("memory_target_mb", "1300")] {
        let (f, text) = after("# mine\n", vec![set(key, value)]);
        assert_eq!(text, "# mine\n");
        let p = f.problem.expect("says why");
        assert_eq!(p.key.as_deref(), Some(key));
        assert_eq!(
            p.text,
            "“Most memory” (now 1300 MB) must stay above “Normal memory” (now 600 MB)."
        );
    }
}

#[test]
fn an_apps_wait_is_written_once() {
    let key = "clients.notes.wait_seconds";
    let (_, text) = after("", vec![set(key, "10")]);
    assert_eq!(text, "", "it is 10 already");
    let (f, text) = after("", vec![set(key, "30"), set(key, "30")]);
    assert_eq!(f.problem, None);
    assert_eq!(text, "clients.notes.wait_seconds = 30\n");
    assert_eq!(f.apps.len(), 1, "an app in the file is known");
    let (f, _) = after("[clients.notes]\nwait_seconds = 5\n", vec![set(key, "30")]);
    assert!(
        f.problem
            .expect("says why")
            .text
            .contains("Change it in the file")
    );
}

#[test]
fn apps_with_a_key_are_known() {
    let dir = tempfile::tempdir().expect("dir");
    // A new folder, which utter makes private.
    let home = UtterHome::at(dir.path().join("utter"));
    home.ensure().expect("home");
    let store = ClientStore::new(&home);
    store.add(&"notes".parse().expect("name")).expect("added");
    let config = parse_config("clients.zed.wait_seconds = 3").expect("valid");
    let names: Vec<String> = known_apps(&home.config_file(), Some(&config))
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(names, ["notes", "zed"]);
}

/// Whatever the two memory values were, both get back to their defaults; other pages'
/// settings and the sandbox stay.
#[test]
fn reset_puts_only_the_advanced_page_back() {
    for (target, limit) in [(100, 200), (5000, 9000), (600, 700)] {
        let text = format!(
            "sounds = false\nworker_sandbox = false\nmemory_target_mb = {target}\n\
             memory_limit_mb = {limit}\nlog_level = \"debug\"\nuse_hints = true\n\
             clients.notes.wait_seconds = 30\n"
        );
        let (f, _) = after(&text, vec![Job::Reset]);
        assert_eq!(f.problem, None);
        let config = f.settings.expect("valid");
        let wanted = Config {
            sounds: false,
            worker_sandbox: false,
            clients: config.clients.clone(),
            ..Config::default()
        };
        assert_eq!(config, wanted);
        assert_eq!(
            config.wait_of(&"notes".parse().expect("name")).as_secs(),
            10
        );
    }
}

#[test]
fn reset_covers_every_setting_of_its_page() {
    let mut keys: Vec<String> = rows(&page("", Section::Advanced))
        .iter()
        .filter_map(|r| match &r.control {
            Control::Number(n) => Some(n.key.clone()),
            Control::Switch {
                switch: Switch::Setting(key),
                ..
            }
            | Control::PopUp { key, .. } => Some((*key).to_owned()),
            _ => None,
        })
        .collect();
    keys.sort();
    let mut reset: Vec<_> = ADVANCED.to_vec();
    reset.sort_unstable();
    assert_eq!(keys, reset);
}

/// A refused value is not lost behind a change that worked, made right after it.
#[test]
fn the_first_problem_of_a_batch_is_the_one_shown() {
    let refused = Job::Refuse(Problem {
        key: None,
        text: "no".into(),
    });
    let (f, _) = after("", vec![refused, set("sounds", "false")]);
    assert_eq!(f.problem.map(|p| p.text).as_deref(), Some("no"));
}

#[test]
fn an_edit_from_outside_shows_up() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("config.toml");
    let (tx, rx) = mpsc::channel();
    let (shown_tx, shown) = mpsc::channel();
    let path = file.clone();
    let thread = std::thread::spawn(move || {
        serve(&rx, &path, Spy::default(), &mut |_| {}, &mut |f| {
            let _ = shown_tx.send(f);
        });
    });
    let sounds = |f: Facts| f.settings.expect("valid").sounds;
    let wait = Duration::from_secs(10);
    assert!(sounds(shown.recv_timeout(wait).expect("first")));
    std::fs::write(&file, "sounds = false\n").expect("write");
    assert!(!sounds(shown.recv_timeout(wait).expect("changed")));
    drop(tx);
    thread.join().expect("ends when the window is gone");
}

#[test]
fn the_trial_daemon_only_pretends() {
    let mut d = TrialDaemon::default();
    assert_eq!(d.state().run, Run::Running { model_loaded: true });
    d.act(Action::Unload).expect("ok");
    assert_eq!(
        d.state().run,
        Run::Running {
            model_loaded: false
        }
    );
    d.act(Action::Stop).expect("ok");
    assert_eq!(d.state().run, Run::Stopped);
    d.act(Action::Restart).expect("ok");
    assert!(matches!(d.state().run, Run::Running { .. }));
    d.act(Action::LoginOff).expect("ok");
    assert!(!d.state().at_login);
    d.act(Action::SetUp(Permission::Paste)).expect("ok");
    assert_eq!(d.state().grants.paste, crate::permissions::Grant::Allowed);
    d.act(Action::ClearHistory).expect("ok");
    assert!(d.state().history.is_empty());
    d.act(Action::Download(SMALL)).expect("ok");
    assert!(d.state().disk.contains(&(SMALL, Disk::Getting(0))));
    d.act(Action::StopDownload).expect("ok");
    assert!(d.state().disk.contains(&(SMALL, Disk::Missing)));
    d.act(Action::CheckForUpdate).expect("ok");
    assert_eq!(d.state().update, Update::Asking);
}

#[test]
fn the_trial_daemon_writes_a_chosen_model() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("config.toml");
    let mut d = TrialDaemon::default().with_settings(file.clone());
    d.act(Action::UseModel(SMALL)).expect("ok");
    let text = std::fs::read_to_string(&file).expect("read");
    assert_eq!(text, format!("model = \"{SMALL}\"\n"));
}

#[test]
fn a_pretended_state_is_there_from_the_start() {
    let state = |p| TrialDaemon::pretending(p).state();
    assert_eq!(state(Pretend::Asking).update, Update::Asking);
    assert_eq!(state(Pretend::NoAnswer).update, Update::NoAnswer);
    assert!(matches!(state(Pretend::NewVersion).update, Update::Out(_)));
    assert_eq!(state(Pretend::Stopped).run, Run::Stopped);
    assert!(state(Pretend::NothingYet).history.is_empty());
}

#[test]
fn bold_and_code_are_marked_in_the_text() {
    assert_eq!(
        spans("**Never** keeps `x y` in **use**."),
        [
            (Face::Bold, "Never"),
            (Face::Plain, " keeps "),
            (Face::Code, "x y"),
            (Face::Plain, " in "),
            (Face::Bold, "use"),
            (Face::Plain, "."),
        ]
    );
    assert_eq!(spans("plain"), [(Face::Plain, "plain")]);
    assert_eq!(spans("2 * 3"), [(Face::Plain, "2 * 3")]);
}

/// Marks in the window's own texts always come in pairs.
#[test]
fn no_text_has_a_stray_mark() {
    let mut f = facts("");
    for update in [
        Update::NotAsked,
        Update::NotSaid,
        Update::Out("2.0.0".into()),
    ] {
        f.state.update = update;
        for section in Section::ALL {
            let all = words(&view(&f, section).page);
            assert_eq!(all.matches("**").count() % 2, 0, "{section:?}");
            assert_eq!(all.matches('`').count() % 2, 0, "{section:?}");
        }
    }
}

/// 7 points a letter, 16 a line.
pub(super) struct FakeRuler;

impl Ruler for FakeRuler {
    fn text(&self, _: Style, text: &str, room: f64) -> (f64, f64) {
        let width = text.chars().count() as f64 * 7.0;
        (width.min(room), (width / room).ceil().max(1.0) * 16.0)
    }
    fn button(&self, b: &Button) -> (f64, f64) {
        let height = match b.look {
            Look::Link | Look::More => 16.0,
            _ => 28.0,
        };
        (b.label.len() as f64 * 7.0 + 26.0, height)
    }
    fn popup(&self, title: &str) -> (f64, f64) {
        (title.chars().count() as f64 * 7.0 + 40.0, 24.0)
    }
    fn check(&self, title: &str) -> (f64, f64) {
        (title.chars().count() as f64 * 7.0 + 20.0, 16.0)
    }
    fn switch(&self) -> (f64, f64) {
        (54.0, 24.0)
    }
    fn stepper(&self) -> (f64, f64) {
        (20.0, 28.0)
    }
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// No text or control lies over another or outside `width` x `height`. A radio button covers
/// its row's texts on purpose, so that a click on them chooses it.
pub(super) fn tidy(pieces: &[(Rect, Piece)], width: f64, height: f64) {
    let solid: Vec<_> = pieces
        .iter()
        .filter(|(_, p)| {
            !matches!(
                p,
                Piece::Group
                    | Piece::Frame
                    | Piece::Tag(_)
                    | Piece::Line
                    | Piece::CodeBox
                    | Piece::Radio(_)
            )
        })
        .collect();
    for (i, (a, pa)) in solid.iter().enumerate() {
        assert!(a.x >= 0.0 && a.x + a.w <= width + 0.01, "{pa:?} {a:?}");
        assert!(a.y >= 0.0 && a.y + a.h <= height, "{pa:?} {a:?}");
        assert!(a.w > 0.0 && a.h > 0.0, "{pa:?} {a:?}");
        for (b, pb) in &solid[i + 1..] {
            // The badge sits on the corner of the app's icon.
            if matches!(pa, Piece::Icon) && matches!(pb, Piece::Mark(_)) {
                continue;
            }
            assert!(!overlap(a, b), "{pa:?} {a:?} over {pb:?} {b:?}");
        }
    }
}

#[test]
fn nothing_overlaps_or_leaves_the_page() {
    let mut f = facts("dictation_mode = \"tap\"");
    f.folder = "/a/very/long/folder/name".repeat(8);
    f.apps = vec![
        "notes".parse().expect("name"),
        "a-name-as-long-as-names-may-be-1".parse().expect("name"),
    ];
    f.state.history[0].text = "one sentence after another ".repeat(30);
    for section in Section::ALL {
        for problem in [
            None,
            trouble(None, &"a long story ".repeat(20)),
            trouble(Some("memory_limit_mb"), &"a long story ".repeat(20)),
        ] {
            f.problem = problem;
            for (run, update) in [
                (Run::Running { model_loaded: true }, Update::NotAsked),
                (Run::Stopped, Update::Out("12.10.0".into())),
                (Run::Changing(Change::Restart), Update::Asking),
                (Run::Running { model_loaded: true }, Update::NotSaid),
            ] {
                f.state.run = run;
                if update == Update::NotSaid {
                    let long = "a long story ".repeat(20);
                    f.state.unready = Some(Unready::Trouble(long.clone()));
                    f.state.other_build = Some("12.10.0".into());
                    f.state.checkup = Checkup::Done {
                        found: vec![Found {
                            title: "Start at login",
                            problem: true,
                            text: long,
                            fix: Some("utter restart".into()),
                        }],
                        fine: 3,
                    };
                }
                f.state.update = update;
                for width in [560.0, 620.0, 800.0] {
                    let placed = place(&view(&f, section).page, width, &FakeRuler);
                    tidy(&placed.pieces, width, placed.height);
                }
            }
        }
    }
    let placed = place_sheet(&uninstall_sheet(&f), 480.0, &FakeRuler);
    tidy(&placed.pieces, 480.0, placed.height);
}

/// The glue updates controls in place only when the pieces are the same kinds.
#[test]
fn a_changed_setting_keeps_the_same_pieces() {
    let pieces = |text: &str| place(&page(text, Section::General), 570.0, &FakeRuler).pieces;
    let kinds = |p: &[(Rect, Piece)]| {
        p.iter()
            .map(|(_, p)| std::mem::discriminant(p))
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds(&pieces("")), kinds(&pieces("sounds = false")));
}

#[test]
fn the_update_lines_go_to_the_folder_utter_was_built_in() {
    use std::path::Path;
    assert_eq!(
        super::pages::lines_for(Path::new("/Users/x/it's my code/utter")),
        "cd '/Users/x/it'\\''s my code/utter' && git pull && ./install.sh"
    );
    let lines = super::update_lines();
    let folder = lines
        .strip_prefix("cd '")
        .and_then(|l| l.split_once('\''))
        .expect("a folder")
        .0;
    assert!(Path::new(folder).join("install.sh").is_file(), "{lines}");
}

/// A window that is covered or in the Dock costs nothing: utter is asked again only once the
/// user can see it.
#[test]
fn nothing_is_looked_up_while_the_window_cannot_be_seen() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counts(Arc<AtomicUsize>, Option<Pretend>);
    impl Daemon for Counts {
        fn state(&self) -> State {
            self.0.fetch_add(1, Ordering::Relaxed);
            let mut state = TrialDaemon::default().state();
            if let Some(what) = self.1 {
                let pretended = TrialDaemon::pretending(what).state();
                (state.setup, state.recording) = (pretended.setup, pretended.recording);
            }
            state
        }
        fn act(&mut self, _: Action) -> Result<(), String> {
            Err("no".into())
        }
    }
    // Setup goes on beside System Settings, which may cover it; a recording takes minutes.
    for (what, looks_while_hidden) in [
        (None, false),
        (Some(Pretend::SetupWelcome), true),
        (Some(Pretend::RecordingRunning), true),
        (Some(Pretend::RecordingStopped), false),
    ] {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("config.toml");
        let looks = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let daemon = Counts(looks.clone(), what);
        let worker = std::thread::spawn(move || {
            let mut shown = Vec::new();
            serve(&rx, &file, daemon, &mut |_| {}, &mut |f| shown.push(f));
            shown
        });
        tx.send(Job::Act(Action::Start)).expect("send");
        tx.send(Job::Watch(false)).expect("send");
        std::thread::sleep(Duration::from_millis(600));
        let before = looks.load(Ordering::Relaxed);
        std::thread::sleep(POLL + Duration::from_millis(600));
        let hidden = looks.load(Ordering::Relaxed);
        assert_eq!(hidden > before, looks_while_hidden, "{what:?}");
        tx.send(Job::Watch(true)).expect("send");
        std::thread::sleep(Duration::from_millis(600));
        assert!(looks.load(Ordering::Relaxed) > hidden, "looks at once");
        drop(tx);
        let shown = worker.join().expect("worker");
        // Coming into sight is no answer to a click: what is typed and the problem stay.
        let last = shown.last().expect("shown");
        assert_eq!(last.answers, 1);
        assert!(last.problem.is_some());
    }
}

/// Whoever clicks sees the window, whatever macOS said about it last: the result of
/// something that takes long must still show up.
#[test]
fn a_click_is_followed_up_even_if_the_window_was_thought_hidden() {
    use std::cell::Cell;
    struct Slow(Cell<u32>);
    impl Daemon for Slow {
        fn state(&self) -> State {
            self.0.set(self.0.get() + 1);
            let mut state = TrialDaemon::default().state();
            // At the start and right after the click it still goes on.
            state.run = if self.0.get() <= 2 {
                Run::Changing(Change::Restart)
            } else {
                Run::Stopped
            };
            state
        }
        fn act(&mut self, _: Action) -> Result<(), String> {
            Ok(())
        }
    }
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("config.toml");
    let (tx, rx) = mpsc::channel();
    let (over, ended) = mpsc::channel();
    tx.send(Job::Watch(false)).expect("send");
    tx.send(Job::Act(Action::Restart)).expect("send");
    std::thread::spawn(move || {
        serve(&rx, &file, Slow(Cell::new(0)), &mut |_| {}, &mut |f| {
            if f.state.run == Run::Stopped {
                let _ = over.send(());
            }
        });
    });
    let shown = ended.recv_timeout(POLL * 5);
    drop(tx);
    shown.expect("the end of the restart is shown");
}
