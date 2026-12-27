//! What the window shows from the moment the user confirmed uninstalling: that it goes on,
//! then what is still on this Mac. The app is gone by then, so nothing else can be done here.

use super::setup::{Foot, Line, Part, Screen};
use super::{Button, Facts, Look, Mark, Press};

/// Uninstalling, once the user asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// Going on now.
    Running,
    /// Over.
    Done(Rest),
}

/// What is still on this Mac afterwards, a text for people each. The source folder is not in
/// it: it always stays.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rest {
    /// What should be gone and is not, and what to do about it.
    pub failed: Vec<String>,
    /// What was left on purpose.
    pub kept: Vec<String>,
}

/// The screen for `removal`, which is in `facts`.
pub fn screen(facts: &Facts, removal: &Removal) -> Screen {
    let rest = match removal {
        Removal::Running => {
            return Screen {
                parts: vec![
                    Part::Hero("Removing utter…", "utter is stopped first, then deleted."),
                    Part::Lines(vec![Line::Wait(
                        "This can take a minute. Please leave this window open.".into(),
                    )]),
                ],
                foot: Foot {
                    step: None,
                    note: "",
                    buttons: Vec::new(),
                },
            };
        }
        Removal::Done(rest) => rest,
    };
    let mut parts = Vec::new();
    if rest.failed.is_empty() {
        parts.push(Part::Hero("utter is removed", "You can close this window."));
    } else {
        parts.push(Part::Hero(
            "utter is not completely removed",
            "Some of it could not be removed. This needs you:",
        ));
        let mut lines: Vec<Line> = rest
            .failed
            .iter()
            .map(|text| Line::Plain(Mark::Warn, text.clone()))
            .collect();
        lines.push(Line::Fine(format!(
            "To try all of it again, run utter uninstall in Terminal. If that command is gone, \
             run scripts/uninstall.sh in {}.",
            facts.source
        )));
        parts.push(Part::Card(false, lines));
    }
    let mut lines = vec![Line::Text("**Still on this Mac, on purpose:**".into())];
    lines.extend(
        rest.kept
            .iter()
            .map(|text| Line::Plain(Mark::Left, text.clone())),
    );
    lines.push(Line::Plain(
        Mark::Left,
        format!(
            "The source folder {}, and the build tools (Homebrew, Rust, cmake).",
            facts.source
        ),
    ));
    parts.push(Part::Card(false, lines));
    let close = Button::new("Close", Press::Quit, Look::Default);
    Screen {
        parts,
        foot: Foot {
            step: None,
            note: "",
            buttons: vec![close],
        },
    }
}
