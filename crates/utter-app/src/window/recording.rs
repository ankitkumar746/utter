//! The Recordings page: a sound or video file becomes text, piece by piece. What it shows is
//! here; `utter window` brings what does the work.

use std::path::PathBuf;
use std::sync::Arc;

use utter_core::config::{Config, RecordingsSave};

use super::pages::{group, note, one, trouble};
use super::*;

/// The settings of the page.
pub const SAVE: &str = "recordings_save";
/// The folder the texts are saved in.
pub const FOLDER: &str = "recordings_folder";

/// A paragraph ends with the first sentence that a piece ends with after this many bytes.
const PARAGRAPH: usize = 500;
/// It ends here even within a sentence, so that no text on the page gets huge.
const LONGEST: usize = 2_000;
/// How many times faster than speech utter is, roughly: 17 minutes in 50 seconds on an A18 Pro
/// (see the guide). Rounded up when told, and less is said for slower Macs.
const SPEED: u64 = 15;

/// A recording the user chose.
#[derive(Clone, PartialEq, Eq)]
pub struct Recording {
    /// The file's name, safe to show.
    pub name: String,
    /// How long it is, as far as the file tells.
    pub length_ms: Option<u64>,
    /// How much of it is done.
    pub at_ms: u64,
    /// What goes on.
    pub phase: Phase,
    /// The text so far, in paragraphs, safe to show.
    pub text: Vec<Arc<str>>,
    /// The text as it is now was copied.
    pub copied: bool,
    /// Where text may be missing.
    pub missing: Option<String>,
    /// Why it does not go on, or why the text is not saved.
    pub trouble: Option<String>,
}

/// How far a recording is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The file is being opened.
    Opening,
    /// It cannot be read; `trouble` says why.
    Unreadable,
    /// Waiting for Start.
    Ready,
    /// Being transcribed.
    Running {
        /// utter is busy with something else, or loads its model.
        waiting: bool,
        /// The user pressed Stop: the piece utter works on is still finished.
        stopping: bool,
    },
    /// Waiting for Resume.
    Stopped,
    /// Given up by the user.
    Cancelled,
    /// At its end.
    Done {
        /// The file the text is in; `None`: none was wanted, or `trouble` says why not.
        saved: Option<Saved>,
        /// The file is damaged or cut off from there on.
        cut: bool,
    },
}

/// A saved text.
#[derive(Clone, PartialEq, Eq)]
pub struct Saved {
    /// The file.
    pub path: PathBuf,
    /// The same, for people.
    pub shown: String,
}

/// Without its name, which is the recording's.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Saved")
    }
}

/// What the buttons of the page ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Start, or go on after a stop.
    Go,
    /// Stop after the piece utter is working on.
    Stop,
    /// Give it up; the text so far stays on the page.
    Cancel,
    /// Put the text on the clipboard.
    Copy,
    /// Show the saved text in Finder.
    Show,
    /// Try to save the text once more.
    Save,
}

/// Shows sizes only, never the text or the file's name.
impl std::fmt::Debug for Recording {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Recording({} of {:?} ms, {:?}, {} paragraphs, copied: {}, missing: {:?}, trouble: {})",
            self.at_ms,
            self.length_ms,
            self.phase,
            self.text.len(),
            self.copied,
            self.missing,
            self.trouble.is_some(),
        )
    }
}

impl Recording {
    /// One that is being opened.
    pub fn new(name: String) -> Recording {
        Recording {
            name,
            length_ms: None,
            at_ms: 0,
            phase: Phase::Opening,
            text: Vec::new(),
            copied: false,
            missing: None,
            trouble: None,
        }
    }

    /// Adds the text of the next piece. A long text gets paragraphs, which end where a piece
    /// ends with a sentence.
    pub fn add(&mut self, piece: &str) {
        let piece = piece.trim();
        if piece.is_empty() {
            return;
        }
        self.copied = false;
        match self.text.last_mut().filter(|p| !is_full(p)) {
            Some(last) => *last = format!("{last} {piece}").into(),
            None => self.text.push(piece.into()),
        }
    }

