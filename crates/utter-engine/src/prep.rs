//! Engine-independent steps around a transcription: cutting silence out of the audio
//! and choosing which language hint to pass. Kept apart from the real engine so they
//! are tested without the C++ build.

use utter_core::types::Gap;

/// Builds the audio the model hears from the speech segments the silence detector
/// found (`[start, end)` in samples, sorted, already padded). Each pause between two
/// segments is replaced by silence of at most `max_gap` samples, so words do not run
/// into each other. Returns the audio, the number of speech samples in it, and where it lies
/// in the recording.
pub fn trim<T: Copy + Default>(
    samples: &[T],
    segments: &[(usize, usize)],
    max_gap: usize,
) -> (Vec<T>, usize, Places) {
    let mut spans: Vec<(usize, usize)> = segments
        .iter()
        .map(|&(start, end)| (start, end.min(samples.len())))
        .filter(|&(start, end)| start < end)
        .collect();
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut out = Vec::new();
    let mut speech = 0;
    let mut places = Vec::with_capacity(merged.len());
    let mut previous_end = None;
    for (start, end) in merged {
        if let Some(prev) = previous_end {
            let gap: usize = start - prev;
            out.resize(out.len() + gap.min(max_gap), T::default());
        }
        places.push((out.len(), start, end - start));
        out.extend_from_slice(&samples[start..end]);
        speech += end - start;
        previous_end = Some(end);
    }
    (out, speech, Places(places))
}

/// Where the audio the model hears lies in the recording: for each stretch that was kept, its
/// start in that audio, its start in the recording, and its length, in samples.
#[derive(Debug)]
pub struct Places(Vec<(usize, usize, usize)>);

impl Places {
    /// Nothing was cut out of a recording of `len` samples.
    pub fn whole(len: usize) -> Places {
        Places(vec![(0, 0, len)])
    }
}

/// Stretches closer together than this are one gap, and a shorter gap is none: a cough or an
/// "mm" rightly gives no text.
const GAP_MIN: usize = 16_000;

/// A stretch of audio, in samples, where text may be missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Missing {
    /// Where it starts.
    pub from: usize,
    /// Where it ends.
    pub to: usize,
    /// The engine stopped early in it: told however short it is.
    pub stopped: bool,
}

/// The gaps to report for the stretches `missing` (of the audio the model heard, in order),
/// in the recording's own time.
pub fn gaps(missing: &[Missing], places: &Places) -> Vec<Gap> {
    let mut found: Vec<Missing> = Vec::new();
    for m in missing {
        for &(at, start, len) in &places.0 {
            let (from, to) = (m.from.max(at), m.to.min(at + len));
            if from >= to {
                continue;
            }
            let (from, to) = (start + from - at, start + to - at);
            match found.last_mut() {
                Some(last) if from < last.to + GAP_MIN => {
                    last.to = last.to.max(to);
                    last.stopped |= m.stopped;
                }
                _ => found.push(Missing {
                    from,
                    to,
                    stopped: m.stopped,
                }),
            }
        }
    }
    let ms = |samples: usize| (samples / 16) as u64;
    found
        .into_iter()
        .filter(|m| m.stopped || m.to - m.from >= GAP_MIN)
        .map(|m| Gap {
            start_ms: ms(m.from),
            end_ms: ms(m.to),
        })
        .filter(|gap| gap.start_ms < gap.end_ms)
        .collect()
}

/// What the model wrote for some audio. Its `Debug` output never shows the text or language.
#[derive(Default)]
pub struct Heard {
    /// The text.
    pub text: String,
    /// The language it detected.
    pub language: Option<String>,
    /// The engine stopped early; `text` is what it had.
    pub incomplete: bool,
}

impl std::fmt::Debug for Heard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Heard")
            .field("text", &format_args!("<{} bytes>", self.text.len()))
            .field("incomplete", &self.incomplete)
            .finish_non_exhaustive()
    }
}

/// A word, and where in the audio it starts (in samples). Its `Debug` output never shows the word.
#[derive(Clone, PartialEq, Eq)]
pub struct Said {
    /// The word, with its marks.
    pub text: String,
    /// Where it starts.
    pub at: usize,
    /// It belongs to the word before, without a space.
    pub join: bool,
}

impl std::fmt::Debug for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Said")
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

