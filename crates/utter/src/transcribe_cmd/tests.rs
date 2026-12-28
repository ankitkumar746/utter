use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::client::tests::{FakeUtter, fake_utter, json_reply};

/// Runs the command: what it printed, its messages, and how it ended.
fn run(f: &FakeUtter, file: &Path, opts: &Opts) -> (String, String, Result<(), String>) {
    let client = Client::with_token(f.socket.clone(), Some("t".into()));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut io = Out {
        out: &mut out,
        err: &mut err,
    };
    let done = transcribe(&client, file, opts, &mut io).map_err(|e| e.0);
    let text = |bytes| String::from_utf8(bytes).expect("utf8");
    (text(out), text(err), done)
}

pub struct Clip {
    pub dir: tempfile::TempDir,
    pub path: PathBuf,
}

/// A WAV file of `secs` seconds of sound, silent for half a second every 25 seconds.
pub fn clip(secs: usize) -> Clip {
    let samples: Vec<i16> = (0..secs * RATE)
        .map(|i| match i % (25 * RATE) {
            at if i > RATE && at < RATE / 2 => 0,
            _ => ((i * 37 % 8_000) as i16) - 4_000,
        })
        .collect();
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("talk.wav");
    std::fs::write(&path, wav_bytes(&samples)).expect("write");
    Clip { dir, path }
}

/// A fake utter that gives these replies in order (the last one again and again).
fn replies(list: Vec<(u16, Value)>) -> FakeUtter {
    let next = AtomicUsize::new(0);
    fake_utter(move |_| {
        let at = next.fetch_add(1, Ordering::SeqCst).min(list.len() - 1);
        json_reply(list[at].0, &list[at].1)
    })
}

fn text(text: &str) -> (u16, Value) {
    (200, json!({"text": text}))
}

fn sent(f: &FakeUtter) -> usize {
    f.requests.lock().expect("lock").len()
}

#[test]
fn a_short_file_is_one_request_and_its_text_is_printed() {
    let f = replies(vec![text("hello there")]);
    let (out, err, done) = run(&f, &clip(20).path, &Opts::default());
    assert_eq!((out.as_str(), err.as_str()), ("hello there\n", ""));
    assert_eq!((done, sent(&f)), (Ok(()), 1));
}

#[test]
fn a_long_file_goes_in_pieces_and_none_of_it_is_left_out() {
    let sizes = std::sync::Arc::new(Mutex::new(Vec::new()));
    let seen = sizes.clone();
    let f = fake_utter(move |request| {
        let length = request
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .and_then(|n| n.trim().parse::<usize>().ok())
            .expect("length");
        let mut seen = seen.lock().expect("lock");
        seen.push(length);
        json_reply(200, &json!({"text": format!(" part {}. ", seen.len())}))
    });
    let (out, _, done) = run(&f, &clip(70).path, &Opts::default());
    assert_eq!(done, Ok(()));
    assert_eq!(out, "part 1. part 2. part 3.\n");
    let sizes = sizes.lock().expect("lock").clone();
    let secs: Vec<f64> = sizes.iter().map(|b| *b as f64 / 32_000.0).collect();
    assert!((secs.iter().sum::<f64>() - 70.0).abs() < 0.1, "{secs:?}");
    // Cut in the silence at 25 and 50 seconds.
    assert!((secs[0] - 25.25).abs() < 0.3, "{secs:?}");
    assert!((secs[1] - 25.0).abs() < 0.3, "{secs:?}");
}

#[test]
fn a_piece_without_text_leaves_no_extra_space() {
    let f = replies(vec![text("one"), text(""), text("two")]);
    assert_eq!(run(&f, &clip(70).path, &Opts::default()).0, "one two\n");
    let f = replies(vec![text(""), text(""), text("two")]);
    assert_eq!(run(&f, &clip(70).path, &Opts::default()).0, "two\n");
}

