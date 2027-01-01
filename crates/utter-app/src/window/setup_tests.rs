use super::layout::{Piece, Style};
use super::screen::{FOOT, place_foot, place_screen};
use super::setup::*;
use super::tests::{BIG, COHERE, FakeRuler, facts, tidy};
use super::trial::{Pretend, TrialDaemon};
use super::*;

const ALL: Grants = grants(Grant::Allowed, Grant::Allowed, Grant::Allowed);

const fn grants(mic: Grant, keys: Grant, paste: Grant) -> Grants {
    Grants { mic, keys, paste }
}

/// A new Mac, at `step`.
fn at(step: Step) -> Facts {
    let mut f = facts("");
    f.state = TrialDaemon::pretending(Pretend::SetupWelcome).state();
    setup(&mut f).progress.step = step;
    f
}

fn setup(f: &mut Facts) -> &mut Setup {
    f.state.setup.as_mut().expect("in setup")
}

fn shown(f: &Facts) -> Screen {
    screen(f, f.state.setup.as_ref().expect("in setup"))
}

fn lines(s: &Screen) -> Vec<&Line> {
    s.parts
        .iter()
        .flat_map(|p| match p {
            Part::Lines(l) | Part::Card(_, l) => l.iter().collect(),
            Part::Hero(..) | Part::Title(..) => Vec::new(),
        })
        .collect()
}

/// Every button on the screen: its label, what it does, whether it can be pressed.
fn buttons(s: &Screen) -> Vec<(&'static str, Press, bool)> {
    lines(s)
        .into_iter()
        .filter_map(|l| match l {
            Line::Buttons(b) => Some(b),
            _ => None,
        })
        .flatten()
        .chain(&s.foot.buttons)
        .map(|b| (b.label, b.press, b.enabled))
        .collect()
}

fn button(s: &Screen, label: &str) -> (Press, bool) {
    let all = buttons(s);
    let b = all.iter().find(|(l, ..)| *l == label);
    let b = b.unwrap_or_else(|| panic!("no {label} in {all:?}"));
    (b.1, b.2)
}

fn has(s: &Screen, label: &str) -> bool {
    buttons(s).iter().any(|(l, ..)| *l == label)
}

fn words(s: &Screen) -> String {
    format!("{s:?}")
}

fn heads(s: &Screen) -> Vec<(&str, &Shown)> {
    lines(s)
        .into_iter()
        .filter_map(|l| match l {
            Line::Head { title, state, .. } => Some((title.as_str(), state)),
            _ => None,
        })
        .collect()
}

/// The title of the card to look at now.
fn active(s: &Screen) -> Option<&str> {
    s.parts.iter().find_map(|p| match p {
        Part::Card(true, l) => match &l[0] {
            Line::Head { title, .. } => Some(title.as_str()),
            _ => None,
        },
        _ => None,
    })
}

#[test]
fn the_permissions_come_before_the_model() {
    use Step::{Model, Permissions, TryIt, Welcome};
    assert_eq!(Step::ALL, [Welcome, Permissions, Model, TryIt]);
    assert_eq!(Welcome.next(), Some(Permissions));
    assert_eq!(Permissions.next(), Some(Model));
    assert_eq!((TryIt.next(), Welcome.back()), (None, None));
    assert_eq!(Model.back(), Some(Permissions));
}

#[test]
fn the_first_screen_only_explains() {
    let s = shown(&at(Step::Welcome));
    assert_eq!(
        buttons(&s),
        [("Continue", Press::Act(Action::Next), true)],
        "nothing is asked for yet"
    );
    assert!(words(&s).contains("Your voice stays on this Mac"));
    // How long setup takes was never measured.
    assert_eq!(s.foot.note, "utter understands English for now.");
}

#[test]
fn a_mac_that_cannot_run_utter_stops_at_the_first_screen() {
    let mut f = at(Step::Welcome);
    setup(&mut f).mac.fits = false;
    let s = shown(&f);
    assert!(!button(&s, "Continue").1);
    assert!(words(&s).contains("Apple Silicon"));
}