    /// All of the text, as it is saved and copied.
    pub fn whole(&self) -> String {
        self.text.join("\n\n")
    }

    /// Being transcribed now.
    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running { .. })
    }

    /// Something changes without the user.
    pub fn is_moving(&self) -> bool {
        self.is_running() || self.phase == Phase::Opening
    }

    /// Another file may take its place at once: nothing is under way.
    pub fn is_over(&self) -> bool {
        !self.is_running() && self.phase != Phase::Stopped
    }

    /// What would be lost with it now; the user is asked first.
    pub fn unsaved(&self) -> Option<Unsaved> {
        match &self.phase {
            Phase::Running { .. } => Some(Unsaved::Running),
            Phase::Stopped if !self.text.is_empty() => Some(Unsaved::Stopped),
            Phase::Done { saved: None, .. } if !self.text.is_empty() && !self.copied => {
                Some(Unsaved::Done)
            }
            _ => None,
        }
    }

    /// How much is done, in percent.
    fn percent(&self) -> u8 {
        match self.length_ms {
            Some(all) if all > 0 => (self.at_ms * 100 / all).min(100) as u8,
            _ => 0,
        }
    }

    /// "12:30 of 42:00".
    fn place(&self) -> String {
        let at = clock(self.at_ms);
        match self.length_ms {
            // An estimate for some formats.
            Some(all) if all >= self.at_ms => format!("{at} of {}", clock(all)),
            _ => at,
        }
    }

    /// How long it is, once it is all done.
    fn length(&self) -> String {
        words(self.at_ms)
    }
}

/// Work that would be lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsaved {
    /// It is being transcribed.
    Running,
    /// It was stopped, with some text.
    Stopped,
    /// It is done, but its text is neither saved nor copied.
    Done,
}

fn is_full(paragraph: &str) -> bool {
    let ends = ['.', '?', '!', '…', '。', '？', '！', '।'];
    paragraph.len() >= LONGEST || (paragraph.len() >= PARAGRAPH && paragraph.ends_with(ends))
}