#[test]
fn a_busy_utter_does_not_end_a_file_that_is_under_way() {
    let busy = (429, json!({"error": "busy", "message": "busy now"}));
    let f = replies(vec![
        text("one"),
        busy.clone(),
        busy.clone(),
        text("two"),
        text("three"),
    ]);
    let (out, _, done) = run(&f, &clip(70).path, &Opts::default());
    assert_eq!((out.as_str(), done), ("one two three\n", Ok(())));
    // At the start it is told at once, as before.
    let f = replies(vec![busy]);
    let (out, _, done) = run(&f, &clip(70).path, &Opts::default());
    let why = done.expect_err("busy");
    assert!(why.contains("busy now") && why.contains("--wait"), "{why}");
    assert_eq!((out.as_str(), sent(&f)), ("", 1));
}

#[test]
fn a_model_that_loads_again_does_not_end_the_file() {
    let not_ready = |why: &str| (503, json!({"error": "not_ready", "message": why}));
    let f = replies(vec![
        text("one"),
        not_ready(utter_daemon::api::LOADING),
        text("two"),
        text("three"),
    ]);
    let (out, _, done) = run(&f, &clip(70).path, &Opts::default());
    assert_eq!((out.as_str(), done), ("one two three\n", Ok(())));
    // `utter cancel`, or an utter that is stopping.
    let f = replies(vec![text("one"), not_ready("why")]);
    let (out, _, done) = run(&f, &clip(70).path, &Opts::default());
    assert_eq!(out, "one\n");
    assert!(done.is_err_and(|e| e.contains("not ready: why")));
}

#[test]
fn a_failure_on_the_way_keeps_the_text_and_says_where() {
    let failed = (500, json!({"error": "internal", "message": "it failed"}));
    let f = replies(vec![text("one"), failed]);
    let clip = clip(70);
    let (out, _, done) = run(&f, &clip.path, &Opts::default());
    assert_eq!(out, "one\n");
    let why = done.expect_err("failed");
    assert!(
        why.starts_with("stopped at 0:25 of the recording: it failed"),
        "{why}"
    );
}

#[test]
fn gaps_count_from_the_start_of_the_file() {
    let part = |gaps: Value| (200, json!({"text": "a", "incomplete": false, "gaps": gaps}));
    let gap = |from: u64, to: u64| json!({"start_ms": from, "end_ms": to});
    let f = replies(vec![
        part(json!([gap(1_000, 3_000), gap(20_000, 25_200)])),
        part(json!([gap(0, 2_000)])),
        part(json!([])),
    ]);
    let clip = clip(70);
    let (_, err, _) = run(&f, &clip.path, &Opts::default());
    // The one at the cut is told as one.
    assert_eq!(
        err,
        "No text for 0:01–0:03 and 0:20–0:28, although there is speech.\n"
    );
}

#[test]
fn it_says_where_text_may_be_missing() {
    let gap = |from: u64, to: u64| json!({"start_ms": from, "end_ms": to});
    for (stopped, gaps, said) in [
        (false, json!([]), None),
        // From an utter older than this command.
        (false, json!(null), None),
        (
            false,
            json!([gap(41_200, 46_300)]),
            Some("No text for 0:41–0:47, although there is speech."),
        ),
        (
            false,
            json!([
                gap(41_200, 46_300),
                gap(128_000, 131_500),
                gap(4_510_750, 4_514_000)
            ]),
            Some("No text for 0:41–0:47, 2:08–2:12 and 1:15:10–1:15:14, although there is speech."),
        ),
        (
            true,
            json!([gap(12_100, 12_750)]),
            Some("Text may be missing at 0:12–0:13."),
        ),
        (true, json!([]), Some("Text may be missing.")),
    ] {
        let reply = json!({"incomplete": stopped, "gaps": gaps});
        assert_eq!(missing_text(&reply).as_deref(), said);
    }
}

