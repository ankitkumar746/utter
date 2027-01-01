//! Where a dictation's text goes, as pure decisions over a clipboard and a key poster
//! (the macOS parts are behind the two traits, so every case is a test).
//!
//! Typed output: save the clipboard, put the text on it (marked transient and this-Mac
//! only), press ⌘V, and after [`RESTORE_DELAY`] put the saved clipboard back, but only
//! if it still holds utter's text. If anything else wrote the clipboard in between,
//! that content is left alone.

use std::time::Duration;

/// The largest clipboard utter saves and restores.
pub const SNAPSHOT_CAP: usize = 10 * 1024 * 1024;
/// Time for the app to read the clipboard after ⌘V before it is restored.
pub const RESTORE_DELAY: Duration = Duration::from_millis(500);
/// The longest text typed (5 minutes of speech is about 6,000 characters).
pub const MAX_CHARS: usize = 20_000;

/// Text from the worker made safe to type: no control or invisible format characters;
/// every line or paragraph break and tab is a space (a dictation can never press
/// Return); runs of spaces collapsed; at most [`MAX_CHARS`] characters.
pub fn clean(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}' => ' ',
            c => c,
        })
        .collect();
    let filtered = utter_core::text::clean_text(&spaced);
    filtered
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_CHARS)
        .collect()
}

/// One clipboard item: its types and their data. Its `Debug` shows types and sizes only.
#[derive(Clone, PartialEq, Eq)]
pub struct Item(pub Vec<(String, Vec<u8>)>);

impl std::fmt::Debug for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(
                self.0
                    .iter()
                    .map(|(t, d)| format!("{t} [{} bytes]", d.len())),
            )
            .finish()
    }
}

/// A saved clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Snapshot {
    /// The items (none for an empty clipboard), and how many types gave no data.
    Items { items: Vec<Item>, skipped: usize },
    /// Over [`SNAPSHOT_CAP`]: not saved.
    TooBig,
    /// Could not be read in time.
    Unreadable,
    /// A password manager's concealed content: not kept; the clipboard is cleared
    /// instead of restored (as its manager would have done).
    Concealed,
}

/// The marker password managers put on concealed content (nspasteboard.org).
pub const CONCEALED_TYPE: &str = "org.nspasteboard.ConcealedType";

/// The clipboard.
pub trait Pasteboard {
    /// Changes every time anything writes the clipboard.
    fn change_count(&self) -> i64;
    /// Everything on it, up to `cap` bytes.
    fn snapshot(&self, cap: usize) -> Snapshot;
    /// Replaces it with `text`, kept on this Mac only; `transient` marks it for clipboard
    /// managers to skip. Returns the change count after the write.
    fn write_text(&mut self, text: &str, transient: bool) -> i64;
    /// Puts saved items back, kept on this Mac only.
    fn restore(&mut self, items: &[Item]);
    /// Empties it.
    fn clear(&mut self);
}

/// Where macOS lets utter press keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// In every app (allowed before macOS 27.3, or "Override System Protections").
    Everywhere,
    /// In the app in front, which the user chose ("Choose Apps", macOS 27.3).
    ThisApp,
    /// Not by keys, but utter's own window is in front, and it pastes when asked.
    OwnWindow,
    /// Not in the app in front.
    No,
}

impl Reach {
    /// From macOS's two answers; the second is asked only when the first is no.
    pub fn of(everywhere: bool, this_app: impl FnOnce() -> bool) -> Reach {
        if everywhere {
            Reach::Everywhere
        } else if this_app() {
            Reach::ThisApp
        } else {
            Reach::No
        }
    }

    /// With utter's own window in front or not: macOS lets utter press keys there only if the
    /// user chose utter itself as an app, which nobody thinks of.
    pub fn or_own_window(self, in_front: bool) -> Reach {
        if self == Reach::No && in_front {
            Reach::OwnWindow
        } else {
            self
        }
    }
}

/// What utter presses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// ⌘V: types the words.
    Paste,
    /// ⌘Z: takes them back (only if the user asked with Control, or in the menu).
    Undo,
}

/// What became of a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// Sent.
    Sent,
    /// No key: utter's own window was asked to paste. Whether it did is not known.
    Asked,
    /// Not sent: the user moved to an app utter may not press keys in.
    NotAllowed,
    /// Not sent: a password field has focus, the screen is locked, or it failed.
    Refused,
}

