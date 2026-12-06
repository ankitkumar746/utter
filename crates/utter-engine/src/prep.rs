//! Engine-independent steps around a transcription: cutting silence out of the audio
//! and choosing which language hint to pass. Kept apart from the real engine so they
//! are tested without the C++ build.

/// Builds the audio the model hears from the speech segments the silence detector
/// found (`[start, end)` in samples, sorted, already padded). Each pause between two
/// segments is replaced by silence of at most `max_gap` samples, so words do not run
/// into each other. Returns the audio and the number of speech samples in it.
pub fn trim<T: Copy + Default>(
    samples: &[T],
    segments: &[(usize, usize)],
    max_gap: usize,
) -> (Vec<T>, usize) {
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
    let mut previous_end = None;
    for (start, end) in merged {
        if let Some(prev) = previous_end {
            let gap: usize = start - prev;
            out.resize(out.len() + gap.min(max_gap), T::default());
        }
        out.extend_from_slice(&samples[start..end]);
        speech += end - start;
        previous_end = Some(end);
    }
    (out, speech)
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

    #[test]
    fn trim_keeps_segments_and_shortens_pauses() {
        let audio: Vec<i32> = (0..100).collect();
        let (out, speech) = trim(&audio, &[(10, 20), (60, 70)], 5);
        assert_eq!(speech, 20);
        assert_eq!(out.len(), 25);
        assert_eq!(&out[..10], &(10..20).collect::<Vec<_>>()[..]);
        assert_eq!(&out[10..15], &[0; 5]);
        assert_eq!(&out[15..], &(60..70).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn trim_keeps_short_pauses_as_they_are() {
        let audio: Vec<i32> = (0..100).collect();
        let (out, speech) = trim(&audio, &[(10, 20), (22, 30)], 5);
        assert_eq!(speech, 18);
        assert_eq!(out.len(), 20);
        assert_eq!(&out[10..12], &[0, 0]);
    }

    #[test]
    fn trim_without_segments_is_empty() {
        let (out, speech) = trim(&[1i16, 2, 3], &[], 5);
        assert!(out.is_empty());
        assert_eq!(speech, 0);
    }

    #[test]
    fn trim_clamps_segments_to_the_audio_and_never_grows() {
        let audio = vec![1i16; 50];
        let (out, speech) = trim(&audio, &[(40, 80), (90, 120), (30, 10)], 1000);
        assert_eq!(speech, 10);
        assert!(out.len() <= audio.len());
    }

    #[test]
    fn trim_overlapping_segments_are_not_duplicated() {
        let audio: Vec<i32> = (0..100).collect();
        let (out, speech) = trim(&audio, &[(10, 30), (20, 40)], 5);
        assert_eq!(speech, 30);
        assert_eq!(out, (10..40).collect::<Vec<_>>());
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
