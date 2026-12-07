//! Clips, baselines and verdicts: everything in the golden run that needs no daemon.
//!
//! Privacy: a private clip's reference and the text the model wrote for it are never put
//! in a report line or an error message, only in files inside the private folder.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use utter_core::wer::Reference;

/// More than this many points worse (and at least two more words) fails a clip.
pub const WORSE_POINTS: usize = 5;
/// A public speech clip with more errors than this share fails even with no change.
pub const PUBLIC_CEILING: f64 = 0.10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Set {
    Public,
    Private,
}

/// One clip to run.
#[derive(Debug, Clone)]
pub struct Clip {
    pub name: String,
    pub set: Set,
    pub audio: Vec<u8>,
    pub reference: Reference,
    /// SHA-256 of the reference text as written, so an edit is noticed.
    pub ref_hash: String,
    /// Words that must appear in the output; also sent as hints.
    pub terms: Vec<String>,
    /// Generated digital silence: utter must find no speech at all.
    pub expect_no_speech: bool,
}

/// What one clip gave.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub name: String,
    pub set: Set,
    pub words: usize,
    pub errors: usize,
    pub terms: usize,
    pub terms_hit: usize,
    pub ms: u64,
    pub audio_ms: u64,
    /// Speech left after trimming; `None` when utter did not trim (no silence detector).
    pub speech_ms: Option<u64>,
    /// The worker's peak memory since it started (not this clip's alone).
    pub peak_mb: Option<u64>,
    pub hints_used: bool,
    /// Why the clip could not run (an HTTP status and code, never text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    pub ref_hash: String,
    pub audio_hash: String,
    /// What the model wrote. Kept out of every report line.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

impl Outcome {
    pub fn rate(&self) -> f64 {
        self.errors as f64 / self.words.max(1) as f64
    }

    /// The outcome without the model's text, for a baseline.
    pub fn without_text(&self) -> Outcome {
        Outcome {
            text: String::new(),
            ..self.clone()
        }
    }
}

/// The accepted results one run is compared with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    pub model: String,
    pub utter_build: String,
    pub clips: BTreeMap<String, Outcome>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Same,
    /// Fewer errors than the baseline: it can be tightened with `golden-accept`.
    Better,
    /// A private clip with no baseline yet.
    New,
    /// A public clip with no baseline.
    NoBaseline,
    /// The reference text or the audio differs from the baseline's.
    Changed,
    /// More errors than the baseline, within the tolerance.
    SlightlyWorse,
    Worse,
    OverCeiling,
    /// The clip could not be sent or utter refused it.
    NotRun,
    /// Generated silence in which utter found speech.
    HeardSilence,
}

impl Verdict {
    pub fn fails(&self) -> bool {
        matches!(
            self,
            Verdict::NoBaseline
                | Verdict::Changed
                | Verdict::Worse
                | Verdict::OverCeiling
                | Verdict::HeardSilence
                | Verdict::NotRun
        )
    }

    fn label(&self) -> &'static str {
        match self {
            Verdict::Same => "ok",
            Verdict::Better => "better",
            Verdict::New => "new",
            Verdict::NoBaseline => "FAIL no baseline",
            Verdict::Changed => "FAIL changed",
            Verdict::SlightlyWorse => "slightly worse",
            Verdict::Worse => "FAIL worse",
            Verdict::NotRun => "FAIL not run",
            Verdict::OverCeiling => "FAIL over 10%",
            Verdict::HeardSilence => "FAIL silence not found",
        }
    }
}

