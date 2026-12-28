//! The user's own word list (`~/.utter/words.toml`): what utter hears and what it types
//! instead, such as `"cube control" = "kubectl"`.
//!
//! The rules, all exact so that utter only ever changes what was listed:
//! - Whole words; capitals do not matter in what is heard; what is typed is as listed.
//! - Between two words any spaces or one hyphen. Other punctuation must match itself.
//! - Where several entries fit, the longest wins. One pass: a result is never changed again.
//! - Chinese and Japanese are written without spaces, so there an entry fits anywhere.
//!
//! The words are the user's own: no error, `Debug` or log line here shows them.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;

use crate::text::is_format_char;

/// The most entries.
pub const MAX_ENTRIES: usize = 500;
/// The longest left side, in characters.
pub const MAX_HEARD: usize = 64;
/// The longest right side, in characters.
pub const MAX_TYPED: usize = 200;
/// The largest file read.
const MAX_BYTES: u64 = 1 << 20;

/// One pair.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// What utter hears.
    pub heard: String,
    /// What it types instead.
    pub typed: String,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Entry([redacted])")
    }
}

/// A checked word list. The default is empty and changes nothing.
#[derive(Clone, Default)]
pub struct Words {
    entries: Vec<Entry>,
    /// Each entry's left side, by its first piece, the longest first.
    index: HashMap<String, Vec<(Vec<Piece>, usize)>>,
}

impl std::fmt::Debug for Words {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Words([{} entries])", self.entries.len())
    }
}

impl PartialEq for Words {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

/// What is wrong with a list or an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Not valid TOML.
    Syntax,
    /// A right side that is not text in quotes, or a dot in an unquoted left side.
    NotText,
    /// Nothing to hear: empty, or without a letter or digit.
    NothingHeard,
    /// A left side over [`MAX_HEARD`].
    HeardTooLong,
    /// An empty right side.
    NothingTyped,
    /// A right side over [`MAX_TYPED`].
    TypedTooLong,
    /// A line break, a control character or an invisible one.
    BadCharacter,
    /// The same words twice.
    Twice,
    /// More than [`MAX_ENTRIES`].
    TooMany,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Syntax => {
                f.write_str("each line must look like \"what utter hears\" = \"what to type\"")
            }
            Problem::NotText => f.write_str("both sides must be in quotes"),
            Problem::NothingHeard => {
                f.write_str("what utter hears needs at least one letter or digit")
            }
            Problem::HeardTooLong => write!(
                f,
                "what utter hears can have {MAX_HEARD} characters at most"
            ),
            Problem::NothingTyped => f.write_str("what to type is empty"),
            Problem::TypedTooLong => {
                write!(f, "what to type can have {MAX_TYPED} characters at most")
            }
            Problem::BadCharacter => {
                f.write_str("line breaks and invisible characters are not allowed")
            }
            Problem::Twice => f.write_str("the same words are on the list twice"),
            Problem::TooMany => write!(f, "the list can have {MAX_ENTRIES} entries at most"),
        }
    }
}

/// Why the list could not be read or changed.
#[derive(Debug, thiserror::Error)]
pub enum WordsError {
    /// Something in the list is wrong, on this line when known.
    #[error("{}{problem}", .line.map(|l| format!("line {l}: ")).unwrap_or_default())]
    Bad {
        /// Counting from 1.
        line: Option<usize>,
        /// What.
        problem: Problem,
    },
    /// The file is laid out in a way that cannot be edited safely.
    #[error("the file is laid out in a way utter cannot edit safely; change it by hand")]
    Layout,
    /// Reading or writing failed.
    #[error("{0}")]
    Io(#[from] io::Error),
}

impl From<Problem> for WordsError {
    fn from(problem: Problem) -> Self {
        WordsError::Bad {
            line: None,
            problem,
        }
    }
}

/// A word, or one character that stands alone (punctuation, Chinese, Japanese), with
/// whether a gap (spaces or one hyphen) comes before it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Piece {
    /// Lower-case.
    text: String,
    gap: bool,
}