#[test]
fn one_permission_is_open_at_a_time_and_continue_waits_for_all() {
    let mut f = at(Step::Permissions);
    for (seen, open) in [
        (
            grants(Grant::NotAsked, Grant::Denied, Grant::Denied),
            Some("Microphone"),
        ),
        (
            grants(Grant::Allowed, Grant::Denied, Grant::Denied),
            Some("Input Monitoring"),
        ),
        (
            grants(Grant::Allowed, Grant::Allowed, Grant::Denied),
            Some("Paste for you"),
        ),
        (ALL, None),
    ] {
        setup(&mut f).seen = Seen::Grants(seen);
        let s = shown(&f);
        assert_eq!(active(&s), open);
        assert_eq!(button(&s, "Continue").1, open.is_none());
        assert_eq!(heads(&s).len(), 3);
    }
    assert!(words(&shown(&f)).contains("All three are allowed"));
}

#[test]
fn nothing_is_open_before_macos_was_looked_at() {
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Looking;
    let s = shown(&f);
    assert_eq!(active(&s), None);
    assert!(!button(&s, "Continue").1);
    assert!(heads(&s).iter().all(|(_, s)| matches!(s, Shown::Busy(_))));
}

/// Nobody is stuck because utter.app could not be opened for the look.
#[test]
fn a_failed_look_says_so_and_lets_the_user_go_on() {
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Failed;
    let s = shown(&f);
    assert!(button(&s, "Continue").1);
    assert!(words(&s).contains("could not look"));
}

#[test]
fn each_permission_says_what_it_allows_before_its_button() {
    let mut f = at(Step::Permissions);
    for seen in [
        grants(Grant::NotAsked, Grant::Denied, Grant::Denied),
        grants(Grant::Allowed, Grant::Denied, Grant::Denied),
        grants(Grant::Allowed, Grant::Allowed, Grant::Denied),
    ] {
        for chosen_apps in [true, false] {
            f.state.chosen_apps = chosen_apps;
            setup(&mut f).seen = Seen::Grants(seen);
            let s = shown(&f);
            let all = lines(&s);
            let place = |what: &dyn Fn(&Line) -> bool| all.iter().position(|l| what(l));
            let says = place(&|l| matches!(l, Line::Text(t) if t.contains("What it allows")));
            let asks = place(&|l| matches!(l, Line::Buttons(_)));
            assert!(says.expect("said") < asks.expect("asked"));
        }
    }
}

#[test]
fn after_three_tries_it_asks_no_more_but_can_go_on() {
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Grants(grants(Grant::Allowed, Grant::Denied, Grant::Allowed));
    f.state.chosen_apps = true;
    let ask = Press::Act(Action::SetUp(Permission::Keys));
    assert_eq!(button(&shown(&f), "Open System Settings").0, ask);
    for _ in 1..MAX_TRIES {
        assert!(setup(&mut f).progress.try_once_more(Permission::Keys));
        let s = shown(&f);
        assert_eq!(button(&s, "Open It Again").0, ask);
        assert_eq!(heads(&s)[1].1, &Shown::Busy("Waiting for you"));
    }
    assert!(setup(&mut f).progress.try_once_more(Permission::Keys));
    assert!(!setup(&mut f).progress.try_once_more(Permission::Keys));
    let s = shown(&f);
    assert!(buttons(&s).iter().all(|(_, press, _)| *press != ask));
    assert_eq!(
        button(&s, "Go On Without It").0,
        Press::Act(Action::Later(Permission::Keys))
    );
    assert!(
        words(&s).contains("switch on **utter**"),
        "it may still work"
    );
}

#[test]
fn what_is_left_says_what_will_not_work() {
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Grants(grants(Grant::Denied, Grant::Denied, Grant::Denied));
    for (what, says) in [
        (Permission::Mic, "utter cannot hear you"),
        (Permission::Keys, "utter does not notice your key"),
        (Permission::Paste, "utter will copy your words"),
    ] {
        assert!(!words(&shown(&f)).contains(says));
        setup(&mut f).progress.leave(what);
        assert!(words(&shown(&f)).contains(says), "{what:?}");
    }
    let s = shown(&f);
    assert!(button(&s, "Continue").1);
    assert!(words(&s).contains("Dictation will not work yet"));
    assert_eq!(
        button(&s, "Allow It After All…").0,
        Press::Act(Action::SetUp(Permission::Paste))
    );
    // Without pasting only, all is well.
    setup(&mut f).seen = Seen::Grants(grants(Grant::Allowed, Grant::Allowed, Grant::Denied));
    let s = shown(&f);
    assert!(words(&s).contains("That is all utter needs"));
}

