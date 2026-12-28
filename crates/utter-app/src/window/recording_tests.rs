use super::layout::{Piece, place};
use super::recording::*;
use super::tests::{FakeRuler, buttons, facts, row, rows, tidy, titles, words};
use super::trial::{Pretend, TrialDaemon};
use super::*;

const ALL: [Pretend; 6] = [
    Pretend::RecordingReady,
    Pretend::RecordingRunning,
    Pretend::RecordingStopped,
    Pretend::RecordingCancelled,
    Pretend::RecordingDone,
    Pretend::RecordingNotSaved,
];

fn pretended(what: Pretend) -> Recording {
    let state = TrialDaemon::pretending(what).state();
    state.recording.expect("recording")
}

fn page_of(settings: &str, recording: Option<Recording>) -> Page {
    let mut f = facts(settings);
    f.state.recording = recording;
    view(&f, Section::Recordings).page
}

fn order(what: Order) -> Press {
    Press::Act(Action::Recording(what))
}

fn sub(row: &Row) -> &str {
    match &row.sub {
        Some(Sub::Plain(text) | Sub::Path(text)) => text,
        other => panic!("{other:?}"),
    }
}

#[test]
fn without_a_recording_there_is_only_a_place_to_drop_one() {
    let page = page_of("", None);
    assert_eq!(page.title, "Recordings");
    assert_eq!(titles(&page), ["Drop a recording or a video here"]);
    assert_eq!(
        buttons(rows(&page)[0]),
        [("Choose…", Press::ChooseRecording)]
    );
}

#[test]
fn a_file_that_cannot_be_read_leaves_the_place_for_the_next() {
    let page = page_of(
        "",
        Some(Recording {
            phase: Phase::Unreadable,
            trouble: Some("no sound in it".into()),
            ..Recording::new("a.txt".into())
        }),
    );
    assert_eq!(titles(&page), ["Drop a recording or a video here"]);
    assert!(words(&page).contains("no sound in it"));
}

#[test]
fn before_the_start_everything_can_be_set() {
    let page = page_of("", Some(pretended(Pretend::RecordingReady)));
    let file = row(&page, "meeting.m4a");
    assert_eq!(sub(file), "42 minutes");
    assert_eq!(buttons(file), [("Change…", Press::ChooseRecording)]);
    assert_eq!(sub(row(&page, "Folder")), "~/Documents/utter");
    let go = row(&page, "Takes about 3 minutes. You can go on dictating.");
    assert_eq!(buttons(go), [("Start", order(Order::Go))]);
    // Nothing is saved: no folder to choose.
    let copied = "recordings_save = \"clipboard\"";
    let page = page_of(copied, Some(pretended(Pretend::RecordingReady)));
    assert!(titles(&page).contains(&"When done"));
    assert!(!titles(&page).contains(&"Folder"));
}

#[test]
fn it_starts_only_while_utter_runs() {
    let can_start = |state: State| {
        let mut f = facts("");
        f.state = State {
            recording: Some(pretended(Pretend::RecordingReady)),
            ..state
        };
        let page = view(&f, Section::Recordings).page;
        let all = rows(&page);
        let last = all.last().expect("row");
        let Control::Buttons(b) = &last.control else {
            panic!("{last:?}");
        };
        (b[0].enabled, last.title.clone())
    };
    let usual = || TrialDaemon::default().state();
    let stopped = State {
        run: Run::Stopped,
        ..usual()
    };
    let (can, why) = can_start(stopped);
    assert!(!can && why.contains("utter is stopped"), "{why}");
    let no_model = State {
        unready: Some(Unready::Trouble("No model yet.".into())),
        ..usual()
    };
    assert_eq!(can_start(no_model), (false, "No model yet.".into()));
    let unloaded = State {
        run: Run::Running {
            model_loaded: false,
        },
        ..usual()
    };
    assert!(can_start(unloaded).0, "utter loads it by itself");
}

#[test]
fn while_it_runs_it_can_be_stopped_or_cancelled() {
    let running = pretended(Pretend::RecordingRunning);
    let page = page_of("", Some(running.clone()));
    let file = row(&page, "meeting.m4a");
    assert_eq!(sub(file), "12:36 of 42:00");
    assert_eq!(
        buttons(file),
        [
            ("Cancel", order(Order::Cancel)),
            ("Stop", order(Order::Stop))
        ]
    );
    assert!(rows(&page).iter().any(|r| r.control == Control::Bar(30)));
    let told = |waiting, stopping| {
        let phase = Phase::Running { waiting, stopping };
        let page = page_of(
            "",
            Some(Recording {
                phase,
                ..running.clone()
            }),
        );
        sub(row(&page, "meeting.m4a")).to_owned()
    };
    assert_eq!(told(true, false), "12:36 of 42:00, waiting: utter is busy");
    assert_eq!(told(true, true), "12:36 of 42:00, stopping…");
}

#[test]
fn a_stopped_one_goes_on_or_is_cancelled() {
    let mut r = pretended(Pretend::RecordingStopped);
    let page = page_of("", Some(r.clone()));
    let file = row(&page, "meeting.m4a");
    assert_eq!(sub(file), "Stopped at 12:36 of 42:00");
    assert_eq!(
        buttons(file),
        [
            ("Cancel", order(Order::Cancel)),
            ("Resume", order(Order::Go))
        ]
    );
    r.trouble = Some("The engine failed.".into());
    let page = page_of("", Some(r));
    let why = row(&page, "meeting.m4a").problem.clone();
    assert_eq!(why.as_deref(), Some("The engine failed."));
}