/// `text` in pieces, each with its place.
fn pieces(text: &str) -> Vec<(Piece, std::ops::Range<usize>)> {
    let mut out: Vec<(Piece, std::ops::Range<usize>)> = Vec::new();
    let mut chars = text.char_indices().peekable();
    let mut gap = false;
    while let Some((at, c)) = chars.next() {
        if is_gap(c) {
            gap = true;
            continue;
        }
        let mut piece = String::new();
        let mut end = at + c.len_utf8();
        if is_word(c) {
            piece.extend(lower(c));
            let mut last = c;
            while let Some(&(i, c)) = chars.peek() {
                let next = text.get(i + c.len_utf8()..).and_then(|t| t.chars().next());
                if is_word(c) {
                    piece.extend(lower(c));
                } else if joins(last, c, next) {
                    piece.push(if c == '\u{2019}' { '\'' } else { c });
                } else {
                    break;
                }
                last = c;
                end = i + c.len_utf8();
                chars.next();
            }
        } else {
            let next = chars.peek().map(|&(_, c)| c);
            let after_word = !gap
                && out.last().is_some_and(|(p, _)| {
                    let first = p.text.chars().next();
                    first.is_some_and(|c| stands(c) || is_word(c))
                });
            if is_hyphen(c) && after_word && next.is_some_and(|c| is_word(c) || stands(c)) {
                gap = true;
                continue;
            }
            piece.push(c);
        }
        out.push((Piece { text: piece, gap }, at..end));
        gap = false;
    }
    out
}

/// A space of any width; not a line break, which ends what belongs together.
fn is_gap(c: char) -> bool {
    c == '\t' || (c.is_whitespace() && !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
}

fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{2010}' | '\u{2011}')
}

/// Part of a word: letters, digits, `_`, and the marks written onto letters.
fn is_word(c: char) -> bool {
    !stands(c) && (c.is_alphanumeric() || c == '_' || is_mark(c))
}

/// An apostrophe inside a word, or the point or comma inside a number.
fn joins(before: char, c: char, after: Option<char>) -> bool {
    match c {
        '\'' | '\u{2019}' => after.is_some_and(is_word),
        '.' | ',' => before.is_ascii_digit() && after.is_some_and(|c| c.is_ascii_digit()),
        _ => false,
    }
}

/// Chinese and Japanese characters: no spaces between words, so each stands alone.
fn stands(c: char) -> bool {
    matches!(
        c as u32,
        0x3005..=0x3007
            | 0x3040..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x3FFFF
    )
}

/// Marks that Rust does not count as letters: accents written separately, and the signs
/// that join or change letters in the scripts of India and South-East Asia.
fn is_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300
            ..=0x036F
                | 0x093C
                | 0x094D
                | 0x09BC
                | 0x09CD
                | 0x0A3C
                | 0x0A4D
                | 0x0ABC
                | 0x0ACD
                | 0x0B3C
                | 0x0B4D
                | 0x0BCD
                | 0x0C3C
                | 0x0C4D
                | 0x0CBC
                | 0x0CCD
                | 0x0D4D
                | 0x0DCA
                | 0x0E47..=0x0E4E
                | 0x0EC8..=0x0ECE
                | 0x1037
                | 0x1039..=0x103A
                | 0x17C9..=0x17D3
                | 0x17DD
                | 0x200D
    )
}

/// Lower-case, with both Greek forms of a small sigma as one.
fn lower(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase().map(|c| if c == 'ς' { 'σ' } else { c })
}

/// The pair without the spaces around it, if it may be listed.
fn checked(heard: &str, typed: &str) -> Result<Entry, Problem> {
    let (heard, typed) = (heard.trim(), typed.trim());
    let bad = |c: char| c.is_control() || is_format_char(c) || matches!(c, '\u{2028}' | '\u{2029}');
    if heard.contains(bad) || typed.contains(bad) {
        return Err(Problem::BadCharacter);
    }
    if !heard.contains(char::is_alphanumeric) {
        return Err(Problem::NothingHeard);
    }
    if heard.chars().count() > MAX_HEARD {
        return Err(Problem::HeardTooLong);
    }
    if typed.is_empty() {
        return Err(Problem::NothingTyped);
    }
    if typed.chars().count() > MAX_TYPED {
        return Err(Problem::TypedTooLong);
    }
    Ok(Entry {
        heard: heard.to_owned(),
        typed: typed.to_owned(),
    })
}