/// Judges one outcome against its baseline entry.
pub fn judge(clip: &Clip, o: &Outcome, base: Option<&Outcome>) -> Verdict {
    if o.failed.is_some() {
        return Verdict::NotRun;
    }
    if clip.expect_no_speech && o.speech_ms != Some(0) {
        return Verdict::HeardSilence;
    }
    if clip.set == Set::Public && o.words > 0 && o.rate() > PUBLIC_CEILING && o.errors >= 2 {
        return Verdict::OverCeiling;
    }
    let Some(b) = base else {
        return match clip.set {
            Set::Public => Verdict::NoBaseline,
            Set::Private => Verdict::New,
        };
    };
    if b.ref_hash != o.ref_hash || b.audio_hash != o.audio_hash {
        return Verdict::Changed;
    }
    let more = o.errors.saturating_sub(b.errors);
    // Integer form of "more than 5 points": more / words > 5 / 100.
    let over_points = more * 100 > WORSE_POINTS * o.words;
    if (o.words == 0 && more > 0) || (more >= 2 && over_points) {
        Verdict::Worse
    } else if more > 0 {
        Verdict::SlightlyWorse
    } else if o.errors < b.errors {
        Verdict::Better
    } else {
        Verdict::Same
    }
}

/// Whether a whole set got more than one point worse than its baseline, counting only
/// clips that ran and are unchanged since it. Returns (errors before, errors now, words).
pub fn drift(outcomes: &[&Outcome], base: &Baseline) -> Option<(usize, usize, usize)> {
    let (mut before, mut now, mut words) = (0, 0, 0);
    for o in outcomes {
        let Some(b) = base.clips.get(&o.name) else {
            continue;
        };
        if o.failed.is_some() || b.ref_hash != o.ref_hash || b.audio_hash != o.audio_hash {
            continue;
        }
        before += b.errors;
        now += o.errors;
        words += o.words;
    }
    (now.saturating_sub(before) * 100 > words.max(1)).then_some((before, now, words))
}

pub fn header() -> String {
    format!(
        "{:<22} {:>5} {:>4} {:>6} {:>6} {:>6} {:>7}  verdict",
        "clip", "words", "err", "wrong", "before", "terms", "ms"
    )
}

/// One report line. Never holds the reference or the model's text.
pub fn row(o: &Outcome, base: Option<&Outcome>, verdict: &Verdict) -> String {
    let pct = |x: f64| format!("{:.0}%", x * 100.0);
    let before = base.map_or_else(|| "-".to_owned(), |b| pct(b.rate()));
    let terms = if o.terms == 0 {
        "-".to_owned()
    } else {
        format!("{}/{}", o.terms_hit, o.terms)
    };
    let mut name = o.name.clone();
    name.truncate(22);
    format!(
        "{:<22} {:>5} {:>4} {:>6} {:>6} {:>6} {:>7}  {}",
        name,
        o.words,
        o.errors,
        pct(o.rate()),
        before,
        terms,
        o.ms,
        verdict.label()
    )
}

/// Totals for one set of outcomes: words, errors, terms, terms hit, ms.
pub fn totals(outcomes: &[&Outcome]) -> String {
    let words: usize = outcomes.iter().map(|o| o.words).sum();
    let errors: usize = outcomes.iter().map(|o| o.errors).sum();
    let terms: usize = outcomes.iter().map(|o| o.terms).sum();
    let hit: usize = outcomes.iter().map(|o| o.terms_hit).sum();
    let ms: u64 = outcomes.iter().map(|o| o.ms).sum();
    let mut s = format!(
        "{} clips, {words} words, {errors} wrong ({:.1}%)",
        outcomes.len(),
        errors as f64 * 100.0 / words.max(1) as f64
    );
    if terms > 0 {
        let _ = write!(s, ", terms {hit}/{terms}");
    }
    let _ = write!(s, ", {:.1} s of transcribing", ms as f64 / 1000.0);
    // The worker reports its peak since it started, so the largest is the run's peak.
    if let Some(mb) = outcomes.iter().filter_map(|o| o.peak_mb).max() {
        let _ = write!(s, ", worker peak {mb} MB");
    }
    s
}

/// A clip in the recording script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptClip {
    pub name: String,
    pub text: String,
    pub terms: Vec<String>,
}

/// Reads `tests/golden/script.md`: each clip is a `### name` heading followed by a
/// `Text:` line and an optional `Hints:` line (comma-separated).
pub fn parse_script(md: &str) -> Vec<ScriptClip> {
    let mut out: Vec<ScriptClip> = Vec::new();
    for line in md.lines() {
        if let Some(name) = line.strip_prefix("### ") {
            out.push(ScriptClip {
                name: name.trim().to_owned(),
                text: String::new(),
                terms: Vec::new(),
            });
        } else if let Some(clip) = out.last_mut() {
            if let Some(t) = line.strip_prefix("Text:") {
                clip.text = t.trim().to_owned();
            } else if let Some(h) = line.strip_prefix("Hints:") {
                clip.terms = h
                    .split(',')
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .collect();
            }
        }
    }
    out
}