/// Presses keys for utter.
pub trait Poster {
    /// Whether macOS lets utter press keys in the app in front.
    fn may_post(&self) -> bool;
    /// Presses `key`, unless something changed since the last look.
    fn press(&self, key: Key) -> Press;
}

/// Why the text was not typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// utter may not press keys in this app: the text is on the clipboard instead.
    NoPostAccess,
    /// The clipboard changed between utter's write and ⌘V: nothing pasted, and the
    /// other content is left alone.
    ClipboardChanged,
    /// ⌘V could not be pressed: the clipboard was put back.
    PostFailed,
}

/// The outcome of [`Output::paste`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pasted {
    /// Typed; the clipboard is restored after [`RESTORE_DELAY`].
    Typed,
    /// utter's own window was asked to paste. It may have had nowhere to, so the words stay on
    /// the clipboard, as a normal copy after [`RESTORE_DELAY`].
    Asked,
    /// Only on the clipboard.
    OnClipboard(Reason),
    /// Neither typed nor on the clipboard.
    NotDelivered(Reason),
}

/// The outcome of a restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restored {
    /// Back as it was.
    Restored,
    /// Back, except types that gave no data when saved.
    Partial { skipped: usize },
    /// Not restored: something else was copied since (left as it is).
    ChangedSince,
    /// Not restored: it was over the size cap or unreadable; utter's text stays on it.
    NotSaved,
    /// It held a password manager's concealed content: emptied, not restored.
    Cleared,
    /// `type_and_copy`: the typed text was left on the clipboard as a normal copy.
    Kept,
}

/// What happens once the typed text has been pasted.
#[derive(PartialEq, Eq)]
enum After {
    /// Put the user's clipboard back.
    Restore(Snapshot),
    /// Leave this text as a normal (syncing) copy.
    Keep(String),
}

impl std::fmt::Debug for After {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            After::Restore(s) => f.debug_tuple("Restore").field(s).finish(),
            After::Keep(t) => write!(f, "Keep([{} chars])", t.chars().count()),
        }
    }
}

/// The output queue's state: at most one restore pending. A new paste first restores the
/// pending one, so it never saves utter's own text as "the user's clipboard".
#[derive(Debug, Default)]
pub struct Output {
    pending: Option<(i64, After)>,
}

impl Output {
    /// Whether a restore is waiting.
    pub fn restore_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Types `text` (already [`clean`]ed) into the focused app.
    pub fn paste(&mut self, pb: &mut dyn Pasteboard, post: &dyn Poster, text: &str) -> Pasted {
        self.restore(pb);
        if !post.may_post() {
            pb.write_text(text, false);
            return Pasted::OnClipboard(Reason::NoPostAccess);
        }
        let saved = After::Restore(self.save(pb));
        self.type_now(pb, post, text, saved)
    }

    /// Types `text` and then leaves it on the clipboard (`type_and_copy`). The old
    /// clipboard is replaced, so it is never read.
    pub fn paste_and_keep(
        &mut self,
        pb: &mut dyn Pasteboard,
        post: &dyn Poster,
        text: &str,
    ) -> Pasted {
        self.restore(pb);
        if !post.may_post() {
            pb.write_text(text, false);
            return Pasted::OnClipboard(Reason::NoPostAccess);
        }
        self.type_now(pb, post, text, After::Keep(text.to_owned()))
    }

    fn save(&self, pb: &dyn Pasteboard) -> Snapshot {
        match pb.snapshot(SNAPSHOT_CAP) {
            Snapshot::Items { items, .. }
                if items
                    .iter()
                    .any(|i| i.0.iter().any(|(t, _)| t == CONCEALED_TYPE)) =>
            {
                Snapshot::Concealed
            }
            other => other,
        }
    }