/// What makes two left sides the same.
fn key(heard: &str) -> Vec<Piece> {
    pieces(heard.trim()).into_iter().map(|(p, _)| p).collect()
}

impl Words {
    /// A list of these pairs, checked.
    pub fn new(pairs: impl IntoIterator<Item = (String, String)>) -> Result<Words, Problem> {
        let mut words = Words::default();
        for (heard, typed) in pairs {
            words.push(&heard, &typed)?;
        }
        words.sort();
        Ok(words)
    }

    fn push(&mut self, heard: &str, typed: &str) -> Result<(), Problem> {
        let entry = checked(heard, typed)?;
        if self.entries.len() == MAX_ENTRIES {
            return Err(Problem::TooMany);
        }
        let key = key(&entry.heard);
        let first = key.first().ok_or(Problem::NothingHeard)?.text.clone();
        let same = self.index.entry(first).or_default();
        if same.iter().any(|(k, _)| *k == key) {
            return Err(Problem::Twice);
        }
        same.push((key, self.entries.len()));
        self.entries.push(entry);
        Ok(())
    }

    /// The longest first (where one is the start of another, it is the shorter one).
    fn sort(&mut self) {
        for same in self.index.values_mut() {
            same.sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
        }
    }

    /// The entries, in the file's order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entry with the same left side as `heard`, whatever its capitals and spaces.
    pub fn find(&self, heard: &str) -> Option<&Entry> {
        let key = key(heard);
        let same = self.index.get(&key.first()?.text)?;
        let (_, at) = same.iter().find(|(k, _)| *k == key)?;
        self.entries.get(*at)
    }

    /// `text` with every listed word replaced.
    pub fn apply(&self, text: &str) -> String {
        if self.entries.is_empty() {
            return text.to_owned();
        }
        let found = pieces(text);
        let mut out = String::with_capacity(text.len());
        let mut done = 0;
        let mut rest = found.as_slice();
        while let Some((first, place)) = rest.first() {
            let hit = self.index.get(&first.text).and_then(|same| {
                same.iter().find(|(key, _)| {
                    rest.get(1..key.len())
                        .is_some_and(|more| more.iter().map(|(p, _)| p).eq(key.iter().skip(1)))
                })
            });
            let step = match hit {
                Some((key, at)) => {
                    let end = rest.get(key.len() - 1).map_or(place.end, |(_, p)| p.end);
                    out.push_str(text.get(done..place.start).unwrap_or_default());
                    out.push_str(self.entries.get(*at).map_or("", |e| &e.typed));
                    done = end;
                    key.len()
                }
                None => 1,
            };
            rest = rest.get(step..).unwrap_or_default();
        }
        out.push_str(text.get(done..).unwrap_or_default());
        out
    }
}

/// A pair as written, with where its right side is in the text.
type Written = (String, toml::Spanned<toml::Value>);

/// The pairs in the order they are written, not checked yet.
fn written(text: &str) -> Result<Vec<Written>, WordsError> {
    let table: BTreeMap<String, toml::Spanned<toml::Value>> =
        toml::from_str(text).map_err(|e| WordsError::Bad {
            line: e.span().map(|s| line_at(text, s.start)),
            problem: if e.message().contains("duplicate key") {
                Problem::Twice
            } else {
                Problem::Syntax
            },
        })?;
    let mut pairs: Vec<Written> = table.into_iter().collect();
    pairs.sort_by_key(|(_, v)| v.span().start);
    Ok(pairs)
}

/// The line `at` is on, counting from 1.
fn line_at(text: &str, at: usize) -> usize {
    1 + text.bytes().take(at).filter(|b| *b == b'\n').count()
}

/// Parses a list.
pub fn parse(text: &str) -> Result<Words, WordsError> {
    let mut words = Words::default();
    for (heard, typed) in written(text)? {
        typed
            .get_ref()
            .as_str()
            .ok_or(Problem::NotText)
            .and_then(|typed| words.push(&heard, typed))
            .map_err(|problem| WordsError::Bad {
                line: Some(line_at(text, typed.span().start)),
                problem,
            })?;
    }
    words.sort();
    Ok(words)
}