/// A clip name: lower-case letters, digits and `-`, 1 to 40 characters.
pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(set: Set) -> Clip {
        Clip {
            name: "c".into(),
            set,
            audio: Vec::new(),
            reference: Reference::parse("a b c d e f g h i j k l m n o p q r s t").expect("ref"),
            ref_hash: "r".into(),
            terms: Vec::new(),
            expect_no_speech: false,
        }
    }

    fn out(words: usize, errors: usize) -> Outcome {
        Outcome {
            name: "c".into(),
            set: Set::Public,
            words,
            errors,
            terms: 0,
            terms_hit: 0,
            ms: 100,
            audio_ms: 1000,
            speech_ms: Some(900),
            peak_mb: Some(150),
            hints_used: false,
            failed: None,
            ref_hash: "r".into(),
            audio_hash: "a".into(),
            text: "SECRET WORDS".into(),
        }
    }

    #[test]
    fn worse_needs_five_points_and_two_more_words() {
        let c = clip(Set::Private);
        // 40 words: 2 more errors is 5 points, not more than 5.
        assert_eq!(
            judge(&c, &out(40, 2), Some(&out(40, 0))),
            Verdict::SlightlyWorse
        );
        assert_eq!(judge(&c, &out(40, 3), Some(&out(40, 0))), Verdict::Worse);
        // 4 words: one more error is 25 points, but only one word.
        assert_eq!(
            judge(&c, &out(4, 1), Some(&out(4, 0))),
            Verdict::SlightlyWorse
        );
        assert_eq!(judge(&c, &out(4, 2), Some(&out(4, 0))), Verdict::Worse);
        // 300 words: 10 more errors is 3.3 points.
        assert_eq!(
            judge(&c, &out(300, 12), Some(&out(300, 2))),
            Verdict::SlightlyWorse
        );
        assert_eq!(judge(&c, &out(40, 1), Some(&out(40, 2))), Verdict::Better);
    }

    #[test]
    fn public_clips_need_a_baseline_and_stay_under_the_ceiling() {
        let c = clip(Set::Public);
        assert_eq!(judge(&c, &out(20, 0), None), Verdict::NoBaseline);
        assert!(Verdict::NoBaseline.fails());
        assert_eq!(
            judge(&c, &out(20, 3), Some(&out(20, 3))),
            Verdict::OverCeiling
        );
        assert_eq!(
            judge(&c, &out(5, 1), Some(&out(5, 1))),
            Verdict::Same,
            "one word"
        );
        assert_eq!(judge(&clip(Set::Private), &out(20, 0), None), Verdict::New);
        assert!(!Verdict::New.fails());
    }

    #[test]
    fn an_edited_reference_or_new_audio_needs_a_new_baseline() {
        let c = clip(Set::Private);
        let mut b = out(20, 0);
        b.ref_hash = "old".into();
        assert_eq!(judge(&c, &out(20, 0), Some(&b)), Verdict::Changed);
        let mut b = out(20, 0);
        b.audio_hash = "old".into();
        assert_eq!(judge(&c, &out(20, 0), Some(&b)), Verdict::Changed);
    }

    #[test]
    fn silence_scores_words_produced_and_must_find_no_speech() {
        let mut c = clip(Set::Public);
        c.expect_no_speech = true;
        let mut o = out(0, 0);
        o.speech_ms = Some(0);
        assert_eq!(judge(&c, &o, Some(&o.clone())), Verdict::Same);
        o.speech_ms = Some(300);
        assert_eq!(judge(&c, &o, Some(&out(0, 0))), Verdict::HeardSilence);
        let c = clip(Set::Private);
        assert_eq!(judge(&c, &out(0, 2), Some(&out(0, 0))), Verdict::Worse);
        assert_eq!(
            judge(&c, &out(0, 1), Some(&out(0, 0))),
            Verdict::Worse,
            "a clip with nothing to say fails on any new word"
        );
        assert_eq!(judge(&c, &out(0, 1), Some(&out(0, 1))), Verdict::Same);
    }

    #[test]
    fn silence_must_be_checked_not_assumed() {
        let mut c = clip(Set::Public);
        c.expect_no_speech = true;
        let mut o = out(0, 0);
        o.speech_ms = None;
        assert_eq!(
            judge(&c, &o, Some(&o.clone())),
            Verdict::HeardSilence,
            "no silence detector means no check"
        );
    }

    #[test]
    fn the_five_point_boundary_is_exact() {
        let c = clip(Set::Private);
        // 40 words: 2 more is exactly 5 points, which is not more than 5.
        assert_eq!(
            judge(&c, &out(40, 8), Some(&out(40, 6))),
            Verdict::SlightlyWorse
        );
        assert_eq!(
            judge(&c, &out(40, 2), Some(&out(40, 0))),
            Verdict::SlightlyWorse
        );
        assert_eq!(judge(&c, &out(40, 9), Some(&out(40, 6))), Verdict::Worse);
        assert!(!Verdict::SlightlyWorse.fails());
    }

    #[test]
    fn a_clip_that_could_not_run_fails() {
        let mut o = out(20, 0);
        o.failed = Some("utter answered 413".into());
        let v = judge(&clip(Set::Private), &o, Some(&out(20, 0)));
        assert_eq!(v, Verdict::NotRun);
        assert!(v.fails());
    }

    #[test]
    fn a_set_that_drifts_more_than_a_point_fails() {
        let base = |pairs: &[(usize, usize)]| Baseline {
            model: "m".into(),
            utter_build: String::new(),
            clips: pairs
                .iter()
                .enumerate()
                .map(|(i, (w, e))| {
                    let mut o = out(*w, *e);
                    o.name = format!("c{i}");
                    (o.name.clone(), o)
                })
                .collect(),
        };
        let now = |pairs: &[(usize, usize)]| -> Vec<Outcome> {
            base(pairs).clips.into_values().collect()
        };
        // 10 clips of 20 words, each one word worse: 0% -> 5%.
        let b = base(&[(20, 0); 10]);
        let n = now(&[(20, 1); 10]);
        assert!(drift(&n.iter().collect::<Vec<_>>(), &b).is_some());
        // One word over 200: 0.5 points.
        let mut one = vec![(20, 0); 10];
        one[0] = (20, 1);
        let n = now(&one);
        assert!(drift(&n.iter().collect::<Vec<_>>(), &b).is_none());
    }

    #[test]
    fn report_lines_never_hold_the_text() {
        let o = out(20, 1);
        let line = row(&o, Some(&o), &Verdict::Same);
        assert!(!line.contains("SECRET"), "{line}");
        assert!(line.contains("5%"), "{line}");
        assert!(!o.without_text().text.contains("SECRET"));
        let json = serde_json::to_string(&o.without_text()).expect("json");
        assert!(
            !json.contains("SECRET") && !json.contains("\"text\""),
            "{json}"
        );
    }

    #[test]
    fn the_script_parses_into_named_clips() {
        let clips = parse_script(include_str!("../../../../tests/golden/script.md"));
        assert!(clips.len() >= 18, "{}", clips.len());
        let k8s = clips
            .iter()
            .find(|c| c.name == "k8s-mesh")
            .expect("k8s-mesh");
        assert_eq!(k8s.terms, ["k8s", "istio", "argocd"]);
        assert!(k8s.text.starts_with("Our k8s cluster"));
        let silence = clips.iter().find(|c| c.name == "silence").expect("silence");
        assert!(silence.text.is_empty());
        for c in &clips {
            assert!(valid_name(&c.name), "{}", c.name);
            assert!(Reference::parse(&c.text).is_ok(), "{}", c.name);
        }
    }

    #[test]
    fn clip_names_are_checked() {
        for good in ["numbers-phone", "a", "x1"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "Upper", "a b", "../x", "-x", "a/b", &"a".repeat(41)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