/// Words, each with whether it joins the one before, as text.
pub fn in_a_row<'a>(words: impl IntoIterator<Item = (&'a str, bool)>) -> String {
    let mut text = String::new();
    for (word, join) in words {
        if !text.is_empty() && !join {
            text.push(' ');
        }
        text.push_str(word);
    }
    text
}

/// The text of the words in `said` that start from `from` on and before `to`. Words that join
/// the one before stay with it.
pub fn said_between(said: &[Said], from: usize, to: usize) -> Heard {
    let mut at = 0;
    let inside = said.iter().filter(|word| {
        if !word.join {
            at = word.at;
        }
        (from..to).contains(&at)
    });
    Heard {
        text: in_a_row(inside.map(|word| (word.text.as_str(), word.join))),
        ..Heard::default()
    }
}

/// Hears `audio` in pieces, and a piece with speech but no text again in short ones. `first`
/// gives the text of the audio between two samples; `hear` runs the model once over the audio
/// given; `speech_in` is the silence detector: the stretches of speech, `None` without one.
/// Returns what was heard and where text may be missing.
///
/// A long recording goes in pieces cut at pauses, which keeps the engine's working memory to
/// that of 30 seconds (a 5-minute pass at once needs 1.2 GB more).
pub fn hear_all<E>(
    audio: &[f32],
    mut first: impl FnMut(usize, usize) -> Result<Heard, E>,
    mut hear: impl FnMut(&[f32]) -> Result<Heard, E>,
    mut speech_in: impl FnMut(&[f32]) -> Option<Vec<(usize, usize)>>,
) -> Result<(Heard, Vec<Missing>), E> {
    let mut all = Pieces::default();
    for (from, to) in pieces(audio.len(), cuts(audio)) {
        let piece = &audio[from..to];
        let heard = first(from, to)?;
        // Speech without a word: hear it again. Only where the silence detector finds speech,
        // as the model can make up words for short noise.
        if heard.text.trim().is_empty()
            && let Some(speech) = speech_in(piece)
            && !speech.is_empty()
        {
            let speech: Vec<_> = speech.iter().map(|s| (from + s.0, from + s.1)).collect();
            // A second try that fails or finds nothing takes nothing away.
            match hear_again(piece, from, &speech, &mut hear) {
                Ok(again) if again.texts.iter().any(|t| !t.trim().is_empty()) => {
                    all.texts.push(join_pieces(&again.texts));
                    all.language = all.language.or(again.language);
                    all.incomplete |= again.incomplete;
                    all.missing.extend(again.missing);
                }
                _ => all.add(heard, &speech),
            }
        } else if heard.incomplete {
            // Where in the piece it stopped is not known.
            all.add(heard, &[(from, to)]);
        } else {
            all.add(heard, &[]);
        }
    }
    let heard = Heard {
        text: join_pieces(&all.texts),
        language: all.language,
        incomplete: all.incomplete,
    };
    Ok((heard, all.missing))
}

/// Hears a piece that starts at `start` and gave no text again, in short pieces. `speech` and
/// the result count from the start of the audio.
fn hear_again<E>(
    piece: &[f32],
    start: usize,
    speech: &[(usize, usize)],
    hear: &mut impl FnMut(&[f32]) -> Result<Heard, E>,
) -> Result<Pieces, E> {
    let mut all = Pieces::default();
    let cuts = short_cuts(piece);
    if cuts.is_empty() {
        return Ok(all);
    }
    for (from, to) in pieces(piece.len(), cuts) {
        let short = hear(&piece[from..to])?;
        let (from, to) = (start + from, start + to);
        if short.incomplete {
            all.add(short, &[(from, to)]);
        } else if short.text.trim().is_empty() {
            all.add(short, &within(speech, from, to));
        } else {
            all.add(short, &[]);
        }
    }
    Ok(all)
}

/// What was heard piece by piece.
#[derive(Default)]
struct Pieces {
    texts: Vec<String>,
    language: Option<String>,
    incomplete: bool,
    missing: Vec<Missing>,
}

impl Pieces {
    fn add(&mut self, heard: Heard, missing: &[(usize, usize)]) {
        self.missing
            .extend(missing.iter().map(|&(from, to)| Missing {
                from,
                to,
                stopped: heard.incomplete,
            }));
        self.incomplete |= heard.incomplete;
        self.language = self.language.take().or(heard.language);
        self.texts.push(heard.text);
    }
}

