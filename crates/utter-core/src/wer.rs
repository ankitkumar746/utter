//! Word error counting, shared by the self-test and the golden set.
//!
//! Text is normalised to words before comparing: lower case, curly apostrophes made
//! straight, an apostrophe kept only inside a word ("don't"), `.` and `:` kept only
//! between digits ("4:15", "3.5"), a `,` between digits dropped ("1,249" is "1249"),
//! and everything else (hyphens, slashes, other punctuation) splits words.
//!
//! A reference may offer alternatives for a stretch of words, written
//! `{4:15|four fifteen}`: the one closest to what the model wrote is used. Its first
//! alternative is the one counted as the reference's length.

use std::fmt;

/// Errors (substitutions, deletions and insertions) against the reference's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Score {
    pub errors: usize,
    pub words: usize,
}

impl Score {
    /// Errors over reference words; with no reference words, the words produced.
    pub fn rate(&self) -> f64 {
        self.errors as f64 / self.words.max(1) as f64
    }
}

/// A reference text, parsed into words and groups of alternatives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    slots: Vec<Slot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    Word(String),
    Choice(Vec<Vec<String>>),
}

/// A reference that cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceError(pub String);

impl fmt::Display for ReferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReferenceError {}

/// The words of `text`, normalised as the module describes.
pub fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{02bc}' => '\'',
            c => c,
        })
        .collect();
    let mut out = Vec::new();
    let mut word = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(i + 1).copied();
        let between = |test: fn(char) -> bool| prev.is_some_and(test) && next.is_some_and(test);
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        } else if (c == '\'' && between(char::is_alphanumeric))
            || ((c == '.' || c == ':') && between(|c| c.is_ascii_digit()))
        {
            word.push(c);
        } else if c == ',' && between(|c| c.is_ascii_digit()) {
            // A thousands separator: "1,249" is "1249".
        } else if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

impl Reference {
    /// Parses a reference, with `{a|b}` groups of alternatives.
    pub fn parse(text: &str) -> Result<Reference, ReferenceError> {
        let mut slots = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let (before, after) = rest.split_at(open);
            if before.contains('}') {
                return Err(ReferenceError(format!("a `}}` without `{{` in {text:?}")));
            }
            slots.extend(words(before).into_iter().map(Slot::Word));
            let close = after
                .find('}')
                .ok_or_else(|| ReferenceError(format!("a `{{` without `}}` in {text:?}")))?;
            let inner = &after[1..close];
            if inner.contains('{') {
                return Err(ReferenceError(format!("nested `{{` in {text:?}")));
            }
            let choices: Vec<Vec<String>> = inner.split('|').map(words).collect();
            if choices.len() < 2 {
                return Err(ReferenceError(format!(
                    "`{{{inner}}}` needs at least two alternatives, split by `|`"
                )));
            }
            slots.push(Slot::Choice(choices));
            rest = &after[close + 1..];
        }
        if rest.contains('}') {
            return Err(ReferenceError(format!("a `}}` without `{{` in {text:?}")));
        }
        slots.extend(words(rest).into_iter().map(Slot::Word));
        Ok(Reference { slots })
    }

    /// The reference's length in words (a group counts its first alternative).
    pub fn len(&self) -> usize {
        self.slots
            .iter()
            .map(|s| match s {
                Slot::Word(_) => 1,
                Slot::Choice(c) => c[0].len(),
            })
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Scores what the model wrote against this reference.
    pub fn score(&self, hyp: &str) -> Score {
        let h = words(hyp);
        let mut row: Vec<usize> = (0..=h.len()).collect();
        for slot in &self.slots {
            row = match slot {
                Slot::Word(w) => step(&row, w, &h),
                Slot::Choice(choices) => choices
                    .iter()
                    .map(|choice| choice.iter().fold(row.clone(), |r, w| step(&r, w, &h)))
                    .reduce(|a, b| a.iter().zip(&b).map(|(x, y)| *x.min(y)).collect())
                    .unwrap_or_else(|| row.clone()),
            };
        }
        Score {
            errors: row[h.len()],
            words: self.len(),
        }
    }
}