    fn type_now(
        &mut self,
        pb: &mut dyn Pasteboard,
        post: &dyn Poster,
        text: &str,
        saved: After,
    ) -> Pasted {
        let written = pb.write_text(text, true);
        if pb.change_count() != written {
            return Pasted::NotDelivered(Reason::ClipboardChanged);
        }
        match post.press(Key::Paste) {
            Press::Sent => {
                self.pending = Some((written, saved));
                Pasted::Typed
            }
            Press::Asked => {
                self.pending = Some((written, After::Keep(text.to_owned())));
                Pasted::Asked
            }
            Press::NotAllowed => {
                pb.write_text(text, false);
                Pasted::OnClipboard(Reason::NoPostAccess)
            }
            // Never a normal copy here: a password field may have focus.
            Press::Refused => {
                match saved {
                    After::Restore(_) => {
                        self.pending = Some((written, saved));
                        if self.restore(pb) == Some(Restored::NotSaved) {
                            pb.clear();
                        }
                    }
                    // The old clipboard was never read, so there is nothing to put back.
                    After::Keep(_) if pb.change_count() == written => pb.clear(),
                    After::Keep(_) => {}
                }
                Pasted::NotDelivered(Reason::PostFailed)
            }
        }
    }

    /// Puts `text` on the clipboard only (`dictation_output = "clipboard"`).
    pub fn copy(&mut self, pb: &mut dyn Pasteboard, text: &str) {
        self.restore(pb);
        pb.write_text(text, false);
    }