#[test]
fn a_finished_one_says_where_its_text_is() {
    let mut r = pretended(Pretend::RecordingDone);
    let page = page_of("", Some(r.clone()));
    let file = row(&page, "meeting.m4a");
    assert_eq!(sub(file), "42 minutes, all of it transcribed");
    assert_eq!(buttons(file), [("Another File…", Press::ChooseRecording)]);
    let saved = row(&page, "Saved");
    assert_eq!(sub(saved), "~/Documents/utter/meeting.txt");
    let copy = ("Copy Text", order(Order::Copy));
    assert_eq!(
        buttons(saved),
        [copy, ("Show in Finder", order(Order::Show))]
    );
    r.copied = true;
    assert!(titles(&page_of("", Some(r.clone()))).contains(&"Saved and copied"));

    let Phase::Done { cut, .. } = &mut r.phase else {
        panic!("{r:?}");
    };
    *cut = true;
    r.at_ms = 12 * 60_000;
    let page = page_of("", Some(r));
    assert_eq!(sub(row(&page, "meeting.m4a")), "12 minutes transcribed");
    assert!(words(&page).contains("damaged or cut off at 12:00"));

    let failed = page_of("", Some(pretended(Pretend::RecordingNotSaved)));
    let kept = row(&failed, "Not saved");
    assert_eq!(buttons(kept), [copy, ("Save Again", order(Order::Save))]);
    assert!(kept.problem.is_some());
    assert!(titles(&failed).contains(&"Folder"), "to choose another one");
}

#[test]
fn a_recording_without_speech_has_no_text_to_copy() {
    let mut r = pretended(Pretend::RecordingDone);
    r.text.clear();
    r.phase = Phase::Done {
        saved: None,
        cut: false,
    };
    let page = page_of("", Some(r));
    assert_eq!(titles(&page), ["meeting.m4a"]);
    assert!(words(&page).contains("no speech in it"));
}

#[test]
fn text_that_would_be_lost_is_asked_about() {
    use Pretend as P;
    let lost = |r: Recording| {
        let mut f = facts("");
        f.state.recording = Some(r);
        let recording = f.state.recording.as_ref();
        let asks = |click| matches!(question(&click, &f), Some(Question::Alert(_)));
        let another = asks(Click::Press(Press::ChooseRecording));
        assert_eq!(another, asks(Click::Recording("/a/b.m4a".into())));
        assert_eq!(another, closing(recording).is_some());
        another
    };
    assert!(closing(None).is_none());
    assert_eq!(
        ALL.map(|what| lost(pretended(what))),
        ALL.map(|what| matches!(
            what,
            P::RecordingRunning | P::RecordingStopped | P::RecordingNotSaved
        ))
    );
    let copied = Recording {
        copied: true,
        ..pretended(P::RecordingNotSaved)
    };
    assert!(!lost(copied));
}

#[test]
fn a_long_text_gets_paragraphs_at_the_end_of_sentences() {
    let mut r = Recording::new("a".into());
    r.add("  ");
    assert!(r.text.is_empty());
    r.copied = true;
    r.add(&"word ".repeat(120));
    assert!(!r.copied, "the clipboard has not all of it any more");
    r.add("and an end.");
    r.add("A new one");
    assert_eq!(r.text.len(), 2);
    assert!(r.text[0].ends_with("word and an end."));
    assert!(r.whole().contains("an end.\n\nA new one"));
    // Without any sentence it is cut all the same.
    for _ in 0..100 {
        r.add(&"word ".repeat(20));
    }
    assert!(r.text.iter().all(|p| p.len() < 2_200));
}

#[test]
fn a_dropped_file_and_a_chosen_folder_become_jobs() {
    let file = std::path::PathBuf::from("/a/talk.m4a");
    assert_eq!(job(Click::Recording(file.clone())), Job::Recording(file));
    // Any name makes a settings file that can be read.
    let name = "/Volumes/My \"Disk\" #1/a\\b";
    let Job::Set { key, value } = job(Click::Folder(name.into())) else {
        panic!("no setting");
    };
    let setting = utter_core::config::setting(&key).expect("setting");
    let value = utter_core::config::value_text(setting, &value).expect("value");
    let text = utter_core::config::with_setting("", &key, &value).expect("text");
    let config = parse_config(&text).expect("config");
    assert_eq!(config.recordings_folder, name);
    let spaced = job(Click::Folder("/a/ends with a space ".into()));
    assert!(matches!(spaced, Job::Refuse(_)));
}

#[test]
fn a_recordings_words_and_name_are_never_in_a_debug_line() {
    for what in ALL {
        let mut r = pretended(what);
        r.trouble = Some("utter cannot read “meeting.m4a”".into());
        let shown = format!("{r:?}");
        assert!(!shown.contains("morning") && !shown.contains("meeting"));
    }
}

#[test]
fn nothing_overlaps_on_the_page() {
    for what in ALL {
        let mut r = pretended(what);
        r.name = "a long name of a recording ".repeat(8);
        r.missing = Some("a long story ".repeat(20));
        for trouble in [None, Some("a long story ".repeat(20))] {
            r.trouble = trouble;
            for settings in ["", "recordings_save = \"both\""] {
                let page = page_of(settings, Some(r.clone()));
                let placed = place(&page, 620.0, &FakeRuler);
                tidy(&placed.pieces, 620.0, placed.height);
                let shown = placed
                    .pieces
                    .iter()
                    .filter(|(_, p)| matches!(p, Piece::Text(super::layout::Style::Spoken, _)));
                assert_eq!(shown.count(), r.text.len());
            }
        }
    }
}
