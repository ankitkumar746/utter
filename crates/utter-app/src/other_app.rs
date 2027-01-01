//! Dictating into an app the user has not allowed utter to paste in (macOS 27.3 and
//! later, "Choose Apps"): when utter offers to add it, and what the offer says. The user's
//! rules (2026-12-24): a small window the first time in each app; after "Not Now", once
//! more on the third dictation there after that; then never again. When utter could paste in
//! an app and no longer can (the user set it to "Ask First", or took it off the list), it asks again, twice
//! at most (2026-12-25). A ticked box ends it all at once.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file in the state folder: app IDs, counts and answers. Never any text.
pub const FILE: &str = "paste-offers.json";
/// The most apps remembered; with more, utter no longer offers new ones.
const MAX_APPS: usize = 200;
/// Read at most this much: a full file is well below it.
const MAX_BYTES: u64 = 128 * 1024;
/// The longest bundle ID remembered.
const MAX_ID: usize = 255;
/// The longest app name shown; longer ones end in "…".
const MAX_NAME: usize = 32;
/// Dictations into the app after the first offer until the last one.
const MORE: u8 = 3;
/// Offers for an app that stopped working, at most.
const AGAIN: u8 = 2;
/// utter's own bundle ID: it never offers to paste into itself.
pub const OWN_ID: &str = "local.utter";

/// An app utter may not paste in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// Its bundle ID.
    pub id: String,
    /// Its name, on one short line.
    pub name: String,
}

impl App {
    /// `None` for utter itself, or an ID that is empty or too long.
    pub fn new(id: &str, name: &str) -> Option<App> {
        (!id.is_empty() && id.len() <= MAX_ID && id != OWN_ID).then(|| App {
            id: id.to_owned(),
            name: short_name(name),
        })
    }
}

/// `name` on one line, shortened; "this app" when nothing is left.
pub fn short_name(name: &str) -> String {
    let name = utter_core::text::clean_text(name)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if name.is_empty() {
        "this app".to_owned()
    } else if name.chars().count() > MAX_NAME {
        name.chars().take(MAX_NAME - 1).chain(['…']).collect()
    } else {
        name
    }
}

/// Which offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// The first dictation into the app.
    First,
    /// The user keeps dictating into it.
    Last,
    /// utter could paste in it before, and now it cannot.
    Again,
}

/// What the window says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    /// The question.
    pub title: String,
    /// What happened to the text, and what to do in System Settings.
    pub text: String,
    /// The checkbox.
    pub never: String,
}

impl Offer {
    /// The window's words for the app called `name`.
    pub fn words(self, name: &str) -> Words {
        Words {
            title: match self {
                Offer::First => format!("Let utter paste in {name} too?"),
                Offer::Last => format!("You often dictate into {name}. Let utter paste there?"),
                Offer::Again => format!("utter can no longer paste in {name}. Allow it again?"),
            },
            text: format!(
                "Your words are copied: press ⌘V to paste them.\n\nTo let utter paste for \
                 you, open System Settings and add {name} to utter\u{2019}s apps. Already \
                 listed? Set it to Always."
            ),
            never: format!("Don\u{2019}t ask again for {name}"),
        }
    }
}

/// The user's answer; it comes back as the exit code of the process with the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    /// Open System Settings.
    pub open: bool,
    /// Never offer this app again.
    pub never: bool,
}

impl Answer {
    /// The exit code: 40 to 43 (clear of what a crash or a usage error gives).
    pub fn code(self) -> u8 {
        40 + u8::from(self.open) + 2 * u8::from(self.never)
    }

    /// The answer for an exit code; `None`: the window was not answered.
    pub fn from_code(code: Option<i32>) -> Option<Answer> {
        let bits = code?.checked_sub(40).filter(|b| (0..4).contains(b))?;
        Some(Answer {
            open: bits & 1 != 0,
            never: bits & 2 != 0,
        })
    }
}

