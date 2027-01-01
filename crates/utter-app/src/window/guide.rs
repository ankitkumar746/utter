//! The small box that floats beside System Settings and says what to click there, while the
//! user is on the way to allow something (user, 2027-01-01). This decides what it says, where
//! it stands and when it is there; `crate::macos::window` shows it. It only looks: it never
//! clicks or changes anything in System Settings.

use std::time::{Duration, Instant};

use super::layout::Rect;
use super::setup::{Foot, Line, Part, Screen, Shown, tile_of};
use super::{Button, Look as Size, Mark, Permission, Press};

/// How wide the box is.
pub const WIDTH: f64 = 330.0;
/// Around what is in it.
pub const PAD: f64 = 16.0;
/// Between System Settings and the box.
pub const GAP: f64 = 12.0;
/// The box starts this far below the top of System Settings.
pub const DOWN: f64 = 52.0;
/// System Settings may take this long to open.
const OPENS: Duration = Duration::from_secs(60);
/// How long the box says that it is done.
const SAYS_DONE: Duration = Duration::from_secs(5);

/// Whether there is a box for `what`. For the mic macOS has a window of its own.
pub fn has(what: Permission) -> bool {
    what != Permission::Mic
}

/// What the box says. `chosen_apps`: macOS lets the user pick the apps (27.3 and later);
/// `done`: it is allowed.
pub fn screen(what: Permission, chosen_apps: bool, done: bool) -> Screen {
    let (title, text) = match what {
        Permission::Mic => ("Let utter hear you", "In the list Microphone"),
        Permission::Keys => ("Let utter notice your key", "In the list Input Monitoring"),
        Permission::Paste if chosen_apps => {
            ("Let utter paste for you", "Only in the apps you choose")
        }
        Permission::Paste => ("Let utter paste for you", "In the list Accessibility"),
    };
    let head = Line::Head {
        tile: tile_of(what),
        title: title.into(),
        tag: None,
        text: text.into(),
        state: Shown::Nothing,
    };
    let mut lines = Vec::new();
    if done {
        let text = if what == Permission::Paste && chosen_apps {
            // macOS says so after the first app.
            "**Done.** You can add more apps, or close System Settings."
        } else {
            "**Done.** You can close System Settings."
        };
        lines.push(Line::Sign(Mark::Good, text.into()));
    } else {
        lines.extend(steps(what, chosen_apps));
        lines.push(Line::Wait("Waiting for you".into()));
    }
    let close = Button::new("Close", Press::Answer(false), Size::Small);
    lines.push(Line::Buttons(vec![close]));
    Screen {
        parts: vec![Part::Lines(vec![head]), Part::Lines(lines)],
        foot: Foot {
            step: None,
            note: "",
            buttons: Vec::new(),
        },
    }
}

fn steps(what: Permission, chosen_apps: bool) -> Vec<Line> {
    let (steps, missing) = match what {
        Permission::Paste if chosen_apps => (
            vec![
                "Click **+**.",
                "Pick **utter** under Recently Requested.",
                "Click **Choose Apps**.",
                "Add the apps you dictate into, and set each one to **Always**.",
            ],
            "No utter in step 2? Click **Choose App…** and pick it in Applications.",
        ),
        Permission::Keys => (
            vec![
                "Switch on **utter** in the list.",
                "Type your Mac password.",
                "If macOS offers Quit & Reopen, click **Later**.",
            ],
            "No utter in the list? Click **+** and pick it in Applications.",
        ),
        Permission::Mic | Permission::Paste => (
            vec![
                "Switch on **utter** in the list.",
                "Type your Mac password.",
            ],
            "No utter in the list? Click **+** and pick it in Applications.",
        ),
    };
    vec![Line::Numbered(steps), Line::Fine(missing.into())]
}

/// Where a box of this size stands: at the right of `window`, else at its left, else in the
/// lower right corner of `screen`. All of it is on `screen`.
pub fn beside(window: Rect, screen: Rect, (w, h): (f64, f64)) -> (f64, f64) {
    let (right, left) = (window.x + window.w + GAP, window.x - GAP - w);
    let (end, bottom) = (screen.x + screen.w, screen.y + screen.h);
    let fits = |x: f64| x >= screen.x && x + w <= end;
    let (x, y) = if fits(right) {
        (right, window.y + DOWN)
    } else if fits(left) {
        (left, window.y + DOWN)
    } else {
        (end - GAP - w, bottom - GAP - h)
    };
    // `max` last: on a screen that is too small the top, with the title, is what shows.
    (x.max(screen.x), y.min(bottom - h).max(screen.y))
}

/// The screen with the middle of `window`, or the first one.
pub fn screen_of(window: Rect, screens: &[Rect]) -> Option<Rect> {
    let (x, y) = (window.x + window.w / 2.0, window.y + window.h / 2.0);
    let holds = |s: &&Rect| x >= s.x && x < s.x + s.w && y >= s.y && y < s.y + s.h;
    screens.iter().find(holds).or(screens.first()).copied()
}

/// Of an app's windows, each with its layer, the one the user calls its window: the biggest
/// ordinary one (menus and the like are on other layers, questions are smaller).
pub fn main_window(windows: &[(i64, Rect)]) -> Option<Rect> {
    windows
        .iter()
        .filter(|(layer, _)| *layer == 0)
        .map(|(_, rect)| *rect)
        .max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
}

/// The app in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Front {
    /// System Settings.
    Settings,
    /// A part of macOS without a Dock icon, such as the question for the password.
    System,
    /// Any other app, utter's own window too.
    Other,
}

/// What is on the screen now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// System Settings runs.
    pub runs: bool,
    /// Its window, if that can be seen; `y` grows downwards.
    pub window: Option<Rect>,
    /// The app in front.
    pub front: Front,
    /// macOS allows it now.
    pub allowed: bool,
}

/// What to do with the box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Next {
    /// Show it beside this window.
    Show(Rect),
    /// Hide it, and look again.
    Hide,
    /// It is over.
    Close,
}

/// Follows System Settings for one permission.
#[derive(Debug, Clone, Copy)]
pub struct Watch {
    /// What the box is about.
    pub what: Permission,
    start: Instant,
    /// System Settings was there.
    seen: bool,
    /// It was the last ordinary app in front: a question of macOS's is about it, then.
    near: bool,
    /// Since when it is allowed.
    done: Option<Instant>,
}

impl Watch {
    /// The user was just sent to System Settings for `what`.
    pub fn new(what: Permission, now: Instant) -> Watch {
        Watch {
            what,
            start: now,
            seen: false,
            near: false,
            done: None,
        }
    }

    /// What to do now.
    pub fn look(&mut self, now: Instant, look: Look) -> Next {
        self.seen |= look.window.is_some();
        if look.front != Front::System {
            self.near = look.front == Front::Settings;
        }
        if look.allowed {
            let done = *self.done.get_or_insert(now);
            if now.duration_since(done) >= SAYS_DONE {
                return Next::Close;
            }
        } else {
            self.done = None;
        }
        let over = if self.seen {
            !look.runs
        } else {
            now.duration_since(self.start) >= OPENS
        };
        match look.window {
            _ if over => Next::Close,
            Some(window) if self.near => Next::Show(window),
            _ => Next::Hide,
        }
    }
}
