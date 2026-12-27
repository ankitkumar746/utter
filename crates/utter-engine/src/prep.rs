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

/// The gaps to report for the stretches `missing` (`[start, end)` in the audio the model
/// heard, in order), in the recording's own time.
pub fn gaps(missing: &[(usize, usize)], places: &Places) -> Vec<Gap> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    for &(from, to) in missing {
        for &(at, start, len) in &places.0 {
            let (from, to) = (from.max(at), to.min(at + len));
            if from >= to {
                continue;
            }
            let (from, to) = (start + from - at, start + to - at);
            match found.last_mut() {
                Some(last) if from < last.1 + GAP_MIN => last.1 = last.1.max(to),
                _ => found.push((from, to)),
            }
        }
    }
    let ms = |samples: usize| (samples / 16) as u64;
    found
        .into_iter()
        .filter(|(from, to)| to - from >= GAP_MIN)
        .map(|(from, to)| Gap {
            start_ms: ms(from),
            end_ms: ms(to),
        })
        .collect()
}

/// The parts of `speech` between `from` and `to`.
pub fn within(speech: &[(usize, usize)], from: usize, to: usize) -> Vec<(usize, usize)> {
    speech
        .iter()
        .map(|&(start, end)| (start.max(from), end.min(to)))
        .filter(|(start, end)| start < end)
        .collect()
}

/// Recordings longer than this are transcribed in pieces: the engine's working memory
/// grows with the length of what it hears at once (about 4 MB a second on the GPU).
pub const PIECE_MAX: usize = 30 * 16_000;

/// Where to cut `audio` (16 kHz) into pieces of at most [`PIECE_MAX`]: at its quietest
/// moment between 20 and 30 seconds into each piece, never leaving less than 10
/// seconds for the last one. Empty when it fits in one piece.
pub fn cuts(audio: &[f32]) -> Vec<usize> {
    quiet_cuts(audio, 20 * 16_000, PIECE_MAX, 10 * 16_000)
}

/// Where to cut a piece that had speech but gave no text, to hear it again: into pieces
/// of 2.5 to 5 seconds, or in two when it is no longer than that. The model can stay
/// silent for a whole piece when a second voice is in it; in short pieces it does not.
/// Empty for under 2 seconds, where there is nothing to gain.
pub fn short_cuts(audio: &[f32]) -> Vec<usize> {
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
pub fn join_pieces(texts: &[String]) -> String {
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

    #[test]
    fn a_gap_is_told_in_the_recordings_own_time() {
        let ms = |start_ms, end_ms| Gap { start_ms, end_ms };
        // Speech at 10-14 s and 60-65 s; the pause between is cut to 0.4 s.
        let audio = vec![1i16; 70 * S];
        let segments = [(10 * S, 14 * S), (60 * S, 65 * S)];
        let (out, _, places) = trim(&audio, &segments, S * 4 / 10);
        assert_eq!(out.len(), S * 94 / 10);
        assert_eq!(gaps(&[(S, 3 * S)], &places), [ms(11_000, 13_000)]);
        assert_eq!(
            gaps(&[(S * 54 / 10, S * 74 / 10)], &places),
            [ms(61_000, 63_000)]
        );
        // Over the pause: two gaps, not one of a minute.
        assert_eq!(
            gaps(&[(0, out.len())], &places),
            [ms(10_000, 14_000), ms(60_000, 65_000)]
        );
        // Not trimmed: as it is, and never past the end.
        let all = Places::whole(20 * S);
        assert_eq!(gaps(&[(18 * S, 25 * S)], &all), [ms(18_000, 20_000)]);
    }

    #[test]
    fn neighbouring_gaps_are_one_and_short_ones_are_none() {
        let all = Places::whole(100 * S);
        let half = S / 2;
        // Two pieces heard one after the other; a cough; nothing at all.
        let found = gaps(
            &[
                (4 * S, 7 * S),
                (7 * S + half, 10 * S),
                (50 * S, 50 * S + half),
            ],
            &all,
        );
        assert_eq!(
            found,
            [Gap {
                start_ms: 4_000,
                end_ms: 10_000
            }]
        );
        assert!(gaps(&[], &all).is_empty());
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