/// What is remembered about one app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Seen {
    /// Offers shown.
    offers: u8,
    /// Dictations since the first offer.
    since: u8,
    /// The box was ticked.
    never: bool,
    /// utter could paste there since the last [`Offer::Again`].
    worked: bool,
    /// Offers shown because it stopped working.
    again: u8,
}

/// Every app offered so far.
#[derive(Debug)]
pub struct Offers {
    file: PathBuf,
    apps: BTreeMap<String, Seen>,
}

impl Offers {
    /// Reads the file in `state_dir`; a missing or damaged one counts as empty.
    pub fn load(state_dir: &Path) -> Offers {
        let file = state_dir.join(FILE);
        let apps = utter_core::statefile::read_capped(&file, MAX_BYTES)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Offers { file, apps }
    }

    /// Notes a dictation that went to the clipboard because of the app `id`, and says
    /// which offer to show now. `free`: no such window is open.
    pub fn dictated(&mut self, id: &str, free: bool) -> Option<Offer> {
        let Some(seen) = self.apps.get_mut(id) else {
            if !free || self.apps.len() >= MAX_APPS {
                return None;
            }
            let first = Seen {
                offers: 1,
                ..Seen::default()
            };
            self.apps.insert(id.to_owned(), first);
            self.save();
            return Some(Offer::First);
        };
        // Not counted while a window is open: "after Not Now" starts at the answer.
        if seen.never || !free {
            return None;
        }
        if seen.worked && seen.again < AGAIN {
            seen.worked = false;
            seen.again += 1;
            // The user knows the window by now: only this kind from here on.
            seen.offers = 2;
            self.save();
            return Some(Offer::Again);
        }
        if seen.offers > 1 {
            return None;
        }
        seen.since = seen.since.saturating_add(1);
        let last = seen.since >= MORE;
        if last {
            seen.offers = 2;
        }
        self.save();
        last.then_some(Offer::Last)
    }

    /// utter pasted in the app `id`, which the user chose. Saved only when that is new.
    pub fn pasted(&mut self, id: &str) {
        if !self.apps.contains_key(id) && self.apps.len() >= MAX_APPS {
            return;
        }
        let seen = self.apps.entry(id.to_owned()).or_default();
        if !seen.worked {
            seen.worked = true;
            self.save();
        }
    }

    /// The window for this offer could not be shown: it does not count.
    pub fn not_shown(&mut self, id: &str, which: Offer) {
        match (which, self.apps.get_mut(id)) {
            (Offer::Last, Some(seen)) => seen.offers = 1,
            (Offer::Again, Some(seen)) => {
                seen.worked = true;
                seen.again = seen.again.saturating_sub(1);
            }
            _ => {
                self.apps.remove(id);
            }
        }
        self.save();
    }

    /// The user ticked the box for the app `id`.
    pub fn never(&mut self, id: &str) {
        if let Some(seen) = self.apps.get_mut(id) {
            seen.never = true;
            self.save();
        }
    }

