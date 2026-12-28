//! Quick actions after a dictation: when utter may press Return (asked for with Shift), and
//! when it may take the last dictation back with ⌘Z (asked for with Control, or in the menu).
//! Both only while the user is where they were: the same app in front, no key pressed and no
//! click since.

use std::time::Duration;

use utter_daemon::app_status::DictationSettings;

use crate::ptt::{Counts, Quick};

/// How long the app gets to take the paste before Return, and before a key press counts as
/// the user's.
pub const SETTLE: Duration = Duration::from_millis(100);
/// The longest time after a paste that it can be taken back.
pub const UNDO_FOR: Duration = Duration::from_secs(60);

/// Terminals: ⌘Z does not take back text there, and may do something else.
const TERMINALS: [&str; 13] = [
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "com.cmuxterm.app",
    "dev.warp.Warp-Stable",
    "dev.warp.Warp-Preview",
    "net.kovidgoyal.kitty",
    "com.github.wez.wezterm",
    "org.alacritty",
    "io.alacritty",
    "co.zeit.hyper",
    "org.tabby",
    "dev.commandline.waveterm",
];

/// Whether the app with this bundle ID is a terminal.
pub fn terminal(id: &str) -> bool {
    TERMINALS.iter().any(|t| t.eq_ignore_ascii_case(id))
}

/// Which of Shift and Control do more, as set.
pub fn switches(s: &DictationSettings) -> Quick {
    Quick {
        shift: s.shift_sends,
        control: s.control_undoes,
    }
}

/// Where the user is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// The app in front: its process and bundle ID.
    pub app: Option<(i32, String)>,
    /// How many keys and clicks macOS counted.
    pub counts: Counts,
}

/// What the user did since a [`Mark`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// Pressed a key or clicked.
    Typed,
    /// Went to another app.
    App,
}

/// Why the last dictation was not taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotUndone {
    /// utter typed nothing, or it is taken back already.
    Nothing,
    /// It is in a terminal.
    Terminal,
    /// Return was pressed after it.
    Sent,
    /// It is more than [`UNDO_FOR`] ago.
    TooLate,
    /// The user did something since.
    Moved(Moved),
    /// ⌘Z could not be pressed.
    NotPressed,
}

/// A place, and how many keys utter had pressed by then: macOS may count those too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// Where the user was.
    pub place: Place,
    /// utter's own key presses until then.
    pub presses: u32,
    /// What the user did since, once it is known.
    pub since: Option<Moved>,
}

impl Mark {
    /// Looks now, so that utter's own key presses until now hide no key of the user's later.
    /// To be called when none of them can be under way.
    pub fn look(&mut self, now: &Place, presses: u32) {
        self.since = self.moved(now, presses, 0);
        if self.since.is_none() {
            self.place = now.clone();
            self.presses = presses;
        }
    }

    /// What the user did between this mark and `now`, by when utter had pressed `presses`
    /// keys. `clicks`: how many clicks are fine (the menu's own).
    pub fn moved(&self, now: &Place, presses: u32, clicks: u32) -> Option<Moved> {
        if self.since.is_some() {
            return self.since;
        }
        if now.app.is_none() || now.app != self.place.app {
            return Some(Moved::App);
        }
        let (was, is) = (self.place.counts, now.counts);
        let ours = presses.wrapping_sub(self.presses);
        let typed = is.keys.wrapping_sub(was.keys) > ours;
        let clicked = is.clicks.wrapping_sub(was.clicks) > clicks;
        (typed || clicked).then_some(Moved::Typed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(pid: i32, keys: u32, clicks: u32) -> Place {
        Place {
            app: Some((pid, "com.example.chat".into())),
            counts: Counts { keys, clicks },
        }
    }

    #[test]
    fn a_key_a_click_or_another_app_is_noticed() {
        let mark = Mark {
            place: place(7, 10, 5),
            presses: 3,
            since: None,
        };
        let moved = |now, presses, clicks| mark.moved(&now, presses, clicks);
        assert_eq!(moved(place(7, 10, 5), 3, 0), None);
        assert_eq!(moved(place(7, 11, 5), 3, 0), Some(Moved::Typed));
        assert_eq!(moved(place(7, 10, 6), 3, 0), Some(Moved::Typed));
        assert_eq!(moved(place(8, 10, 5), 3, 0), Some(Moved::App));
        // utter's own key, whether macOS counts it or not.
        assert_eq!(moved(place(7, 11, 5), 4, 0), None);
        assert_eq!(moved(place(7, 10, 5), 4, 0), None);
        assert_eq!(moved(place(7, 12, 5), 4, 0), Some(Moved::Typed));
        // The menu's click.
        assert_eq!(moved(place(7, 10, 6), 3, 1), None);
        assert_eq!(moved(place(7, 10, 7), 3, 1), Some(Moved::Typed));
        // No app known: never the same one.
        let nowhere = Mark {
            place: Place::default(),
            presses: 0,
            since: None,
        };
        assert_eq!(nowhere.moved(&Place::default(), 0, 0), Some(Moved::App));
    }

    #[test]
    fn looking_again_leaves_no_room_for_a_key_of_the_users() {
        // utter pressed one key, macOS did not count it.
        let mut mark = Mark {
            place: place(7, 10, 5),
            presses: 0,
            since: None,
        };
        mark.look(&place(7, 10, 5), 1);
        assert_eq!(mark.moved(&place(7, 11, 5), 1, 0), Some(Moved::Typed));
        // What was seen once stays.
        mark.look(&place(8, 10, 5), 1);
        assert_eq!(mark.moved(&place(7, 10, 5), 9, 0), Some(Moved::App));
    }

    #[test]
    fn macos_counts_that_start_again_are_no_reason_to_press_a_key() {
        let mark = Mark {
            place: place(7, 10, 5),
            presses: 0,
            since: None,
        };
        assert_eq!(mark.moved(&place(7, 0, 0), 0, 0), Some(Moved::Typed));
    }

    #[test]
    fn terminals_are_known_by_their_id() {
        assert!(terminal("com.apple.Terminal") && terminal("com.apple.terminal"));
        assert!(!terminal("com.apple.Notes") && !terminal(""));
    }
}