/// The file's text: links are not followed, the size is capped, a missing file is empty.
fn read(path: &Path) -> io::Result<String> {
    let not_text = || {
        let why = "it is not a text file of at most 1 MB";
        io::Error::new(io::ErrorKind::InvalidData, why)
    };
    match crate::statefile::read_capped(path, MAX_BYTES) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(|_| not_text())?;
            Ok(match text.strip_prefix('\u{feff}') {
                Some(rest) => rest.to_owned(),
                None => text,
            })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(not_text()),
        Err(e) if rustix::io::Errno::from_io_error(&e) == Some(rustix::io::Errno::LOOP) => {
            let why = "it is a link to another file, which utter does not follow";
            Err(io::Error::new(e.kind(), why))
        }
        Err(e) => Err(e),
    }
}

/// Reads the list at `path`; a missing file is an empty list.
pub fn load(path: &Path) -> Result<Words, WordsError> {
    parse(&read(path)?)
}

/// `s` as a TOML string (control characters are refused before).
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The line that holds the entry with this left side, alone and whole, and what follows
/// its right side there (a comment).
fn line_of<'a>(lines: &[&'a str], key: &[Piece]) -> Option<(usize, &'a str)> {
    lines.iter().enumerate().find_map(|(n, line)| {
        let one = written(line).ok()?;
        let [(heard, typed)] = one.as_slice() else {
            return None;
        };
        (self::key(heard) == key).then(|| (n, line.get(typed.span().end..).unwrap_or("")))
    })
}

/// The lines as a file again, if they hold exactly `expected`.
fn joined(text: &str, lines: &[&str], expected: &[Entry]) -> Result<String, WordsError> {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = lines.join(eol);
    if !out.is_empty() {
        out.push_str(eol);
    }
    match parse(&out) {
        Ok(w) if w.entries == expected => Ok(out),
        _ => Err(WordsError::Layout),
    }
}

/// `text` with the pair added, or replaced if its left side is listed; and whether it was.
fn with_entry(text: &str, heard: &str, typed: &str) -> Result<(String, bool), WordsError> {
    let entry = checked(heard, typed)?;
    let words = parse(text)?;
    let key = key(&entry.heard);
    let mut lines: Vec<&str> = text.lines().collect();
    let mut expected = words.entries.clone();
    let mut line = format!("{} = {}", quoted(&entry.heard), quoted(&entry.typed));
    let place = expected.iter().position(|e| self::key(&e.heard) == key);
    match place {
        Some(at) => {
            let (n, after) = line_of(&lines, &key).ok_or(WordsError::Layout)?;
            line.push_str(after);
            expected[at] = entry;
            lines[n] = &line;
        }
        None if expected.len() == MAX_ENTRIES => return Err(Problem::TooMany.into()),
        None => {
            expected.push(entry);
            lines.push(&line);
        }
    }
    Ok((joined(text, &lines, &expected)?, place.is_some()))
}

/// `text` without the entry for `heard`; `None` if it is not listed.
fn without_entry(text: &str, heard: &str) -> Result<Option<String>, WordsError> {
    let words = parse(text)?;
    let key = key(heard);
    let mut expected = words.entries.clone();
    let Some(at) = expected.iter().position(|e| self::key(&e.heard) == key) else {
        return Ok(None);
    };
    expected.remove(at);
    let mut lines: Vec<&str> = text.lines().collect();
    let (n, _) = line_of(&lines, &key).ok_or(WordsError::Layout)?;
    lines.remove(n);
    joined(text, &lines, &expected).map(Some)
}

/// Adds a pair to the list at `path`, or replaces the one with the same left side
/// (`true`). One writer at a time; the daemon picks the change up by itself.
pub fn add(path: &Path, heard: &str, typed: &str) -> Result<bool, WordsError> {
    let _one = crate::statefile::lock_beside(path)?;
    let (text, replaced) = with_entry(&read(path)?, heard, typed)?;
    crate::statefile::write_atomic(path, text.as_bytes())?;
    Ok(replaced)
}