    /// Kept in memory when it cannot be saved: then a restart may offer again.
    fn save(&self) {
        let saved = serde_json::to_vec(&self.apps)
            .map_err(std::io::Error::other)
            .and_then(|bytes| utter_core::statefile::write_atomic(&self.file, &bytes));
        if let Err(e) = saved {
            eprintln!("utter: could not save {FILE} ({e})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offers() -> (tempfile::TempDir, Offers) {
        let dir = tempfile::tempdir().expect("dir");
        let offers = Offers::load(dir.path());
        (dir, offers)
    }

    #[test]
    fn an_app_is_offered_first_and_once_more_after_three_dictations() {
        let (dir, mut o) = offers();
        let mut got: Vec<_> = (0..2).map(|_| o.dictated("notes", true)).collect();
        // A restart in between changes nothing.
        let mut o = Offers::load(dir.path());
        got.extend((0..6).map(|_| o.dictated("notes", true)));
        let mut want = vec![None; 8];
        want[0] = Some(Offer::First);
        want[3] = Some(Offer::Last);
        assert_eq!(got, want);
        assert_eq!(o.dictated("mail", true), Some(Offer::First), "per app");
    }

    #[test]
    fn an_app_that_worked_is_asked_about_again_when_it_stops_twice_at_most() {
        let (dir, mut o) = offers();
        // Set up in System Settings before the first dictation there: never offered.
        o.pasted("textedit");
        o.pasted("textedit");
        // A restart in between changes nothing.
        let mut o = Offers::load(dir.path());
        assert_eq!(o.dictated("textedit", true), Some(Offer::Again));
        // Not Now: quiet until it works and stops once more.
        assert!((0..9).all(|_| o.dictated("textedit", true).is_none()));
        o.pasted("textedit");
        assert_eq!(o.dictated("textedit", true), Some(Offer::Again));
        // A restart does not start the count again.
        let mut o = Offers::load(dir.path());
        o.pasted("textedit");
        assert!((0..9).all(|_| o.dictated("textedit", true).is_none()));
    }

    #[test]
    fn a_dictation_that_changes_nothing_writes_nothing() {
        let (dir, mut o) = offers();
        let file = dir.path().join(FILE);
        o.pasted("notes");
        std::fs::remove_file(&file).expect("saved the first time");
        o.pasted("notes");
        assert!(!file.exists(), "it still works");
        for _ in 0..2 {
            assert_eq!(o.dictated("notes", true), Some(Offer::Again));
            o.pasted("notes");
        }
        o.dictated("notes", true);
        std::fs::remove_file(&file).expect("saved");
        o.pasted("notes");
        o.dictated("notes", true);
        assert!(!file.exists(), "no more windows to come");
    }

    #[test]
    fn an_app_offered_before_is_asked_about_when_it_stops_working() {
        let (_dir, mut o) = offers();
        assert_eq!(o.dictated("notes", true), Some(Offer::First));
        o.pasted("notes");
        // Not while another window is open; then it still comes.
        assert_eq!(o.dictated("notes", false), None);
        assert_eq!(o.dictated("notes", true), Some(Offer::Again));
        // Its window never showed: it comes again, and does not count.
        o.not_shown("notes", Offer::Again);
        assert_eq!(o.dictated("notes", true), Some(Offer::Again));
        o.pasted("notes");
        assert_eq!(o.dictated("notes", true), Some(Offer::Again));
    }

    #[test]
    fn a_ticked_box_also_ends_it_for_an_app_that_worked() {
        let (_dir, mut o) = offers();
        o.dictated("notes", true);
        o.never("notes");
        o.pasted("notes");
        assert!((0..9).all(|_| o.dictated("notes", true).is_none()));
        o.pasted("mail");
        assert_eq!(o.dictated("mail", true), Some(Offer::Again));
        o.never("mail");
        o.pasted("mail");
        assert!((0..9).all(|_| o.dictated("mail", true).is_none()));
    }

    #[test]
    fn a_list_from_before_this_version_is_read() {
        let dir = tempfile::tempdir().expect("dir");
        let old = r#"{"notes":{"offers":2,"since":3,"never":false}}"#;
        std::fs::write(dir.path().join(FILE), old).expect("write");
        let mut o = Offers::load(dir.path());
        assert_eq!(o.dictated("notes", true), None);
        o.pasted("notes");
        assert_eq!(o.dictated("notes", true), Some(Offer::Again));
    }

    #[test]
    fn a_ticked_box_ends_it_for_that_app_only() {
        let (dir, mut o) = offers();
        o.dictated("notes", true);
        o.never("notes");
        let mut o = Offers::load(dir.path());
        assert!((0..9).all(|_| o.dictated("notes", true).is_none()));
        assert_eq!(o.dictated("mail", true), Some(Offer::First));
    }

    #[test]
    fn an_offer_waits_while_another_window_is_open() {
        let (_dir, mut o) = offers();
        assert_eq!(o.dictated("mail", false), None);
        assert_eq!(o.dictated("mail", true), Some(Offer::First));
        for _ in 0..5 {
            assert_eq!(o.dictated("mail", false), None);
        }
        // "After that" starts at the answer, not while the window is still open.
        let after: Vec<_> = (0..3).map(|_| o.dictated("mail", true)).collect();
        assert_eq!(after, [None, None, Some(Offer::Last)]);
    }

    #[test]
    fn an_offer_whose_window_never_showed_comes_again() {
        let (dir, mut o) = offers();
        assert_eq!(o.dictated("mail", true), Some(Offer::First));
        o.not_shown("mail", Offer::First);
        let mut o2 = Offers::load(dir.path());
        assert_eq!(o2.dictated("mail", true), Some(Offer::First));
        for _ in 0..2 {
            o2.dictated("mail", true);
        }
        assert_eq!(o2.dictated("mail", true), Some(Offer::Last));
        o2.not_shown("mail", Offer::Last);
        assert_eq!(o2.dictated("mail", true), Some(Offer::Last));
        assert_eq!(o2.dictated("mail", true), None);
    }

    #[test]
    fn the_file_is_private_and_a_damaged_one_counts_as_empty() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, mut o) = offers();
        o.dictated("notes", true);
        let file = dir.path().join(FILE);
        let mode = std::fs::metadata(&file).expect("file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::write(&file, "{ not json").expect("write");
        let mut o = Offers::load(dir.path());
        assert_eq!(o.dictated("notes", true), Some(Offer::First));
    }

    #[test]
    fn a_full_list_offers_no_new_app_but_keeps_the_old_ones() {
        let (dir, mut o) = offers();
        let id = |i: usize| format!("{i}{}", "x".repeat(MAX_ID - 3));
        for i in 0..MAX_APPS {
            assert_eq!(o.dictated(&id(i), true), Some(Offer::First));
        }
        assert_eq!(
            o.dictated("one.more", true),
            None,
            "or it would ask each time"
        );
        for i in 0..MAX_APPS {
            o.pasted(&id(i));
        }
        o.pasted("one.more");
        let o = Offers::load(dir.path());
        assert_eq!(o.apps.len(), MAX_APPS, "a full file can be read back");
    }

    #[test]
    fn an_app_has_an_id_and_a_name_on_one_short_line() {
        let app = App::new("com.apple.Notes", " Notes\n2 ").expect("app");
        assert_eq!(
            (app.id.as_str(), app.name.as_str()),
            ("com.apple.Notes", "Notes 2")
        );
        assert_eq!(App::new("", "Notes"), None);
        assert_eq!(App::new(&"x".repeat(MAX_ID + 1), "Notes"), None);
        assert_eq!(App::new(OWN_ID, "utter"), None);
        assert_eq!(short_name("\u{202e}\n"), "this app");
        assert_eq!(short_name(&"é".repeat(80)).chars().count(), MAX_NAME);
    }

    #[test]
    fn the_window_says_the_words_are_safe_and_what_to_do() {
        let first = Offer::First.words("Notes");
        assert_eq!(first.title, "Let utter paste in Notes too?");
        assert_eq!(first.never, "Don\u{2019}t ask again for Notes");
        let last = Offer::Last.words("Notes");
        assert_eq!(
            last.title,
            "You often dictate into Notes. Let utter paste there?"
        );
        let again = Offer::Again.words("Notes");
        assert_eq!(
            again.title,
            "utter can no longer paste in Notes. Allow it again?"
        );
        for w in [first, last, again] {
            assert!(w.text.contains("press ⌘V"), "{}", w.text);
            assert!(
                w.text.contains(
                    "add Notes to utter\u{2019}s apps. Already listed? Set it to Always."
                ),
                "{}",
                w.text
            );
        }
    }

    #[test]
    fn an_answer_survives_the_trip_through_the_exit_code() {
        for (open, never) in [(false, false), (false, true), (true, false), (true, true)] {
            let a = Answer { open, never };
            assert_eq!(Answer::from_code(Some(a.code().into())), Some(a));
        }
        for code in [None, Some(0), Some(1), Some(2), Some(101), Some(134)] {
            assert_eq!(Answer::from_code(code), None);
        }
    }
}