#[test]
fn a_refused_mic_is_sent_to_settings() {
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Grants(grants(Grant::Denied, Grant::Allowed, Grant::Allowed));
    let s = shown(&f);
    assert!(has(&s, "Open System Settings") && !has(&s, "Allow Microphone…"));
    assert!(words(&s).contains("the answer was no"));
}

/// The words on macOS's own pages differ (27.3 lets the user pick the apps).
#[test]
fn the_steps_for_pasting_follow_the_macos_version() {
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Grants(grants(Grant::Allowed, Grant::Allowed, Grant::Denied));
    f.state.chosen_apps = true;
    let new = words(&shown(&f));
    for text in [
        "System & App Protection Override",
        "Recently Requested",
        "Choose Apps",
        "do not need Override System Protections",
        "Always",
    ] {
        assert!(new.contains(text), "{text}");
        assert!(words(&paste_steps(&f)).contains(text), "{text}");
    }
    assert!(!new.contains("Accessibility"));
    f.state.chosen_apps = false;
    let old = words(&shown(&f));
    assert!(old.contains("Accessibility list") && !old.contains("Choose Apps"));
}

#[test]
fn dictation_that_is_off_needs_no_permission() {
    let mut f = at(Step::Permissions);
    f.settings = parse_config("dictation = false").map_err(|e| e.detail());
    let s = shown(&f);
    assert!(button(&s, "Continue").1);
    assert!(heads(&s).is_empty() && words(&s).contains("Dictation is off"));
}

#[test]
fn a_model_needs_its_licences_accepted_first() {
    let mut f = at(Step::Model);
    let s = shown(&f);
    let get = Press::Act(Action::Download(BIG));
    assert_eq!(button(&s, "Download"), (get, false));
    let links: Vec<_> = lines(&s)
        .into_iter()
        .filter_map(|l| match l {
            Line::Link(_, b) => Some((b.label, b.press)),
            _ => None,
        })
        .collect();
    let link = |id| Press::Act(Action::Open(Link::ModelLicence(id)));
    assert_eq!(links[0].1, link(BIG));
    assert_eq!(links[1].0, "MIT");
    setup(&mut f).progress.accepted = true;
    assert_eq!(button(&shown(&f), "Download"), (get, true));
    assert_eq!(question(&Click::Press(get), &f), None, "asked on screen");
    assert!(!has(&shown(&f), "Continue"), "there is no model yet");
}

/// The models on the screen: the name, whether it is picked, the word beside it.
fn offered(s: &Screen) -> Vec<(&'static str, bool, Option<&'static str>)> {
    lines(s)
        .into_iter()
        .filter_map(|l| match l {
            Line::Model {
                radio, title, tag, ..
            } => Some((*title, radio.on, *tag)),
            _ => None,
        })
        .collect()
}

#[test]
fn four_models_are_offered_and_the_first_is_picked() {
    let mut f = at(Step::Model);
    let first = ("Parakeet Unified", true, Some("Recommended"));
    let others = ["Cohere Transcribe 2 Nano", "Granite Speech 5", "TinyASR"];
    let mut all = vec![first];
    all.extend(others.map(|name| (name, false, None)));
    assert_eq!(offered(&shown(&f)), all);
    let s = words(&shown(&f));
    assert!(
        s.contains("528 MB to download") && s.contains("No live words"),
        "{s}"
    );
    // One that is only in Settings stays to be seen when it is the one in use.
    setup(&mut f).model = "parakeet-unified-en-0.6b-Q4_K_M";
    let s = offered(&shown(&f));
    assert!(
        s.contains(&("Parakeet Unified, small", true, None)),
        "{s:?}"
    );
    // No choice during a download.
    f.state.disk = vec![("parakeet-unified-en-0.6b-Q4_K_M", Disk::Getting(1))];
    assert_eq!(offered(&shown(&f)), []);
}