/// One reference word through the edit-distance table: `row[j]` is the cost of matching
/// the reference so far with the first `j` hypothesis words.
fn step(row: &[usize], word: &str, h: &[String]) -> Vec<usize> {
    let mut next = vec![row[0] + 1; row.len()];
    for (j, hw) in h.iter().enumerate() {
        let sub = row[j] + usize::from(word != hw);
        next[j + 1] = sub.min(row[j + 1] + 1).min(next[j] + 1);
    }
    next
}

/// Whether the words of `term` appear, in order and together, in `hyp`.
pub fn contains_term(hyp: &str, term: &str) -> bool {
    let (h, t) = (words(hyp), words(term));
    !t.is_empty() && h.windows(t.len()).any(|w| w == t.as_slice())
}

/// Word error rate of plain `reference` text against `hyp` (no alternatives).
pub fn wer(reference: &str, hyp: &str) -> f64 {
    Reference {
        slots: words(reference).into_iter().map(Slot::Word).collect(),
    }
    .score(hyp)
    .rate()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_normalised() {
        let cases: &[(&str, &[&str])] = &[
            ("A, b. C!", &["a", "b", "c"]),
            ("Quilter's", &["quilter's"]),
            ("Quilter\u{2019}s", &["quilter's"]),
            ("'quoted'", &["quoted"]),
            ("twenty-five", &["twenty", "five"]),
            ("argo-cd", &["argo", "cd"]),
            ("/etc/hosts", &["etc", "hosts"]),
            ("at 4:15 pm.", &["at", "4:15", "pm"]),
            ("$1,249.50", &["1249.50"]),
            ("3.5 GB", &["3.5", "gb"]),
            ("end. Start", &["end", "start"]),
            ("one,two", &["one", "two"]),
            ("k8s", &["k8s"]),
            ("555-0192", &["555", "0192"]),
            ("", &[]),
            ("  ... ", &[]),
        ];
        for (text, want) in cases {
            assert_eq!(words(text), *want, "{text:?}");
        }
    }

    #[test]
    fn wer_counts_edits_and_ignores_case_and_punctuation() {
        assert!(wer("a b c", "A, b. C!") < f64::EPSILON);
        assert!((wer("a b c d", "a x c") - 0.5).abs() < f64::EPSILON);
        assert!((wer("a b", "") - 1.0).abs() < f64::EPSILON);
        assert!(wer("quilter's", "Quilter's") < f64::EPSILON);
    }

    fn score(reference: &str, hyp: &str) -> (usize, usize) {
        let s = Reference::parse(reference).expect("parse").score(hyp);
        (s.errors, s.words)
    }

    #[test]
    fn alternatives_pick_the_closest() {
        let r = "meet at {4:15|four fifteen} today";
        assert_eq!(score(r, "Meet at 4:15 today."), (0, 4));
        assert_eq!(score(r, "meet at four fifteen today"), (0, 4));
        assert_eq!(score(r, "meet at four fifty today"), (1, 4));
        assert_eq!(score(r, "meet at today"), (1, 4), "4:15 counts as one word");
        assert_eq!(
            score("{k8s|kates|k eight s} cluster", "Kates cluster"),
            (0, 2)
        );
        assert_eq!(score("{argocd|argo cd}", "Argo CD"), (0, 1));
    }

    #[test]
    fn silence_scores_the_words_produced() {
        assert_eq!(score("", ""), (0, 0));
        assert_eq!(score("", "thank you"), (2, 0));
        assert!(
            (Score {
                errors: 2,
                words: 0
            }
            .rate()
                - 2.0)
                .abs()
                < f64::EPSILON
        );
    }

    #[test]
    fn bad_references_are_refused() {
        for bad in ["a {b", "a b}", "{a}", "{a|{b|c}}", "} {a|b}"] {
            assert!(Reference::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn terms_are_found_as_whole_word_runs() {
        assert!(contains_term("Run kubectl get pods.", "kubectl"));
        assert!(contains_term("sync with Argo CD now", "argo cd"));
        assert!(!contains_term("sync with argo now", "argo cd"));
        assert!(!contains_term("istios", "istio"));
        assert!(!contains_term("anything", ""));
    }
}