#[test]
fn json_is_one_reply_for_the_whole_file() {
    let part = |text: &str, incomplete: bool| {
        (
            200,
            json!({"id": "x", "raw": text, "text": text, "model": "m", "lang": "en", "ms": 10,
                "audio_ms": 25_000, "speech_ms": 20_000, "trimmed": true, "hints_used": false,
                "incomplete": incomplete, "gaps": []}),
        )
    };
    let json_opts = Opts {
        json: true,
        ..Opts::default()
    };
    // One piece: exactly what utter answered.
    let f = replies(vec![part("one", false)]);
    let (out, _, _) = run(&f, &clip(20).path, &json_opts);
    let read = |out: &str| serde_json::from_str::<Value>(out).expect("one JSON value");
    assert_eq!(read(&out), part("one", false).1);
    let f = replies(vec![part("one", true), part("two", false), part("", false)]);
    let (out, _, _) = run(&f, &clip(70).path, &json_opts);
    assert_eq!(
        read(&out),
        json!({"raw": "one two", "text": "one two", "model": "m", "lang": "en", "ms": 30,
            "audio_ms": 75_000, "speech_ms": 60_000, "trimmed": true, "hints_used": false,
            "incomplete": true, "gaps": []})
    );
    // Stopped on the way: the error, and the text so far.
    let failed = (500, json!({"error": "internal", "message": "it failed"}));
    let f = replies(vec![part("one", false), failed]);
    let (out, _, done) = run(&f, &clip(70).path, &json_opts);
    assert!(done.is_err());
    let reply = read(&out);
    assert_eq!(
        (&reply["error"], &reply["text"], &reply["incomplete"]),
        (&json!("internal"), &json!("one"), &json!(true))
    );
}

#[test]
fn the_text_can_go_to_a_new_file() {
    let clip = clip(20);
    let notes = clip.dir.path().join("notes.txt");
    let opts = |path: &Path| Opts {
        output: Some(path.to_owned()),
        ..Opts::default()
    };
    let read = || std::fs::read_to_string(&notes).expect("notes");
    // A failure at the start leaves nothing behind.
    let failed = (500, json!({"error": "internal", "message": "it failed"}));
    let (_, _, done) = run(&replies(vec![failed]), &clip.path, &opts(&notes));
    assert!(done.is_err() && !notes.exists());
    let busy = (429, json!({"error": "busy", "message": "busy now"}));
    let as_json = Opts {
        json: true,
        ..opts(&notes)
    };
    let (_, _, done) = run(&replies(vec![busy]), &clip.path, &as_json);
    assert!(done.is_err() && !notes.exists());

    let f = replies(vec![text("hello there")]);
    let (out, _, done) = run(&f, &clip.path, &opts(&notes));
    assert_eq!((out.as_str(), done), ("", Ok(())));
    assert_eq!(read(), "hello there\n");

    // Neither a text that is there nor the recording itself is overwritten.
    for path in [&notes, &clip.path] {
        let before = std::fs::read(path).expect("read");
        let (_, _, done) = run(&f, &clip.path, &opts(path));
        assert!(done.is_err_and(|e| e.contains("already exists")));
        assert!(std::fs::read(path).expect("read") == before);
    }
    assert_eq!(sent(&f), 1);
}

#[test]
fn what_is_shown_meanwhile_depends_on_who_sees_the_text() {
    assert_eq!(Show::pick(false, true), Show::Nothing);
    assert_eq!(Show::pick(true, true), Show::Length);
    assert_eq!(Show::pick(true, false), Show::Progress);
    let clip = clip(70);
    let shown = |show: Show| {
        let opts = Opts {
            show,
            ..Opts::default()
        };
        run(&replies(vec![text("a")]), &clip.path, &opts).1
    };
    assert_eq!(shown(Show::Nothing), "");
    assert!(shown(Show::Length).starts_with("1:10 of sound."));
    let line = shown(Show::Progress);
    let steps: Vec<&str> = line.split("\r\x1b[K").collect();
    assert_eq!(steps[1], "0:00 of 1:10 (0 %)");
    assert!(steps[2].starts_with("0:25 of 1:10 (3"), "{steps:?}");
    assert_eq!(steps[4], "1:10 of 1:10 (100 %)");
    assert_eq!(steps.last(), Some(&""), "the line is cleared at the end");
}