#[test]
fn another_model_brings_its_own_licences_and_takes_the_tick_away() {
    let mut d = TrialDaemon::pretending(Pretend::SetupModel);
    let screen_of = |d: &TrialDaemon| {
        let mut f = facts("");
        f.state = d.state();
        shown(&f)
    };
    let licences = |s: &Screen| -> Vec<_> {
        let labels = lines(s).into_iter().filter_map(|l| match l {
            Line::Link(_, b) => Some(b.label),
            _ => None,
        });
        labels.collect()
    };
    d.act(Action::Accept(true)).expect("ticked");
    assert_eq!(
        licences(&screen_of(&d)),
        ["NVIDIA Open Model License", "MIT"]
    );
    d.act(Action::ChooseModel(COHERE)).expect("picked");
    let s = screen_of(&d);
    assert_eq!(licences(&s), ["Apache License 2.0", "MIT"]);
    let get = Press::Act(Action::Download(COHERE));
    assert_eq!(button(&s, "Download"), (get, false), "not accepted yet");
    assert!(d.act(Action::Download(COHERE)).is_err());
    d.act(Action::Accept(true)).expect("ticked");
    assert!(d.act(Action::Download(BIG)).is_err(), "not the one shown");
    // Picking the same one again takes nothing away.
    d.act(Action::ChooseModel(COHERE)).expect("picked");
    d.act(Action::Download(COHERE)).expect("started");
}

#[test]
fn a_file_already_here_is_checked_and_not_downloaded() {
    let mut f = at(Step::Model);
    setup(&mut f).found = true;
    let s = shown(&f);
    assert!(has(&s, "Check the File") && !has(&s, "Download"));
    setup(&mut f).ready = true;
    let s = shown(&f);
    assert_eq!(button(&s, "Continue"), (Press::Act(Action::Next), true));
    assert!(!has(&s, "Check the File") && !has(&s, "Download"));
}

#[test]
fn a_download_shows_how_far_it_is_and_continue_waits() {
    let mut f = at(Step::Model);
    f.state.disk = vec![(BIG, Disk::Getting(366))];
    setup(&mut f).minutes = Some(2);
    let s = shown(&f);
    assert!(words(&s).contains("366 of 731 MB · about 2 minutes left"));
    assert!(lines(&s).contains(&&Line::Bar(50)));
    assert!(!button(&s, "Continue").1);
    assert_eq!(button(&s, "Cancel").0, Press::Act(Action::StopDownload));
    f.state.disk = vec![(BIG, Disk::Checking)];
    assert!(!button(&shown(&f), "Continue").1);
    // It stopped.
    f.state.disk.clear();
    setup(&mut f).progress.accepted = true;
    f.problem = Some(Problem {
        key: None,
        text: "The download failed.".into(),
    });
    let s = shown(&f);
    assert!(button(&s, "Try Again").1);
    assert!(words(&s).contains("The download failed."));
}

#[test]
fn the_try_step_names_the_key_and_what_will_happen() {
    let mut f = at(Step::TryIt);
    f.state.run = Run::Running {
        model_loaded: false,
    };
    f.state.grants = ALL;
    let s = words(&shown(&f));
    assert!(s.contains("Hold the **Right Option** key"), "{s}");
    let here = "Your words appear here by themselves";
    assert!(s.contains(here) && !s.contains("⌘V"), "{s}");
    f.state.chosen_apps = true;
    let s = words(&shown(&f));
    assert!(
        s.contains(here) && s.contains("the apps you allowed"),
        "{s}"
    );
    // utter needs no permission for its own window; the user must not think it is so everywhere.
    for grant in [Grant::NotAsked, Grant::Denied] {
        f.state.grants.paste = grant;
        for tried in [false, true] {
            setup(&mut f).progress.tried = tried;
            let s = words(&shown(&f));
            assert!(
                s.contains("In other apps, press ⌘V yourself"),
                "{tried}: {s}"
            );
        }
        setup(&mut f).progress.tried = false;
    }
    f.settings = parse_config("dictation_output = \"clipboard\"\n").map_err(|e| e.detail());
    let s = words(&shown(&f));
    assert!(
        s.contains("Press ⌘V to paste them here") && !s.contains(here),
        "{s}"
    );
    f.state.grants.mic = Grant::Denied;
    assert!(words(&shown(&f)).contains("the mic is not allowed"));
    f.state.grants = ALL;
    f.settings = parse_config("dictation_key = \"left_option\"\ndictation_mode = \"tap\"\n")
        .map_err(|e| e.detail());
    let s = words(&shown(&f));
    assert!(s.contains("Tap the **Left Option** key"), "{s}");
    f.state.run = Run::Stopped;
    assert_eq!(
        button(&shown(&f), "Start utter").0,
        Press::Act(Action::Start)
    );
    setup(&mut f).progress.tried = true;
    let s = shown(&f);
    assert!(words(&s).contains("**It works.**"));
    assert_eq!(button(&s, "Done"), (Press::Act(Action::Next), true));
}

