use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;

use serde_json::{Value, json};
use utter_app::window::State;
use utter_core::clients::ClientStore;

use super::super::tests::{Stub, daemon, log, ready, wait_until};
use super::*;
use crate::client::tests::{FakeUtter, fake_utter, json_reply};
use crate::transcribe_cmd::tests::{Clip, clip};

/// The window, a pretended utter, and the folder for texts.
struct Page {
    d: RealDaemon<Stub>,
    utter: FakeUtter,
    texts: PathBuf,
    _dir: tempfile::TempDir,
}

/// A window whose utter answers piece after piece with these (the last one again and again).
/// `save` is the setting for what happens with the text.
fn page(save: &str, answers: Vec<(u16, Value)>) -> Page {
    let next = AtomicUsize::new(0);
    page_with(save, move || {
        let at = next.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1);
        answers[at].clone()
    })
}

fn page_with(save: &str, answer: impl Fn() -> (u16, Value) + Send + 'static) -> Page {
    let (dir, d) = daemon(Stub::default());
    let utter = fake_utter(move |request| {
        if request.starts_with("GET /v1/health ") {
            return json_reply(200, &ready());
        }
        if request.starts_with("GET ") {
            return json_reply(200, &json!({}));
        }
        let (status, body) = answer();
        json_reply(status, &body)
    });
    std::os::unix::fs::symlink(&utter.socket, d.home.socket()).expect("socket");
    let cli = "cli".parse().expect("name");
    ClientStore::new(&d.home).add(&cli).expect("token");
    let texts = dir.path().join("Texts of mine");
    let page = Page {
        d,
        utter,
        texts,
        _dir: dir,
    };
    page.set(save, &page.texts);
    page
}

impl Page {
    fn set(&self, save: &str, folder: &Path) {
        let folder = folder.display();
        let text = format!("recordings_save = \"{save}\"\nrecordings_folder = \"{folder}\"\n");
        std::fs::write(self.d.home.config_file(), text).expect("settings");
    }

    fn open(&mut self, clip: &Clip) {
        self.d.open_recording(clip.path.clone()).expect("open");
        self.wait(|r| r.phase != Phase::Opening);
    }

    fn order(&mut self, order: Order) {
        self.d.act(Action::Recording(order)).expect("order");
    }

    /// Opens `clip`, starts, and waits until it does not run any more.
    fn go(&mut self, clip: &Clip) -> Recording {
        self.open(clip);
        self.order(Order::Go);
        self.wait(|r| !r.is_running())
    }

    fn wait(&self, what: impl Fn(&Recording) -> bool) -> Recording {
        let there = |s: &State| s.recording.as_ref().is_some_and(&what);
        wait_until(&self.d, there).recording.expect("recording")
    }

    fn now(&self) -> Recording {
        self.d.state().recording.expect("recording")
    }

    /// The pieces utter got.
    fn sent(&self) -> Vec<String> {
        let all = self.utter.requests.lock().expect("lock");
        all.iter()
            .filter(|r| r.starts_with("POST "))
            .cloned()
            .collect()
    }

    fn saved(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.texts)
            .into_iter()
            .flatten()
            .map(|f| f.expect("file").file_name().into_string().expect("name"))
            .collect();
        names.sort();
        names
    }
}

fn text(text: &str) -> (u16, Value) {
    (200, json!({"text": text, "raw": text}))
}

fn three() -> Vec<(u16, Value)> {
    vec![text("One."), text("Two."), text("Three.")]
}

fn texts(r: &Recording) -> String {
    r.whole()
}

const FAILED: &str = "The engine failed";

fn failed() -> (u16, Value) {
    (500, json!({"error": "internal", "message": FAILED}))
}