#[test]
fn what_cannot_be_read_is_told_in_plain_words() {
    let f = replies(vec![text("never")]);
    let dir = tempfile::tempdir().expect("dir");
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "hello").expect("write");
    for (path, said) in [
        (notes.as_path(), "M4A, MP3"),
        (Path::new("/dev/zero"), "not a file"),
        (dir.path(), "not a file"),
        (Path::new("/nonexistent.m4a"), "No such file"),
    ] {
        let (_, _, done) = run(&f, path, &Opts::default());
        assert!(done.is_err_and(|e| e.contains(said)), "{said}");
    }
    let (_, _, done) = run(&f, &clip(0).path, &Opts::default());
    assert!(done.is_err_and(|e| e.contains("no sound") || e.contains("cannot read")));
    assert_eq!(sent(&f), 0);
}

#[test]
fn a_file_of_the_users_put_in_the_place_of_the_new_one_stays() {
    let clip = clip(20);
    let notes = clip.dir.path().join("notes.txt");
    let at = notes.clone();
    let f = fake_utter(move |_| {
        std::fs::remove_file(&at).expect("remove");
        std::fs::write(&at, "").expect("write");
        json_reply(500, &json!({"error": "internal", "message": "it failed"}))
    });
    let opts = Opts {
        output: Some(notes.clone()),
        ..Opts::default()
    };
    assert!(run(&f, &clip.path, &opts).2.is_err());
    assert!(notes.exists());

    // A link to a file that is not there yet stays a link.
    let link = clip.dir.path().join("link.txt");
    std::os::unix::fs::symlink(clip.dir.path().join("later.txt"), &link).expect("link");
    let failed = (500, json!({"error": "internal", "message": "it failed"}));
    let opts = Opts {
        output: Some(link.clone()),
        ..Opts::default()
    };
    assert!(run(&replies(vec![failed]), &clip.path, &opts).2.is_err());
    assert!(link.is_symlink());
}

#[test]
fn ctrl_c_stops_after_the_piece_and_keeps_the_text() {
    let stop_in = |reply: (u16, Value), json: bool| {
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, count) = (stop.clone(), AtomicUsize::new(0));
        let f = fake_utter(move |_| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                return json_reply(200, &json!({"text": "one"}));
            }
            seen.store(true, Ordering::SeqCst);
            json_reply(reply.0, &reply.1)
        });
        let opts = Opts {
            stop,
            json,
            ..Opts::default()
        };
        run(&f, &clip(70).path, &opts)
    };
    let (out, _, done) = stop_in(text("two"), false);
    assert_eq!(out, "one two\n");
    let why = done.expect_err("stopped");
    assert_eq!(why, "stopped at 0:50 of the recording: you pressed Ctrl-C");
    // Also while it waits for a busy utter.
    let busy = (429, json!({"error": "busy", "message": "busy now"}));
    let (out, _, done) = stop_in(busy, true);
    let reply: Value = serde_json::from_str(&out).expect("json");
    assert_eq!(
        (&reply["text"], &reply["incomplete"]),
        (&json!("one"), &json!(true))
    );
    assert!(done.is_err_and(|e| e.contains("0:25") && e.contains("Ctrl-C")));
}

#[test]
fn a_long_wait_is_shown() {
    let busy = (429, json!({"error": "busy", "message": "busy now"}));
    let f = replies(vec![text("one"), busy, text("two"), text("three")]);
    let opts = Opts {
        show: Show::Progress,
        ..Opts::default()
    };
    let (_, err, done) = run(&f, &clip(70).path, &opts);
    assert_eq!(done, Ok(()));
    assert!(err.contains("%), waiting: utter is busy\r"), "{err:?}");
}

#[test]
fn names_never_pass_terminal_escapes() {
    let f = replies(vec![text("never")]);
    let (_, _, done) = run(&f, Path::new("/none\u{1b}[31m.m4a"), &Opts::default());
    assert!(done.is_err_and(|e| !e.contains('\u{1b}')));
}

#[test]
fn the_word_list_is_used_unless_the_text_is_wanted_as_heard() {
    let correct = |as_heard| {
        let opts = Opts {
            as_heard,
            ..Opts::default()
        };
        options(&opts)["correct"].clone()
    };
    assert_eq!((correct(false), correct(true)), (json!(true), json!(false)));
}