/// No box to dictate in before the model was tested: the words would not come.
#[test]
fn the_box_comes_when_the_model_was_tested() {
    let mut f = at(Step::TryIt);
    f.state.grants = ALL;
    f.state.run = Run::Running { model_loaded: true };
    let boxed = |f: &Facts| {
        let parts = shown(f).parts;
        let lines = parts.iter().filter_map(|p| match p {
            Part::Lines(lines) => Some(lines),
            _ => None,
        });
        lines.flatten().any(|l| matches!(l, Line::TryBox))
    };
    assert!(boxed(&f));
    for (unready, says) in [
        (Unready::Loading, "getting the speech model ready"),
        (
            Unready::Checking {
                first: true,
                long: false,
            },
            "checking the speech model",
        ),
        (
            Unready::Checking {
                first: false,
                long: true,
            },
            "Your Mac seems busy. The check is taking longer than usual.",
        ),
    ] {
        f.state.unready = Some(unready);
        setup(&mut f).progress.tried = false;
        assert!(!boxed(&f));
        let s = words(&shown(&f));
        assert!(s.contains(says) && !s.contains("Hold the"), "{s}");
        // Once it worked, the box stays: the user may be writing in it.
        setup(&mut f).progress.tried = true;
        assert!(boxed(&f));
    }
    f.state.unready = None;
    f.state.run = Run::Changing(Change::Start);
    setup(&mut f).progress.tried = false;
    assert!(!boxed(&f));
}

#[test]
fn the_step_is_kept_for_the_next_window() {
    let dir = tempfile::tempdir().expect("dir");
    assert_eq!(Progress::load(dir.path()), None);
    let mut p = Progress::default();
    p.step = Step::Model;
    p.choose(COHERE);
    p.accepted = true;
    p.leave(Permission::Paste);
    assert!(p.try_once_more(Permission::Mic));
    assert!(!Progress::is_kept(dir.path()));
    p.save(dir.path()).expect("saved");
    assert!(Progress::is_kept(dir.path()));
    let next = Progress::load(dir.path()).expect("there");
    assert_eq!(next.step, Step::Model);
    assert_eq!(next.model, Some(COHERE));
    assert!(!next.accepted, "only what was downloaded stays accepted");
    assert!(next.ask(Permission::Paste).later);
    assert_eq!(next.ask(Permission::Mic), Ask::default(), "new tries");
    Progress::forget(dir.path()).expect("gone");
    Progress::forget(dir.path()).expect("nothing to forget is fine");
    assert!(!Progress::is_kept(dir.path()));
    assert_eq!(Progress::load(dir.path()), None);
    std::fs::write(dir.path().join(FILE), "{\"step\":\"dance\"}").expect("write");
    assert_eq!(Progress::load(dir.path()), None, "damaged");
}

/// Every pretended screen of setup, for the checks below.
fn every_screen() -> Vec<(Pretend, Facts)> {
    Pretend::SETUP
        .into_iter()
        .map(|p| {
            let mut f = facts("");
            f.state = TrialDaemon::pretending(p).state();
            (p, f)
        })
        .collect()
}

/// Reopening utter.app would only open this window again. Nothing needs a restart here: each
/// look at the permissions is by a new utter.app.
#[test]
fn quit_and_reopen_is_left_for_later() {
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Grants(grants(Grant::Allowed, Grant::Denied, Grant::Denied));
    assert!(setup(&mut f).progress.try_once_more(Permission::Keys));
    let s = words(&shown(&f));
    assert!(
        s.contains("If macOS offers Quit & Reopen, choose **Later** in that window."),
        "{s}"
    );
}