/// Removes the entry for `heard`; `false` if it is not listed.
pub fn remove(path: &Path, heard: &str) -> Result<bool, WordsError> {
    let _one = crate::statefile::lock_beside(path)?;
    match without_entry(&read(path)?, heard)? {
        Some(text) => crate::statefile::write_atomic(path, text.as_bytes())?,
        None => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn list(pairs: &[(&str, &str)]) -> Words {
        Words::new(
            pairs
                .iter()
                .map(|(h, t)| ((*h).to_owned(), (*t).to_owned())),
        )
        .expect("valid")
    }

    #[test]
    fn replaces_whole_words_and_keeps_everything_around_them() {
        let w = list(&[
            ("cube control", "kubectl"),
            ("get", "git"),
            ("engine x", "nginx"),
            ("3", "three"),
        ]);
        for (text, want) in [
            ("Cube control is slow.", "kubectl is slow."),
            (
                "open cube   control, then ENGINE X!",
                "open kubectl, then nginx!",
            ),
            (
                "the cube-control and cube\u{a0}control",
                "the kubectl and kubectl",
            ),
            ("cube, control", "cube, control"),
            ("cube - control", "cube - control"),
            ("cubecontrol", "cubecontrol"),
            ("cube\ncontrol", "cube\ncontrol"),
            (
                "getting forget get_x get's (get)",
                "getting forget get_x get's (git)",
            ),
            ("engine x2, engine xs", "engine x2, engine xs"),
            ("", ""),
            ("  get  ", "  git  "),
            ("3.5 and 3, 3.", "3.5 and three, three."),
        ] {
            assert_eq!(w.apply(text), want, "{text:?}");
        }
        assert_eq!(Words::default().apply("as it is"), "as it is");
    }

    #[test]
    fn the_longest_entry_wins_and_a_result_is_not_changed_again() {
        let w = list(&[
            ("cube", "Kube"),
            ("cube control", "kubectl"),
            ("cube control get", "kubectl get"),
            ("kubectl", "WRONG"),
            ("a", "b"),
            ("b", "a"),
        ]);
        assert_eq!(
            w.apply("cube control get, cube control, cube"),
            "kubectl get, kubectl, Kube"
        );
        assert_eq!(w.apply("a b a"), "b a b");
        // A longer entry that does not fit leaves the shorter one its chance.
        assert_eq!(w.apply("cube controls"), "Kube controls");
    }

    #[test]
    fn a_hyphen_and_a_space_are_the_same_also_after_a_number() {
        let w = list(&[("3.5 inch", "3.5\""), ("let's go", "go"), ("a, b", "c")]);
        assert_eq!(w.apply("a 3.5-inch disk"), "a 3.5\" disk");
        assert_eq!(w.apply("let's-go"), "go");
        assert_eq!(w.apply("a,-b"), "a,-b");
    }

    #[test]
    fn a_file_that_cannot_be_read_says_why() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("words.toml");
        let why = || load(&path).expect_err("refused").to_string();
        std::fs::write(&path, b"a = \"\xff\"").expect("write");
        assert_eq!(why(), "it is not a text file of at most 1 MB");
        std::fs::write(&path, " ".repeat(MAX_BYTES as usize + 1)).expect("write");
        assert_eq!(why(), "it is not a text file of at most 1 MB");
        std::fs::remove_file(&path).expect("remove");
        std::os::unix::fs::symlink(dir.path().join("other"), &path).expect("link");
        assert_eq!(
            why(),
            "it is a link to another file, which utter does not follow"
        );
    }

    #[test]
    fn both_apostrophes_and_punctuation_inside_an_entry_match() {
        let w = list(&[
            ("let's encrypt", "Let's Encrypt"),
            ("node.js", "Node.js"),
            ("c++", "C++"),
            ("dot net", ".NET"),
        ]);
        assert_eq!(w.apply("use let’s encrypt"), "use Let's Encrypt");
        assert_eq!(w.apply("NODE.JS, node. js"), "Node.js, node. js");
        assert_eq!(w.apply("in c++."), "in C++.");
        assert_eq!(w.apply("on Dot Net"), "on .NET");
    }

    #[test]
    fn other_languages() {
        let w = list(&[
            ("库伯", "Kubernetes"),
            ("ドッカー", "Docker"),
            ("straße", "Strasse"),
            ("हिन्दी", "Hindi"),
            ("ÉCOLE", "école"),
            ("ไม", "x"),
        ]);
        assert_eq!(w.apply("ไม่ ไม"), "ไม่ x", "a tone mark is part of the word");
        assert_eq!(w.apply("我用库伯做事"), "我用Kubernetes做事");
        assert_eq!(w.apply("ドッカーを使う"), "Dockerを使う");
        assert_eq!(w.apply("Die Straße, École"), "Die Strasse, école");
        // The sign that joins two letters is part of the word.
        assert_eq!(w.apply("हिन्दी में"), "Hindi में");
        assert_eq!(
            list(&[("हिन", "x")]).apply("हिन्दी"),
            "हिन्दी",
            "not inside a word"
        );
    }

    #[test]
    fn reads_the_file_and_names_the_line_of_a_mistake() {
        let w = parse("# mine\n\"cube control\" = \"kubectl\"\nnginx = 'NGINX'\n").expect("valid");
        assert_eq!(w.entries().len(), 2);
        assert_eq!(w.entries()[0].typed, "kubectl");
        assert_eq!(parse("").expect("empty"), Words::default());
        let long = format!("\"{}\" = \"x\"", "a".repeat(MAX_HEARD + 1));
        let wide = format!("a = \"{}\"", "x".repeat(MAX_TYPED + 1));
        for (text, line, problem) in [
            ("ok = \"x\"\nbroken", Some(2), Problem::Syntax),
            ("ok = \"x\"\na = 3", Some(2), Problem::NotText),
            ("node.js = \"Node.js\"", Some(1), Problem::NotText),
            ("a = \"\"", Some(1), Problem::NothingTyped),
            ("a = \"  \"", Some(1), Problem::NothingTyped),
            ("\"...\" = \"x\"", Some(1), Problem::NothingHeard),
            ("\"\" = \"x\"", Some(1), Problem::NothingHeard),
            (long.as_str(), Some(1), Problem::HeardTooLong),
            (wide.as_str(), Some(1), Problem::TypedTooLong),
            ("ok = \"x\"\na = \"x\\ny\"", Some(2), Problem::BadCharacter),
            ("a = \"x\\ry\"", Some(1), Problem::BadCharacter),
            ("a = \"x\\u2028y\"", Some(1), Problem::BadCharacter),
            ("a = \"x\\u202Ey\"", Some(1), Problem::BadCharacter),
            ("\"a\\tb\" = \"x\"", Some(1), Problem::BadCharacter),
            (
                "\"Cube control\" = \"x\"\n\"cube-CONTROL\" = \"y\"",
                Some(2),
                Problem::Twice,
            ),
            ("a = \"x\"\na = \"y\"", Some(2), Problem::Twice),
        ] {
            match parse(text) {
                Err(WordsError::Bad {
                    line: l,
                    problem: p,
                }) => assert_eq!((l, p), (line, problem), "{text:?}"),
                other => panic!("{text:?}: {other:?}"),
            }
        }
        let full: String = (0..=MAX_ENTRIES)
            .map(|i| format!("w{i} = \"x\"\n"))
            .collect();
        assert!(matches!(
            parse(&full),
            Err(WordsError::Bad {
                problem: Problem::TooMany,
                ..
            })
        ));
    }

    #[test]
    fn nothing_printed_shows_the_words() {
        let w = list(&[("secret name", "hidden")]);
        assert_eq!(format!("{w:?}"), "Words([1 entries])");
        assert_eq!(format!("{:?}", w.entries()[0]), "Entry([redacted])");
        let e = parse("secret = \"hid\\nden\"").expect_err("bad");
        for shown in [format!("{e}"), format!("{e:?}")] {
            assert!(
                !shown.contains("secret") && !shown.contains("hid"),
                "{shown}"
            );
        }
        assert_eq!(
            e.to_string(),
            "line 1: line breaks and invisible characters are not allowed"
        );
    }

    #[test]
    fn adds_replaces_and_removes_and_leaves_the_rest_of_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("words.toml");
        assert!(!remove(&path, "a").expect("no file"));
        assert!(!path.exists());
        assert!(!add(&path, " cube control ", " kubectl ").expect("added"));
        assert_eq!(
            std::fs::read_to_string(&path).expect("file"),
            "\"cube control\" = \"kubectl\"\n"
        );
        std::fs::write(
            &path,
            "# names\n'Engine X' = 'nginx' # web\n\ncube = \"Kube\"",
        )
        .expect("write");
        assert!(!add(&path, "quote \"q\"", "back\\slash").expect("added"));
        assert!(add(&path, "engine-x", "NGINX").expect("replaced"));
        let text = std::fs::read_to_string(&path).expect("file");
        assert_eq!(
            text,
            "# names\n\"engine-x\" = \"NGINX\" # web\n\ncube = \"Kube\"\n\"quote \\\"q\\\"\" = \"back\\\\slash\"\n"
        );
        assert_eq!(load(&path).expect("valid").apply("engine x"), "NGINX");
        assert!(remove(&path, "ENGINE X").expect("removed"));
        assert!(!remove(&path, "engine x").expect("gone already"));
        assert_eq!(
            std::fs::read_to_string(&path).expect("file"),
            "# names\n\ncube = \"Kube\"\n\"quote \\\"q\\\"\" = \"back\\\\slash\"\n"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_file_with_a_mistake_or_an_odd_layout_is_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("words.toml");
        for text in ["broken", "a = \"\"\"x\ny\"\"\""] {
            std::fs::write(&path, text).expect("write");
            assert!(add(&path, "b", "c").is_err(), "{text:?}");
            assert_eq!(std::fs::read_to_string(&path).expect("file"), text);
        }
        // An entry over several lines is valid but not edited.
        std::fs::write(&path, "a = \"\"\"\\\n  x\"\"\"\n").expect("write");
        assert!(matches!(add(&path, "a", "c"), Err(WordsError::Layout)));
        assert!(matches!(remove(&path, "a"), Err(WordsError::Layout)));
        assert!(add(&path, "", "c").is_err() && add(&path, "b", "x\ny").is_err());
        std::fs::remove_file(&path).expect("remove");
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &path).expect("link");
        assert!(load(&path).is_err(), "a link is not followed");
    }

    proptest! {
        #[test]
        fn any_text_and_any_list(
            text in "[a-cA-C '’.,\\-\\n\u{4e00}\u{30c9}é\u{94d}]{0,60}|\\PC{0,40}",
            pairs in proptest::collection::vec(("[a-c \\-.'\u{4e00}]{1,6}", "[x-z ]{1,4}"), 0..6),
        ) {
            // Never a panic, and without a list nothing changes.
            prop_assert_eq!(Words::default().apply(&text), text.clone());
            if let Ok(w) = Words::new(pairs) {
                let out = w.apply(&text);
                if w.entries().is_empty() {
                    prop_assert_eq!(&out, &text);
                }
                // Nothing but what is listed goes in.
                prop_assert!(!out.contains('\n') || text.contains('\n'));
                for e in w.entries() {
                    prop_assert_eq!(w.apply(&e.heard), e.typed.clone());
                }
            }
        }

        #[test]
        fn what_is_added_can_be_read_back(heard in "\\PC{1,20}", typed in "\\PC{1,20}", more in "\\PC{1,20}") {
            let start = "# mine\nfirst = \"1\"\n";
            if checked(&heard, &more).is_ok()
                && let Ok((one, _)) = with_entry(start, &heard, &typed)
            {
                let w = parse(&one).expect("still valid");
                prop_assert_eq!(w.apply(heard.trim()), typed.trim());
                let (two, replaced) = with_entry(&one, &heard, &more).expect("again");
                prop_assert!(replaced);
                prop_assert_eq!(parse(&two).expect("valid").entries().len(), w.entries().len());
                let back = without_entry(&two, &heard).expect("removed").expect("listed");
                prop_assert!(parse(&back).is_ok());
            }
        }
    }
}