/// "7:05", "1:02:09".
fn clock(ms: u64) -> String {
    let secs = ms / 1_000;
    let (hours, mins, secs) = (secs / 3_600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// "38 seconds", "42 minutes", "1 hour 12 minutes".
fn words(ms: u64) -> String {
    let count = |n: u64, what: &str| match n {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    };
    let secs = ms.div_ceil(1_000);
    if secs < 60 {
        return count(secs.max(1), "second");
    }
    let mins = (secs + 30) / 60;
    match (mins / 60, mins % 60) {
        (0, mins) => count(mins, "minute"),
        (hours, 0) => count(hours, "hour"),
        (hours, mins) => format!("{} {}", count(hours, "hour"), count(mins, "minute")),
    }
}

/// How long it takes, roughly.
fn estimate(ms: u64) -> String {
    let secs = ms / 1_000 / SPEED;
    if secs < 45 {
        "Takes less than a minute.".into()
    } else {
        format!("Takes about {}.", words(secs.div_ceil(60) * 60_000))
    }
}

/// What to ask before the window closes, if a recording's text would be lost.
pub fn closing(recording: Option<&Recording>) -> Option<Alert> {
    let recording = recording?;
    let (title, text) = match recording.unsaved()? {
        Unsaved::Running => (
            "Close the window and give up this recording?",
            "It is not done yet. Its text so far is not saved, and utter would have to start \
             again from the beginning.",
        ),
        Unsaved::Stopped => (
            "Close the window and give up this recording?",
            "It is stopped, not done. Its text so far is not saved, and utter would have to \
             start again from the beginning.",
        ),
        Unsaved::Done => (
            "Close the window without the text?",
            "The text of this recording is neither saved nor copied.",
        ),
    };
    Some(Alert {
        title: title.into(),
        text: text.into(),
        yes: "Close",
        danger: true,
    })
}

/// What to ask before another file takes the place of this one.
pub(super) fn replacing(recording: Option<&Recording>) -> Option<Alert> {
    recording?.unsaved().map(|_| Alert {
        title: "Go on without the text of this recording?".into(),
        text: "It is neither saved nor copied, and another file takes its place.".into(),
        yes: "Choose Another File",
        danger: true,
    })
}

/// The page for `state`.
pub(super) fn page(state: &State, config: &Config, usable: bool) -> Vec<Item> {
    let Some(r) = &state.recording else {
        return empty(None);
    };
    let act = |label, order, look| Button::new(label, Press::Act(Action::Recording(order)), look);
    let choose = |label, look| one(Button::new(label, Press::ChooseRecording, look));
    let file = |sub: String, control| Row {
        look: Title::OneLine,
        sub: Some(Sub::Plain(sub)),
        problem: r.trouble.clone(),
        ..Row::new(r.name.clone(), control).tile("waveform", Tint::Orange)
    };
    let bar = || Row::new("", Control::Bar(r.percent()));
    let mut items = Vec::new();
    match &r.phase {
        Phase::Unreadable => return empty(r.trouble.clone()),
        Phase::Opening => {
            items.push(group(
                None,
                vec![file("Opening it…".into(), Control::Spinner)],
            ));
        }
        Phase::Ready => {
            let length = r.length_ms.map_or("Its length is not known".into(), words);
            items.push(group(
                None,
                vec![file(length, choose("Change…", Look::Small))],
            ));
            items.push(after(config, usable));
            let (can, mut said) = start(state);
            if can {
                let estimate = r.length_ms.map(estimate).unwrap_or_default();
                said = format!("{estimate} You can go on dictating.").trim().into();
            }
            let go = Button {
                enabled: can,
                ..act("Start", Order::Go, Look::Default)
            };
            items.push(group(None, vec![Row::new(said, one(go))]));
        }
        Phase::Running { waiting, stopping } => {
            let mut sub = r.place();
            if *stopping {
                sub += ", stopping…";
            } else if *waiting {
                sub += ", waiting: utter is busy";
            }
            let stop = Button {
                enabled: !stopping,
                ..act("Stop", Order::Stop, Look::Plain)
            };
            let buttons = vec![act("Cancel", Order::Cancel, Look::Plain), stop];
            let mut rows = vec![file(sub, Control::Buttons(buttons))];
            if r.length_ms.is_some() {
                rows.push(bar());
            }
            items.push(group(None, rows));
            items.push(after(config, usable));
        }
        Phase::Stopped => {
            let (can, why) = start(state);
            let go = Button {
                enabled: can,
                ..act("Resume", Order::Go, Look::Default)
            };
            let buttons = vec![act("Cancel", Order::Cancel, Look::Plain), go];
            let mut row = file(
                format!("Stopped at {}", r.place()),
                Control::Buttons(buttons),
            );
            if !can {
                row.problem = Some(why);
            }
            let mut rows = vec![row];
            if r.length_ms.is_some() {
                rows.push(bar());
            }
            items.push(group(None, rows));
            items.push(after(config, usable));
        }
        Phase::Cancelled => {
            let row = file(
                format!("Cancelled at {}. Nothing was saved.", r.place()),
                choose("Another File…", Look::Plain),
            );
            items.push(group(None, vec![row]));
            if !r.text.is_empty() {
                let title = if r.copied {
                    "Copied"
                } else {
                    "The text so far"
                };
                let copy = one(act("Copy Text", Order::Copy, Look::Small));
                items.push(group(None, vec![Row::new(title, copy)]));
            }
        }
        Phase::Done { saved, cut } => {
            let sub = if r.text.is_empty() {
                format!("{}, and no speech in it", r.length())
            } else if *cut {
                format!("{} transcribed", r.length())
            } else {
                format!("{}, all of it transcribed", r.length())
            };
            let mut row = file(sub, choose("Another File…", Look::Plain));
            let copy = act("Copy Text", Order::Copy, Look::Small);
            let kept = match saved {
                Some(Saved { shown, .. }) => {
                    let title = if r.copied {
                        "Saved and copied"
                    } else {
                        "Saved"
                    };
                    let show = act("Show in Finder", Order::Show, Look::Small);
                    Some(Row {
                        sub: Some(Sub::Path(shown.clone())),
                        ..Row::new(title, Control::Buttons(vec![copy, show]))
                    })
                }
                None if r.text.is_empty() => None,
                None => {
                    let title = if r.copied { "Copied" } else { "Not saved" };
                    let mut buttons = vec![copy];
                    let problem = row.problem.take();
                    if problem.is_some() {
                        buttons.push(act("Save Again", Order::Save, Look::Small));
                    }
                    Some(Row {
                        problem,
                        ..Row::new(title, Control::Buttons(buttons))
                    })
                }
            };
            items.push(group(None, vec![row]));
            if let Some(kept) = kept {
                let failed = kept.problem.is_some();
                let mut rows = vec![kept];
                if failed {
                    rows.push(folder(config, usable));
                }
                items.push(group(None, rows));
            }
        }
    }
    if let Phase::Done { cut: true, .. } = r.phase {
        let at = clock(r.at_ms);
        items.push(note(format!(
            "The file is damaged or cut off at {at}: there is no text for anything after that."
        )));
    }
    if let Some(missing) = &r.missing {
        items.push(note(missing.clone()));
    }
    if !r.text.is_empty() {
        items.push(Item::Text(r.text.clone()));
    }
    items
}

/// No file yet, or one that cannot be read.
fn empty(problem: Option<String>) -> Vec<Item> {
    let choose = Button::new("Choose…", Press::ChooseRecording, Look::Plain);
    let mut items = vec![
        note(
            "Turns a voice memo, a meeting or a video into text, on this Mac. It can be of any \
             length.",
        ),
        group(
            None,
            vec![
                Row::new("Drop a recording or a video here", one(choose))
                    .tile("waveform", Tint::Orange)
                    .sub("M4A, MP3, WAV, FLAC, OGG, MP4, MOV, WebM and more"),
            ],
        ),
    ];
    items.extend(problem.map(trouble));
    items
}

/// Whether utter can transcribe now, and if not, why.
fn start(state: &State) -> (bool, String) {
    match (state.run, &state.unready) {
        (Run::Running { .. }, Some(Unready::Trouble(why))) => (false, why.clone()),
        // It waits for the model by itself.
        (Run::Running { .. }, _) => (true, String::new()),
        (Run::Stopped, _) => (
            false,
            "utter is stopped. Start it on the General page.".into(),
        ),
        (Run::Changing(_), _) => (false, "utter is starting or stopping.".into()),
    }
}

/// What happens when it is done.
fn after(config: &Config, usable: bool) -> Item {
    let choice = |label: &str, save: RecordingsSave| Choice {
        label: label.into(),
        value: format!("\"{}\"", save.as_str()),
        checked: config.recordings_save == save,
        enabled: true,
    };
    let choices = vec![
        choice("Copy to clipboard", RecordingsSave::Clipboard),
        choice("Save to file", RecordingsSave::File),
        choice("Save to file and copy to clipboard", RecordingsSave::Both),
    ];
    let mut rows =
        vec![Row::new("When done", Control::PopUp { key: SAVE, choices }).enabled(usable)];
    if config.recordings_save.saves() {
        rows.push(folder(config, usable));
    }
    group(None, rows)
}

fn folder(config: &Config, usable: bool) -> Row {
    let change = Button {
        enabled: usable,
        ..Button::new("Change…", Press::ChooseFolder, Look::Small)
    };
    Row {
        sub: Some(Sub::Path(config.recordings_folder.clone())),
        ..Row::new("Folder", one(change))
    }
}