#[test]
fn a_recording_becomes_a_file_with_its_text() {
    let mut page = page("file", three());
    let clip = clip(70);
    page.open(&clip);
    let r = page.now();
    assert_eq!((r.name.as_str(), &r.phase), ("talk.wav", &Phase::Ready));
    assert_eq!(r.length_ms, Some(70_000));
    assert!(page.sent().is_empty(), "nothing happens before Start");

    page.order(Order::Go);
    let r = page.wait(|r| !r.is_running());
    let file = page.texts.join("talk.txt");
    let Phase::Done {
        saved: Some(saved),
        cut: false,
    } = &r.phase
    else {
        panic!("{r:?}");
    };
    assert_eq!(saved.path, file);
    assert_eq!((r.at_ms, r.trouble.clone()), (70_000, None));
    assert_eq!(texts(&r), "One. Two. Three.");
    let written = std::fs::read_to_string(&file).expect("text");
    assert_eq!(written, "One. Two. Three.\n");
    assert_eq!(page.saved(), ["talk.txt"], "and no file from trying");
    // Nothing of it goes to utter's history.
    let sent = page.sent();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|r| r.contains("\"keep\":false")));

    page.order(Order::Show);
    let show = format!("open -R {}", file.display());
    assert_eq!(log(&page.d), ["stay awake".to_owned(), show]);
}

#[test]
fn the_text_is_copied_too_or_only_copied_if_that_is_set() {
    let mut both = page("both", three());
    let r = both.go(&clip(70));
    assert!(r.copied && matches!(r.phase, Phase::Done { saved: Some(_), .. }));
    // The clipboard is filled right after the page tells.
    wait_for(|| log(&both.d).contains(&"copy One. Two. Three.".to_owned()));
    assert_eq!(both.saved(), ["talk.txt"]);

    let mut only = page("clipboard", three());
    let r = only.go(&clip(70));
    assert!(r.copied && matches!(r.phase, Phase::Done { saved: None, .. }));
    wait_for(|| log(&only.d).contains(&"copy One. Two. Three.".to_owned()));
    assert!(!only.texts.exists(), "no folder is made for nothing");
}