/// The pieces of `len` samples cut at `cuts`.
fn pieces(len: usize, cuts: Vec<usize>) -> Vec<(usize, usize)> {
    let mut edges = vec![0];
    edges.extend(cuts);
    edges.push(len);
    edges.windows(2).map(|e| (e[0], e[1])).collect()
}

/// The parts of `speech` between `from` and `to`.
fn within(speech: &[(usize, usize)], from: usize, to: usize) -> Vec<(usize, usize)> {
    speech
        .iter()
        .map(|&(start, end)| (start.max(from), end.min(to)))
        .filter(|(start, end)| start < end)
        .collect()
}

/// Recordings longer than this are transcribed in pieces: the engine's working memory
/// grows with the length of what it hears at once (about 4 MB a second on the GPU).
const PIECE_MAX: usize = 30 * 16_000;

/// Where to cut `audio` (16 kHz) into pieces of at most [`PIECE_MAX`]: at its quietest
/// moment between 20 and 30 seconds into each piece, never leaving less than 10
/// seconds for the last one. Empty when it fits in one piece.
fn cuts(audio: &[f32]) -> Vec<usize> {
    quiet_cuts(audio, 20 * 16_000, PIECE_MAX, 10 * 16_000)
}

/// As much audio as [`first_cut`] looks at.
pub const FIRST_CUT_NEEDS: usize = PIECE_MAX + 10 * 16_000;

/// Where the first piece of `audio` ends when a long file is sent piece by piece: the same
/// cuts as for a recording heard whole. `None` when the rest is one piece. Give it
/// [`FIRST_CUT_NEEDS`] samples, or all there is.
pub fn first_cut(audio: &[f32]) -> Option<usize> {
    cuts(&audio[..audio.len().min(FIRST_CUT_NEEDS)])
        .first()
        .copied()
}

/// Where to cut a piece that had speech but gave no text, to hear it again: into pieces
/// of 2.5 to 5 seconds, or in two when it is no longer than that. The model can stay
/// silent for a whole piece when a second voice is in it; in short pieces it does not.
/// Empty for under 2 seconds, where there is nothing to gain.
fn short_cuts(audio: &[f32]) -> Vec<usize> {
    const MAX: usize = 5 * 16_000;
    let len = audio.len();
    if len < 2 * 16_000 {
        Vec::new()
    } else if len <= MAX {
        quiet_cuts(audio, len / 4, len - len / 4, len / 4)
    } else {
        quiet_cuts(audio, MAX / 2, MAX, MAX / 4)
    }
}

/// Cuts `audio` at its quietest moment between `min` and `max` samples into each piece,
/// never leaving less than `least_last` for the last one. Empty when it is no longer
/// than `max`. Needs `min` plus 100 ms to fit within `max` and within what is left after
/// `least_last`.
fn quiet_cuts(audio: &[f32], min: usize, max: usize, least_last: usize) -> Vec<usize> {
    /// Loudness is compared over 100 ms, every 25 ms.
    const WINDOW: usize = 1_600;
    const STEP: usize = 400;
    let mut out = Vec::new();
    let mut start = 0;
    while audio.len() - start > max {
        let first = start + min;
        let last = ((start + max).min(audio.len() - least_last) - WINDOW).max(first);
        // Running sums of squares over the stretch searched, so each window's
        // loudness is one subtraction.
        let mut energy = Vec::with_capacity(last + WINDOW - first + 1);
        energy.push(0.0_f64);
        for &s in &audio[first..last + WINDOW] {
            let sum = energy.last().copied().unwrap_or(0.0);
            energy.push(sum + f64::from(s) * f64::from(s));
        }
        let loudness = |w: usize| energy[w - first + WINDOW] - energy[w - first];
        let windows = (first..=last).step_by(STEP);
        let quietest = windows
            .clone()
            .map(loudness)
            .min_by(f64::total_cmp)
            .unwrap_or(0.0);
        // The middle of the first quietest stretch (a pause of silence ties throughout).
        let mut stretch = windows
            .skip_while(|&w| loudness(w) > quietest)
            .take_while(|&w| loudness(w) <= quietest);
        let from = stretch.next().unwrap_or(first);
        let to = stretch.last().unwrap_or(from);
        start = ((from + to) / 2 + WINDOW / 2).min(audio.len() - least_last);
        out.push(start);
    }
    out
}