    /// Restores the pending clipboard now (after the delay, before a new paste, and
    /// before utter exits). `None` if nothing was pending.
    pub fn restore(&mut self, pb: &mut dyn Pasteboard) -> Option<Restored> {
        let (written, saved) = self.pending.take()?;
        if pb.change_count() != written {
            return Some(Restored::ChangedSince);
        }
        let saved = match saved {
            After::Restore(s) => s,
            After::Keep(text) => {
                pb.write_text(&text, false);
                return Some(Restored::Kept);
            }
        };
        Some(match saved {
            Snapshot::Items { items, skipped } => {
                pb.restore(&items);
                if skipped > 0 {
                    Restored::Partial { skipped }
                } else {
                    Restored::Restored
                }
            }
            Snapshot::TooBig | Snapshot::Unreadable => Restored::NotSaved,
            Snapshot::Concealed => {
                pb.clear();
                Restored::Cleared
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A clipboard in memory. `interloper`: another app writes right after utter does.
    #[derive(Default)]
    struct Fake {
        items: Vec<Item>,
        count: i64,
        transient: bool,
        interloper: bool,
        unreadable: bool,
        cleared: bool,
    }

    impl Fake {
        fn holding(items: Vec<Item>) -> Fake {
            Fake {
                items,
                ..Fake::default()
            }
        }
        fn text(&self) -> Option<&[u8]> {
            self.items
                .first()?
                .0
                .iter()
                .find(|(t, _)| t == "public.utf8-plain-text")
                .map(|(_, d)| d.as_slice())
        }
        fn someone_copies(&mut self, what: &str) {
            self.items = vec![plain(what)];
            self.count += 1;
            self.transient = false;
        }
    }

    impl Pasteboard for Fake {
        fn change_count(&self) -> i64 {
            self.count
        }
        fn snapshot(&self, cap: usize) -> Snapshot {
            if self.unreadable {
                return Snapshot::Unreadable;
            }
            let size: usize = self
                .items
                .iter()
                .flat_map(|i| &i.0)
                .map(|(_, d)| d.len())
                .sum();
            if size > cap {
                return Snapshot::TooBig;
            }
            Snapshot::Items {
                items: self.items.clone(),
                skipped: 0,
            }
        }
        fn write_text(&mut self, text: &str, transient: bool) -> i64 {
            self.items = vec![plain(text)];
            self.count += 1;
            self.transient = transient;
            let written = self.count;
            if self.interloper {
                self.someone_copies("theirs");
            }
            written
        }
        fn restore(&mut self, items: &[Item]) {
            self.items = items.to_vec();
            self.count += 1;
            self.transient = false;
        }
        fn clear(&mut self) {
            self.items.clear();
            self.count += 1;
            self.cleared = true;
        }
    }

    struct Keys {
        allowed: bool,
        press: Press,
        pressed: Cell<u32>,
    }

    fn keys() -> Keys {
        Keys {
            allowed: true,
            press: Press::Sent,
            pressed: Cell::new(0),
        }
    }

    impl Poster for Keys {
        fn may_post(&self) -> bool {
            self.allowed
        }
        fn press(&self, _key: Key) -> Press {
            self.pressed.set(self.pressed.get() + 1);
            self.press
        }
    }

    fn plain(s: &str) -> Item {
        Item(vec![(
            "public.utf8-plain-text".into(),
            s.as_bytes().to_vec(),
        )])
    }

    fn image() -> Item {
        Item(vec![
            ("public.png".into(), vec![0x89, b'P', b'N', b'G', 1, 2, 3]),
            ("public.tiff".into(), vec![b'I', b'I', 42, 0]),
        ])
    }

    #[test]
    fn one_app_is_asked_about_only_without_the_wider_permission() {
        let unasked = || -> bool { panic!("already allowed everywhere") };
        assert_eq!(Reach::of(true, unasked), Reach::Everywhere);
        assert_eq!(Reach::of(false, || true), Reach::ThisApp);
        assert_eq!(Reach::of(false, || false), Reach::No);
    }

    #[test]
    fn utters_own_window_needs_no_permission() {
        assert_eq!(Reach::No.or_own_window(true), Reach::OwnWindow);
        assert_eq!(Reach::No.or_own_window(false), Reach::No);
        // Where keys work, nothing changes.
        for reach in [Reach::Everywhere, Reach::ThisApp] {
            assert_eq!(reach.or_own_window(true), reach);
        }
    }

    #[test]
    fn typed_text_is_pasted_marked_transient_and_the_clipboard_comes_back() {
        for before in [
            vec![plain("mine")],
            vec![image()],
            vec![
                plain("one"),
                image(),
                Item(vec![("public.file-url".into(), b"file:///x".to_vec())]),
            ],
            vec![],
        ] {
            let mut pb = Fake::holding(before.clone());
            let post = keys();
            let mut out = Output::default();
            assert_eq!(out.paste(&mut pb, &post, "hello"), Pasted::Typed);
            assert_eq!(pb.text(), Some(&b"hello"[..]));
            assert!(pb.transient);
            assert_eq!(post.pressed.get(), 1);
            assert_eq!(out.restore(&mut pb), Some(Restored::Restored));
            assert_eq!(pb.items, before, "exactly as before");
            assert!(!out.restore_pending());
        }
    }

    #[test]
    fn something_copied_before_the_restore_is_left_alone() {
        let mut pb = Fake::holding(vec![plain("mine")]);
        let mut out = Output::default();
        out.paste(&mut pb, &keys(), "hello");
        pb.someone_copies("copied just now");
        assert_eq!(out.restore(&mut pb), Some(Restored::ChangedSince));
        assert_eq!(pb.text(), Some(&b"copied just now"[..]));
    }

    #[test]
    fn a_clipboard_changed_before_the_paste_gets_no_paste_and_is_not_overwritten() {
        let mut pb = Fake::holding(vec![plain("mine")]);
        pb.interloper = true;
        let post = keys();
        let mut out = Output::default();
        assert_eq!(
            out.paste(&mut pb, &post, "hello"),
            Pasted::NotDelivered(Reason::ClipboardChanged)
        );
        assert_eq!(post.pressed.get(), 0, "no ⌘V of someone else's content");
        assert_eq!(pb.text(), Some(&b"theirs"[..]));
        assert!(!out.restore_pending());
    }

    #[test]
    fn without_accessibility_the_text_is_a_plain_copy() {
        let mut pb = Fake::holding(vec![plain("mine")]);
        let post = Keys {
            allowed: false,
            ..keys()
        };
        let mut out = Output::default();
        assert_eq!(
            out.paste(&mut pb, &post, "hello"),
            Pasted::OnClipboard(Reason::NoPostAccess)
        );
        assert_eq!(pb.text(), Some(&b"hello"[..]));
        assert!(!pb.transient, "a normal copy the user can paste anywhere");
        assert!(!out.restore_pending());
    }

    #[test]
    fn moving_to_an_app_not_allowed_just_before_the_paste_leaves_a_plain_copy() {
        for keep in [false, true] {
            let mut pb = Fake::holding(vec![plain("mine")]);
            let post = Keys {
                press: Press::NotAllowed,
                ..keys()
            };
            let mut out = Output::default();
            let pasted = if keep {
                out.paste_and_keep(&mut pb, &post, "hello")
            } else {
                out.paste(&mut pb, &post, "hello")
            };
            assert_eq!(pasted, Pasted::OnClipboard(Reason::NoPostAccess));
            assert_eq!(pb.text(), Some(&b"hello"[..]));
            assert!(!pb.transient, "a normal copy the user can paste anywhere");
            assert!(!out.restore_pending());
        }
    }

    #[test]
    fn a_refused_key_press_leaves_no_copy_with_type_and_copy_either() {
        let mut pb = Fake::holding(vec![plain("mine")]);
        let post = Keys {
            press: Press::Refused,
            ..keys()
        };
        let mut out = Output::default();
        assert_eq!(
            out.paste_and_keep(&mut pb, &post, "hello"),
            Pasted::NotDelivered(Reason::PostFailed)
        );
        assert_eq!(pb.text(), None, "a password field may have focus");
        assert!(!out.restore_pending());
    }

    #[test]
    fn a_refused_key_press_leaves_no_copy_when_the_clipboard_was_not_saved() {
        let mut pb = Fake::holding(vec![plain("mine")]);
        pb.unreadable = true;
        let post = Keys {
            press: Press::Refused,
            ..keys()
        };
        let mut out = Output::default();
        assert_eq!(
            out.paste(&mut pb, &post, "hello"),
            Pasted::NotDelivered(Reason::PostFailed)
        );
        assert_eq!(pb.text(), None);
    }

    #[test]
    fn a_refused_key_press_puts_the_clipboard_back_at_once() {
        let mut pb = Fake::holding(vec![image()]);
        let post = Keys {
            press: Press::Refused,
            ..keys()
        };
        let mut out = Output::default();
        assert_eq!(
            out.paste(&mut pb, &post, "hello"),
            Pasted::NotDelivered(Reason::PostFailed)
        );
        assert_eq!(pb.items, vec![image()]);
        assert!(!out.restore_pending());
    }

    #[test]
    fn a_clipboard_too_big_or_unreadable_is_not_restored_and_says_so() {
        let big = Item(vec![("public.tiff".into(), vec![0; SNAPSHOT_CAP + 1])]);
        let mut pb = Fake::holding(vec![big]);
        let mut out = Output::default();
        assert_eq!(out.paste(&mut pb, &keys(), "hello"), Pasted::Typed);
        assert_eq!(out.restore(&mut pb), Some(Restored::NotSaved));
        assert_eq!(pb.text(), Some(&b"hello"[..]));
        let mut pb = Fake::holding(vec![plain("x")]);
        pb.unreadable = true;
        out.paste(&mut pb, &keys(), "hello");
        assert_eq!(out.restore(&mut pb), Some(Restored::NotSaved));
    }

    #[test]
    fn back_to_back_pastes_never_save_utters_own_text() {
        let mut pb = Fake::holding(vec![image()]);
        let mut out = Output::default();
        assert_eq!(out.paste(&mut pb, &keys(), "first"), Pasted::Typed);
        assert_eq!(out.paste(&mut pb, &keys(), "second"), Pasted::Typed);
        assert_eq!(pb.text(), Some(&b"second"[..]));
        assert_eq!(out.restore(&mut pb), Some(Restored::Restored));
        assert_eq!(pb.items, vec![image()], "the user's clipboard, not 'first'");
    }

    #[test]
    fn copy_only_restores_a_pending_paste_first_then_copies() {
        let mut pb = Fake::holding(vec![plain("mine")]);
        let mut out = Output::default();
        out.paste(&mut pb, &keys(), "first");
        out.copy(&mut pb, "second");
        assert_eq!(pb.text(), Some(&b"second"[..]));
        assert!(!pb.transient);
        assert!(!out.restore_pending());
    }

    #[test]
    fn clean_types_one_line_without_hidden_characters() {
        for (raw, typed) in [
            ("hello world", "hello world"),
            ("line one\nline two\r\nthree", "line one line two three"),
            ("a\tb\u{0B}c\u{0C}d", "a b c d"),
            ("para\u{2029}next\u{2028}x\u{85}y", "para next x y"),
            ("esc\u{1b}[31mred\u{7}", "esc[31mred"),
            ("rtl\u{202E}txt\u{200B}", "rtltxt"),
            ("  spaced   out \n", "spaced out"),
            ("\u{1F468}\u{200D}\u{1F469}", "\u{1F468}\u{200D}\u{1F469}"),
            ("", ""),
        ] {
            assert_eq!(clean(raw), typed, "{raw:?}");
        }
        assert_eq!(
            clean(&"a".repeat(MAX_CHARS + 50)).chars().count(),
            MAX_CHARS
        );
    }

    #[test]
    fn a_password_managers_concealed_clipboard_is_cleared_not_put_back() {
        let secret = Item(vec![
            ("public.utf8-plain-text".into(), b"hunter2".to_vec()),
            ("org.nspasteboard.ConcealedType".into(), vec![]),
        ]);
        let mut pb = Fake::holding(vec![secret]);
        let mut out = Output::default();
        assert_eq!(out.paste(&mut pb, &keys(), "hello"), Pasted::Typed);
        assert_eq!(out.restore(&mut pb), Some(Restored::Cleared));
        assert!(pb.cleared, "utter's text does not stay either");
        assert!(pb.items.is_empty(), "the password is not written back");
        assert!(
            !format!("{out:?}").contains("hunter2"),
            "and not kept in memory"
        );
    }

    #[test]
    fn a_concealed_clipboard_is_not_held_while_waiting() {
        let secret = Item(vec![
            ("public.utf8-plain-text".into(), b"hunter2".to_vec()),
            ("org.nspasteboard.ConcealedType".into(), vec![]),
        ]);
        let mut pb = Fake::holding(vec![secret]);
        let mut out = Output::default();
        out.paste(&mut pb, &keys(), "hello");
        assert_eq!(
            out.pending,
            Some((pb.count, After::Restore(Snapshot::Concealed)))
        );
    }

    #[test]
    fn debug_output_never_shows_clipboard_data() {
        let item = Item(vec![("public.utf8-plain-text".into(), b"secret".to_vec())]);
        let snap = Snapshot::Items {
            items: vec![item.clone()],
            skipped: 0,
        };
        // Bytes print as numbers: "sec" is 115, 101, 99.
        assert!(!format!("{item:?} {snap:?}").contains("115, 101, 99"));
        let mut pb = Fake::holding(vec![item]);
        let mut out = Output::default();
        out.paste(&mut pb, &keys(), "hello");
        assert!(!format!("{out:?}").contains("115, 101, 99"));
    }

    #[test]
    fn type_and_copy_leaves_the_text_as_a_normal_copy_and_never_reads_the_old_one() {
        let mut pb = Fake::holding(vec![plain("old secret")]);
        pb.unreadable = true; // reading it would be noticed: nothing is restored either way
        let mut out = Output::default();
        assert_eq!(out.paste_and_keep(&mut pb, &keys(), "hello"), Pasted::Typed);
        assert!(pb.transient, "typed like any dictation");
        assert_eq!(out.restore(&mut pb), Some(Restored::Kept));
        assert_eq!(pb.text(), Some(&b"hello"[..]));
        assert!(!pb.transient, "kept as a normal copy");
    }

    #[test]
    fn words_utters_own_window_was_asked_to_paste_stay_on_the_clipboard() {
        // Nobody says whether it did: its cursor may be in no text.
        let asks = Keys {
            press: Press::Asked,
            ..keys()
        };
        let mut pb = Fake::holding(vec![plain("old")]);
        let mut out = Output::default();
        assert_eq!(out.paste(&mut pb, &asks, "hello"), Pasted::Asked);
        assert!(pb.transient, "the window pastes only this");
        assert_eq!(out.restore(&mut pb), Some(Restored::Kept));
        assert_eq!(pb.text(), Some(&b"hello"[..]));
        assert!(!pb.transient);
        assert_eq!(out.paste_and_keep(&mut pb, &asks, "again"), Pasted::Asked);
        assert_eq!(out.restore(&mut pb), Some(Restored::Kept));
    }

    #[test]
    fn type_and_copy_leaves_a_newer_copy_alone() {
        let mut pb = Fake::holding(vec![plain("old")]);
        let mut out = Output::default();
        out.paste_and_keep(&mut pb, &keys(), "hello");
        pb.someone_copies("theirs");
        assert_eq!(out.restore(&mut pb), Some(Restored::ChangedSince));
        assert_eq!(pb.text(), Some(&b"theirs"[..]));
    }
}