fn wait_for(what: impl Fn() -> bool) {
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while !what() {
        assert!(std::time::Instant::now() < until, "it never came");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A page whose utter answers a piece each time something is sent, with "1.", "2.", ….
fn stepwise(save: &str) -> (Page, mpsc::Sender<()>) {
    let (step, steps) = mpsc::channel::<()>();
    let count = AtomicUsize::new(0);
    let page = page_with(save, move || {
        let _ = steps.recv_timeout(Duration::from_secs(20));
        text(&format!("{}.", count.fetch_add(1, Ordering::SeqCst) + 1))
    });
    (page, step)
}

/// The state comes from the same pretended utter, which answers one request at a time: so
/// only the recording is looked at while a piece is under way.
fn look(page: &Page) -> Recording {
    let now = lock(&page.d.now);
    now.recording.as_ref().expect("recording").1.clone()
}

#[test]
fn it_stops_after_the_piece_under_way_and_goes_on_from_there() {
    let (mut page, step) = stepwise("file");
    page.open(&clip(70));
    page.order(Order::Go);
    page.order(Order::Stop);
    let r = look(&page);
    assert!(matches!(r.phase, Phase::Running { stopping: true, .. }));
    step.send(()).expect("step");
    let r = page.wait(|r| !r.is_running());
    let sent = page.sent().len();
    assert_eq!((r.phase, r.trouble), (Phase::Stopped, None));
    assert!(page.saved().is_empty());

    page.order(Order::Go);
    for _ in sent..3 {
        step.send(()).expect("step");
    }
    let r = page.wait(|r| !r.is_running());
    assert!(matches!(r.phase, Phase::Done { saved: Some(_), .. }));
    assert_eq!((texts(&r).as_str(), r.at_ms), ("1. 2. 3.", 70_000));
    assert_eq!(page.sent().len(), 3, "no piece was sent twice");
}

#[test]
fn after_a_failure_the_same_piece_is_tried_again() {
    let mut page = page(
        "file",
        vec![text("One."), failed(), text("Two."), text("Three.")],
    );
    let r = page.go(&clip(70));
    assert_eq!(r.phase, Phase::Stopped);
    assert!(r.trouble.is_some_and(|why| why.contains(FAILED)));
    assert!(r.at_ms > 20_000 && r.at_ms < 30_000, "{}", r.at_ms);
    page.order(Order::Go);
    let r = page.wait(|r| !r.is_running());
    assert_eq!((texts(&r).as_str(), r.trouble), ("One. Two. Three.", None));
    let sent = page.sent();
    assert_eq!(sent.len(), 4);
    // The same but for the mark between the parts, which is new each time.
    let plain = |request: &str| {
        let mark = request.split_once("boundary=").expect("mark").1;
        let mark = mark.lines().next().expect("line");
        request.replace(mark, "")
    };
    assert!(plain(&sent[1]) == plain(&sent[2]));
    assert!(plain(&sent[0]) != plain(&sent[1]));
}

#[test]
fn a_busy_utter_is_waited_for_from_the_start() {
    let busy = (429, json!({"error": "busy", "message": "busy now"}));
    let mut page = page("file", vec![busy, text("One.")]);
    let r = page.go(&clip(20));
    assert!(matches!(r.phase, Phase::Done { .. }), "{r:?}");
    assert_eq!(texts(&r), "One.");
}

#[test]
fn a_cancelled_one_saves_nothing_and_keeps_its_text_on_the_page() {
    let (mut page, step) = stepwise("both");
    page.open(&clip(70));
    page.order(Order::Go);
    step.send(()).expect("step");
    wait_for(|| !look(&page).text.is_empty());
    page.order(Order::Cancel);
    let before = look(&page);
    assert_eq!(before.phase, Phase::Cancelled);
    // What was under way comes too late.
    step.send(()).expect("step");
    drop(step);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(page.now(), before);
    assert!(page.sent().len() < 3, "the rest is not sent");
    assert!(page.saved().is_empty());
    assert_eq!(log(&page.d), ["stay awake"], "and nothing is copied");
    page.order(Order::Copy);
    assert!(page.now().copied);
    assert_eq!(log(&page.d)[1], "copy 1.");
}

#[test]
fn another_file_takes_the_place_of_the_one_before() {
    let (mut page, step) = stepwise("file");
    page.open(&clip(70));
    page.order(Order::Go);
    let other = clip(20);
    let path = other.dir.path().join("second.wav");
    std::fs::rename(&other.path, &path).expect("rename");
    page.d.open_recording(path).expect("open");
    drop(step);
    std::thread::sleep(Duration::from_millis(300));
    let r = page.wait(|r| r.phase == Phase::Ready);
    assert_eq!((r.name.as_str(), r.text.len()), ("second.wav", 0));
    assert!(page.saved().is_empty());
}

#[test]
fn a_folder_that_cannot_be_written_to_is_told_before_the_work() {
    let mut page = page("file", three());
    let clip = clip(70);
    // A file is where the folder should be.
    page.set("file", &clip.path);
    let r = page.go(&clip);
    assert_eq!(r.phase, Phase::Ready);
    let why = r.trouble.expect("trouble");
    assert!(why.contains("could not save in"), "{why}");
    assert!(page.sent().is_empty());
    // Another folder, and it goes.
    page.set("file", &page.texts);
    page.order(Order::Go);
    let r = page.wait(|r| !r.is_running());
    assert_eq!((r.trouble, page.saved().len()), (None, 1));
}

#[test]
fn a_text_that_could_not_be_saved_can_be_saved_again() {
    let (mut page, step) = stepwise("file");
    let clip = clip(20);
    page.open(&clip);
    page.order(Order::Go);
    wait_for(|| page.texts.exists());
    // The settings are read again at the end.
    wait_for(|| log(&page.d).contains(&"stay awake".to_owned()));
    page.set("file", &clip.path);
    step.send(()).expect("step");
    let r = page.wait(|r| !r.is_running());
    assert!(matches!(r.phase, Phase::Done { saved: None, .. }));
    assert!(r.trouble.is_some());
    page.set("file", &page.texts);
    // Two quick clicks make one file.
    page.order(Order::Save);
    let _ = page.d.act(Action::Recording(Order::Save));
    let r = page.wait(|r| matches!(r.phase, Phase::Done { saved: Some(_), .. }));
    assert_eq!(r.trouble, None);
    page.open(&clip);
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(page.saved(), ["talk.txt"]);
}

#[test]
fn a_disk_that_is_not_connected_is_called_by_its_name() {
    let folder = Path::new("/Volumes/No such disk of utter/Texts");
    let why = try_folder(folder).expect_err("not there");
    assert!(
        why.contains("“No such disk of utter” is not connected"),
        "{why}"
    );
    assert_eq!(missing_disk(Path::new("/Users/me/Volumes/x")), None);
}

#[test]
fn utter_is_not_removed_while_a_text_would_be_lost() {
    let (mut page, step) = stepwise("file");
    let clip = clip(20);
    let remove = |page: &mut Page| page.d.act(Action::Uninstall { keychain: false });
    page.open(&clip);
    page.order(Order::Go);
    let why = remove(&mut page).expect_err("it runs");
    assert!(why.contains("Finish or cancel it first"), "{why}");
    wait_for(|| log(&page.d).contains(&"stay awake".to_owned()));
    page.set("file", &clip.path);
    step.send(()).expect("step");
    page.wait(|r| matches!(r.phase, Phase::Done { saved: None, .. }));
    let why = remove(&mut page).expect_err("not saved");
    assert!(why.contains("Save or copy it first"), "{why}");
    assert!(page.d.state().removal.is_none());
    page.order(Order::Copy);
    remove(&mut page).expect("nothing is lost");
}

#[test]
fn a_file_without_sound_says_so() {
    let mut page = page("file", three());
    let clip = clip(1);
    std::fs::write(&clip.path, "just words").expect("write");
    page.open(&clip);
    let r = page.now();
    assert_eq!(r.phase, Phase::Unreadable);
    let why = r.trouble.expect("trouble");
    assert!(why.contains("“talk.wav”") && why.contains("WebM"), "{why}");
    page.order(Order::Go);
    assert_eq!(page.now().phase, Phase::Unreadable);
}

#[test]
fn silence_makes_no_file() {
    let mut page = page("both", vec![text("")]);
    let r = page.go(&clip(20));
    assert!(matches!(r.phase, Phase::Done { saved: None, .. }));
    assert_eq!((r.trouble, r.copied), (None, false));
    assert!(page.saved().is_empty());
    assert_eq!(log(&page.d), ["stay awake"]);
}

#[test]
fn a_text_never_replaces_a_file_and_its_name_is_always_possible() {
    let dir = tempfile::tempdir().expect("dir");
    let save = |stem: &str, text: &str| {
        let path = save_new(dir.path(), OsStr::new(stem), text).expect("save");
        path.file_name()
            .and_then(OsStr::to_str)
            .expect("name")
            .to_owned()
    };
    assert_eq!(save("talk", "a"), "talk.txt");
    assert_eq!(save("talk", "b"), "talk 2.txt");
    assert_eq!(save("talk", "c"), "talk 3.txt");
    let first = std::fs::read_to_string(dir.path().join("talk.txt")).expect("read");
    assert_eq!(first, "a\n");
    assert_eq!(save(".hidden", "a"), "hidden.txt");
    assert_eq!(save("..", "a"), "Recording.txt");
    let long = save(&"é".repeat(127), "a");
    assert!(long.len() <= 255 && long.ends_with("é.txt"));
    // A link to nowhere is a name that is taken.
    std::os::unix::fs::symlink("/nowhere/x", dir.path().join("link.txt")).expect("link");
    assert_eq!(save("link", "a"), "link 2.txt");
}