/// The text of the pieces, in order, one space between them. A single piece is kept
/// exactly as the model wrote it.
fn join_pieces(texts: &[String]) -> String {
    if let [one] = texts {
        return one.clone();
    }
    texts
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The language hint to pass to the engine: the requested one if the model lists it
/// (case-insensitive), else its base language (`en-US` -> `en`) if listed, else none.
/// The engine refuses a hint it does not list, so anything else is not passed.
pub fn pick_language(requested: Option<&str>, supported: &[String]) -> Option<String> {
    let requested = requested?;
    let find = |want: &str| {
        supported
            .iter()
            .find(|l| l.eq_ignore_ascii_case(want))
            .cloned()
    };
    find(requested).or_else(|| find(requested.split('-').next().unwrap_or(requested)))
}

/// The language reported to the client: what the engine detected, else the hint that
/// was passed, else the model's only language, else `und`.
pub fn reply_language(
    detected: Option<&str>,
    passed: Option<&str>,
    supported: &[String],
) -> String {
    let only = match supported {
        [one] => Some(one.as_str()),
        _ => None,
    };
    [detected, passed, only]
        .into_iter()
        .flatten()
        .find(|l| !l.is_empty())
        .unwrap_or("und")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| (*s).to_owned()).collect()
    }

    const S: usize = 16_000;

    /// Steady sound, with silence over the given ranges (in seconds).
    fn speech(secs: f64, quiet: &[(f64, f64)]) -> Vec<f32> {
        (0..(secs * S as f64) as usize)
            .map(|i| {
                let t = i as f64 / S as f64;
                if quiet.iter().any(|&(a, b)| t >= a && t < b) {
                    0.0
                } else {
                    0.3 * ((i % 37) as f32 / 37.0 - 0.5)
                }
            })
            .collect()
    }

    #[test]
    fn pieces_join_with_one_space() {
        let t = |v: &[&str]| join_pieces(&v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(
            t(&["So we met.", " Then we left. "]),
            "So we met. Then we left."
        );
        assert_eq!(t(&["one", "", "  ", "two"]), "one two");
        assert_eq!(
            t(&[" Hello there."]),
            " Hello there.",
            "one piece: as the model wrote it"
        );
        assert_eq!(t(&[]), "");
    }

    #[test]
    fn up_to_thirty_seconds_is_one_piece() {
        assert!(cuts(&speech(30.0, &[])).is_empty());
        assert!(cuts(&speech(2.0, &[])).is_empty());
        assert!(cuts(&[]).is_empty());
    }

    #[test]
    fn long_audio_is_cut_in_its_pauses() {
        let audio = speech(70.0, &[(24.8, 25.2), (51.0, 51.4)]);
        let found: Vec<f64> = cuts(&audio).iter().map(|&c| c as f64 / S as f64).collect();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!((found[0] - 25.0).abs() < 0.1, "{found:?}");
        assert!((found[1] - 51.2).abs() < 0.1, "{found:?}");
    }

    #[test]
    fn cutting_piece_by_piece_gives_the_same_pieces() {
        let quiet = [(24.8, 25.2), (51.0, 51.4), (75.0, 75.1), (98.0, 99.0)];
        for secs in [12.0, 30.0, 30.5, 39.0, 41.0, 70.0, 125.9] {
            let audio = speech(secs, &quiet);
            let mut found = Vec::new();
            let mut start = 0;
            while let Some(cut) = first_cut(&audio[start..]) {
                start += cut;
                found.push(start);
            }
            assert_eq!(found, cuts(&audio), "{secs} s");
        }
    }

    #[test]
    fn pieces_are_20_to_30_seconds_and_the_last_at_least_10() {
        let lengths = [30.5, 31.0, 45.0, 60.0, 61.0, 125.9, 295.0, 300.0]
            .map(|secs| (secs * S as f64) as usize);
        for len in lengths
            .into_iter()
            .chain([30 * S + 1, 30 * S + 799, 60 * S + 1])
        {
            let audio = speech(len as f64 / S as f64 + 1e-6, &[]);
            assert_eq!(audio.len(), len);
            let secs = len as f64 / S as f64;
            let mut edges = vec![0];
            edges.extend(cuts(&audio));
            edges.push(audio.len());
            let lengths: Vec<usize> = edges.windows(2).map(|w| w[1] - w[0]).collect();
            let (last, rest) = lengths.split_last().expect("pieces");
            assert!(*last >= 10 * S && *last <= 30 * S, "{secs} s: {lengths:?}");
            assert!(
                rest.iter().all(|&l| (20 * S..=30 * S).contains(&l)),
                "{secs} s: {lengths:?}"
            );
        }
    }

    #[test]
    fn a_second_try_is_in_pieces_of_at_most_five_seconds() {
        for secs in [2.0, 2.7, 4.0, 5.0, 5.1, 6.3, 10.0, 29.9, 30.0] {
            let audio = speech(secs, &[]);
            let mut edges = vec![0];
            edges.extend(short_cuts(&audio));
            edges.push(audio.len());
            let lengths: Vec<usize> = edges.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(lengths.len() > 1, "{secs} s must be cut");
            assert!(
                lengths.iter().all(|l| (S / 2..=5 * S).contains(l)),
                "{secs} s: {lengths:?}"
            );
        }
    }

    #[test]
    fn a_second_try_cuts_in_the_pauses() {
        let audio = speech(9.0, &[(3.8, 4.2)]);
        let found = short_cuts(&audio);
        assert!((found[0] as f64 / S as f64 - 4.0).abs() < 0.1, "{found:?}");
    }

    #[test]
    fn too_short_for_a_second_try() {
        assert!(short_cuts(&speech(1.9, &[])).is_empty());
        assert!(short_cuts(&[]).is_empty());
    }

    #[test]
    fn trim_keeps_segments_and_shortens_pauses() {
        let audio: Vec<i32> = (0..100).collect();
        let (out, speech, _) = trim(&audio, &[(10, 20), (60, 70)], 5);
        assert_eq!(speech, 20);
        assert_eq!(out.len(), 25);
        assert_eq!(&out[..10], &(10..20).collect::<Vec<_>>()[..]);
        assert_eq!(&out[10..15], &[0; 5]);
        assert_eq!(&out[15..], &(60..70).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn trim_keeps_short_pauses_as_they_are() {
        let audio: Vec<i32> = (0..100).collect();
        let (out, speech, _) = trim(&audio, &[(10, 20), (22, 30)], 5);
        assert_eq!(speech, 18);
        assert_eq!(out.len(), 20);
        assert_eq!(&out[10..12], &[0, 0]);
    }

    #[test]
    fn trim_without_segments_is_empty() {
        let (out, speech, _) = trim(&[1i16, 2, 3], &[], 5);
        assert!(out.is_empty());
        assert_eq!(speech, 0);
    }

    #[test]
    fn trim_clamps_segments_to_the_audio_and_never_grows() {
        let audio = vec![1i16; 50];
        let (out, speech, _) = trim(&audio, &[(40, 80), (90, 120), (30, 10)], 1000);
        assert_eq!(speech, 10);
        assert!(out.len() <= audio.len());
    }

    #[test]
    fn trim_overlapping_segments_are_not_duplicated() {
        let audio: Vec<i32> = (0..100).collect();
        let (out, speech, _) = trim(&audio, &[(10, 30), (20, 40)], 5);
        assert_eq!(speech, 30);
        assert_eq!(out, (10..40).collect::<Vec<_>>());
    }

    fn missing(from: usize, to: usize) -> Missing {
        Missing {
            from,
            to,
            stopped: false,
        }
    }

    fn ms(start_ms: u64, end_ms: u64) -> Gap {
        Gap { start_ms, end_ms }
    }

    #[test]
    fn a_gap_is_told_in_the_recordings_own_time() {
        // Speech at 10-14 s and 60-65 s; the pause between is cut to 0.4 s.
        let audio = vec![1i16; 70 * S];
        let segments = [(10 * S, 14 * S), (60 * S, 65 * S)];
        let (out, _, places) = trim(&audio, &segments, S * 4 / 10);
        assert_eq!(out.len(), S * 94 / 10);
        assert_eq!(gaps(&[missing(S, 3 * S)], &places), [ms(11_000, 13_000)]);
        assert_eq!(
            gaps(&[missing(S * 54 / 10, S * 74 / 10)], &places),
            [ms(61_000, 63_000)]
        );
        // Over the pause: two gaps, not one of a minute.
        assert_eq!(
            gaps(&[missing(0, out.len())], &places),
            [ms(10_000, 14_000), ms(60_000, 65_000)]
        );
        // Not trimmed: as it is, and never past the end.
        let all = Places::whole(20 * S);
        assert_eq!(gaps(&[missing(18 * S, 25 * S)], &all), [ms(18_000, 20_000)]);
    }

    #[test]
    fn neighbouring_gaps_are_one_and_short_ones_are_none() {
        let all = Places::whole(100 * S);
        let half = S / 2;
        // Exactly 1 s long counts, just under does not.
        assert_eq!(gaps(&[missing(S, 2 * S)], &all), [ms(1_000, 2_000)]);
        assert!(gaps(&[missing(S, 2 * S - 1)], &all).is_empty());
        // Just under 1 s apart is one gap, exactly 1 s apart is two.
        assert_eq!(
            gaps(&[missing(0, 2 * S), missing(3 * S - 1, 5 * S)], &all),
            [ms(0, 5_000)]
        );
        assert_eq!(
            gaps(&[missing(0, 2 * S), missing(3 * S, 5 * S)], &all),
            [ms(0, 2_000), ms(3_000, 5_000)]
        );
        // Two short ones close together are one long enough to tell.
        assert_eq!(
            gaps(&[missing(0, half), missing(S, S + half)], &all),
            [ms(0, 1_500)]
        );
        assert!(gaps(&[], &all).is_empty());
    }

    #[test]
    fn where_the_engine_stopped_early_is_told_however_short() {
        let all = Places::whole(S / 2);
        let stopped = Missing {
            stopped: true,
            ..missing(0, S / 2)
        };
        assert_eq!(gaps(&[stopped], &all), [ms(0, 500)]);
    }

    #[test]
    fn a_gap_is_told_in_the_recordings_time_when_silence_was_cut_out() {
        // 40 s of silence, then 5 s of speech without text.
        let samples = vec![1.0_f32; 45 * S];
        let (audio, _, places) = trim(&samples, &[(40 * S, 45 * S)], S);
        let Ok((heard, missing)) = hear_all(
            &audio,
            |_, _| Ok::<_, ()>(says("")),
            |_| Ok(says("")),
            |piece| Some(vec![(S, piece.len().min(4 * S))]),
        ) else {
            panic!("heard");
        };
        assert_eq!(heard.text, "");
        assert_eq!(gaps(&missing, &places), [ms(41_000, 44_000)]);
    }

    /// 70 s that get louder all the way: cut at the earliest moment, and each piece's first
    /// sample tells where it starts.
    fn rising() -> (Vec<f32>, [usize; 2]) {
        let audio: Vec<f32> = (0..70 * S).map(|i| i as f32).collect();
        let cut = cuts(&audio);
        (audio, [cut[0], cut[1]])
    }

    fn says(text: &str) -> Heard {
        Heard {
            text: text.into(),
            ..Heard::default()
        }
    }

    /// Hears [`rising`] with a model that writes "w" for the first and last piece, and `second`
    /// for the middle one (given where it starts in the middle piece, and its length). Speech
    /// is found 1 to 4 s into each piece.
    fn hear_middle(
        second: impl Fn(usize, usize) -> Result<Heard, ()>,
    ) -> (Heard, Vec<Missing>, usize) {
        let (audio, [a, b]) = rising();
        let hear = |piece: &[f32]| match piece[0] as usize {
            from if from < a || from >= b => Ok(says("w")),
            from => second(from - a, piece.len()),
        };
        let speech = |_: &[f32]| Some(vec![(S, 4 * S)]);
        let first = |from: usize, to: usize| hear(&audio[from..to]);
        let Ok((heard, missing)) = hear_all(&audio, first, hear, speech) else {
            panic!("heard");
        };
        (heard, missing, a)
    }

    #[test]
    fn debug_output_never_shows_the_text() {
        let heard = Heard {
            language: Some("xx".into()),
            ..says("secret")
        };
        let shown = format!("{heard:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("xx"),
            "{shown}"
        );
        let said = Said {
            text: "secret".into(),
            at: 7,
            join: false,
        };
        assert_eq!(format!("{said:?}"), "Said { at: 7, .. }");
    }

    #[test]
    fn words_go_to_the_piece_they_start_in() {
        let word = |text: &str, at, join| Said {
            text: text.into(),
            at,
            join,
        };
        let said = [
            word("one", 5, false),
            word("two", 9, false),
            word("!", 10, true),
            word("three", 10, false),
        ];
        assert_eq!(said_between(&said, 0, 10).text, "one two!");
        assert_eq!(said_between(&said, 10, 20).text, "three");
        assert_eq!(said_between(&said, 20, 30).text, "");
    }

    #[test]
    fn a_silent_piece_is_missing_where_its_speech_is() {
        let (heard, found, a) = hear_middle(|_, _| Ok(says("")));
        assert_eq!(heard.text, "w w");
        assert!(!heard.incomplete);
        assert_eq!(found, [missing(a + S, a + 4 * S)]);
        // Also when the second try fails.
        let (heard, found, a) =
            hear_middle(|_, len| if len > 5 * S { Ok(says("")) } else { Err(()) });
        assert_eq!(heard.text, "w w");
        assert_eq!(found, [missing(a + S, a + 4 * S)]);
    }

    #[test]
    fn after_a_second_try_only_what_is_still_silent_is_missing() {
        // The first short piece (2.5 s and a bit) stays silent.
        let (heard, found, a) =
            hear_middle(|from, len| Ok(says(if len > 5 * S || from == 0 { "" } else { "x" })));
        assert!(heard.text.starts_with("w x x"), "{}", heard.text);
        let [m] = found[..] else {
            panic!("{found:?}");
        };
        assert_eq!(m.from, a + S);
        assert!((a + 5 * S / 2..a + 3 * S).contains(&m.to), "{found:?}");
        // All of it gave text now.
        let (_, found, _) = hear_middle(|_, len| Ok(says(if len > 5 * S { "" } else { "x" })));
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_piece_the_engine_stopped_in_is_missing_as_a_whole() {
        let (heard, found, a) = hear_middle(|_, _| {
            Ok(Heard {
                incomplete: true,
                ..says("part")
            })
        });
        assert_eq!(heard.text, "w part w");
        assert!(heard.incomplete);
        let [m] = found[..] else {
            panic!("{found:?}");
        };
        assert!(m.stopped);
        assert_eq!((m.from, m.to), (a, rising().1[1]));
    }

    #[test]
    fn the_second_try_keeps_its_language_and_its_early_stop() {
        let (heard, found, a) = hear_middle(|from, len| {
            Ok(if len > 5 * S {
                says("")
            } else {
                Heard {
                    language: Some("xx".into()),
                    incomplete: from == 0,
                    ..says("x")
                }
            })
        });
        assert_eq!(heard.language.as_deref(), Some("xx"));
        assert!(heard.incomplete);
        let [m] = found[..] else {
            panic!("{found:?}");
        };
        assert!(m.stopped);
        assert_eq!(m.from, a);
        assert!(m.to <= a + 5 * S, "only the short piece it stopped in");
    }

    #[test]
    fn silence_is_not_heard_twice_and_not_missing() {
        for found in [None, Some(Vec::new())] {
            let mut runs = 0;
            let first = |_, _| {
                runs += 1;
                Ok::<_, ()>(says(""))
            };
            let again = |_: &[f32]| panic!("heard twice");
            let audio = speech(10.0, &[]);
            let Ok((_, missing)) = hear_all(&audio, first, again, |_: &[f32]| found.clone()) else {
                panic!("heard");
            };
            assert!(missing.is_empty());
            assert_eq!(runs, 1);
        }
    }

    #[test]
    fn the_part_of_the_speech_in_a_piece() {
        let speech = [(2, 8), (12, 20)];
        assert_eq!(within(&speech, 5, 15), [(5, 8), (12, 15)]);
        assert!(within(&speech, 8, 12).is_empty());
    }

    #[test]
    fn language_hint_only_when_listed() {
        let en = langs(&["en"]);
        assert_eq!(pick_language(Some("en"), &en).as_deref(), Some("en"));
        assert_eq!(pick_language(Some("en-US"), &en).as_deref(), Some("en"));
        assert_eq!(pick_language(Some("EN"), &en).as_deref(), Some("en"));
        assert_eq!(pick_language(Some("de"), &en), None);
        assert_eq!(pick_language(None, &en), None);
        let many = langs(&["en", "pt-BR", "pt"]);
        assert_eq!(
            pick_language(Some("pt-br"), &many).as_deref(),
            Some("pt-BR")
        );
    }

    #[test]
    fn reply_language_order() {
        let en = langs(&["en"]);
        assert_eq!(reply_language(Some("fr"), Some("en"), &en), "fr");
        assert_eq!(reply_language(None, Some("en"), &en), "en");
        assert_eq!(reply_language(None, None, &en), "en");
        assert_eq!(reply_language(None, None, &langs(&["en", "de"])), "und");
        assert_eq!(reply_language(Some(""), None, &langs(&[])), "und");
    }
}