#[test]
fn every_step_can_be_pretended() {
    let steps: Vec<Step> = every_screen()
        .iter_mut()
        .map(|(_, f)| setup(f).progress.step)
        .collect();
    for step in Step::ALL {
        assert!(steps.contains(&step), "{step:?}");
    }
}

#[test]
fn nothing_overlaps_on_a_setup_screen() {
    for (p, mut f) in every_screen() {
        for problem in [None, Some("a long story ".repeat(20))] {
            f.problem = problem.map(|text| Problem { key: None, text });
            for screen in [shown(&f), paste_steps(&f)] {
                let placed = place_screen(&screen, 680.0, 64.0, &FakeRuler);
                assert!(placed.height > 100.0, "{p:?}");
                tidy(&placed.pieces, 680.0, placed.height);
                let foot = place_foot(&screen.foot, 680.0, &FakeRuler);
                tidy(&foot.pieces, 680.0, FOOT);
            }
        }
    }
}

/// Marks come in pairs, and only where they are drawn.
#[test]
fn no_setup_text_has_a_stray_mark() {
    for (p, f) in every_screen() {
        let screen = shown(&f);
        let mut pieces = place_screen(&screen, 680.0, 64.0, &FakeRuler).pieces;
        pieces.extend(place_foot(&screen.foot, 680.0, &FakeRuler).pieces);
        for (_, piece) in pieces {
            if let Piece::Text(style, text) = piece {
                let marks = text.matches("**").count();
                assert!(marks % 2 == 0 && !text.contains('`'), "{p:?}: {text}");
                assert!(style.has_marks() || marks == 0, "{p:?}: {text}");
                assert!(!text.contains("  "), "{p:?}: {text}");
                assert_ne!((style, text.as_str()), (Style::Small, ""));
            }
        }
    }
}

/// The order changed after the drawings were made: no text may promise a download that
/// goes on during a later step.
#[test]
fn no_text_says_the_model_downloads_meanwhile() {
    for (_, f) in every_screen() {
        let all = words(&shown(&f)).to_lowercase();
        for text in ["you can go on. the download", "while you do", "carries on"] {
            assert!(!all.contains(text), "{text}");
        }
    }
}

#[test]
fn settings_offer_the_same_steps_for_pasting() {
    let mut f = facts("");
    let click = Click::Press(Press::Act(Action::SetUp(Permission::Paste)));
    f.state.chosen_apps = true;
    assert_eq!(question(&click, &f), Some(Question::PasteSteps));
    f.state.chosen_apps = false;
    assert_eq!(question(&click, &f), Some(Question::PasteSteps));
    let mic = Click::Press(Press::Act(Action::SetUp(Permission::Mic)));
    assert_eq!(question(&mic, &f), None);
    let s = paste_steps(&f);
    assert_eq!(button(&s, "Close").0, Press::Answer(false));
    assert_eq!(button(&s, "Open System Settings").0, Press::Answer(true));
    // In setup the steps are on the screen already.
    let mut f = at(Step::Permissions);
    setup(&mut f).seen = Seen::Grants(grants(Grant::Allowed, Grant::Allowed, Grant::Denied));
    assert_eq!(question(&click, &f), None);
}

#[test]
fn the_trial_walks_through_setup() {
    let mut d = TrialDaemon::pretending(Pretend::SetupWelcome);
    let step = |d: &TrialDaemon| d.state().setup.map(|s| s.progress.step);
    d.act(Action::Next).expect("next");
    assert_eq!(step(&d), Some(Step::Permissions));
    assert!(d.act(Action::Next).is_err(), "nothing was allowed or left");
    assert!(
        d.act(Action::Download(BIG)).is_err(),
        "not before the permissions"
    );
    for what in Permission::ALL {
        d.act(Action::Later(what)).expect("left");
    }
    d.act(Action::Next).expect("next");
    assert_eq!(step(&d), Some(Step::Model));
    assert!(d.act(Action::Download(BIG)).is_err(), "licences first");
    d.act(Action::Accept(true)).expect("ticked");
    d.act(Action::Download(BIG)).expect("started");
    d.act(Action::Back).expect("back");
    assert_eq!(step(&d), Some(Step::Permissions));
}
