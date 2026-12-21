//! Live words: cutting the recording into pieces for the daemon, the words as the capsule
//! shows them, and whether the "Paste live" window was turned off.

use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use utter_core::config::DictationLive;
use utter_daemon::app_status::DictationSettings;

/// Samples in one piece: 100 ms at 16 kHz.
const PIECE: usize = 1600;

/// The most text given to the capsule, in characters: more than fits in its line.
const TAIL: usize = 160;

/// -1.0..=1.0 to 16-bit.
pub fn to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)
        .collect()
}

/// Cuts a recording into 100 ms pieces for `send`, until `send` says the live words are
/// over. Runs on the microphone's thread, so it never waits.
pub struct Pieces<F> {
    send: Option<F>,
    held: Vec<i16>,
}

impl<F> std::fmt::Debug for Pieces<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pieces([{} samples held])", self.held.len())
    }
}

impl<F: FnMut(Vec<i16>) -> bool> Pieces<F> {
    /// Sends to `send`; `None`: no live words, everything is ignored.
    pub fn new(send: Option<F>) -> Self {
        Pieces {
            send,
            held: Vec::new(),
        }
    }

    /// Adds recorded samples (16 kHz mono).
    pub fn push(&mut self, samples: &[f32]) {
        if self.send.is_none() {
            return;
        }
        self.held.extend(to_i16(samples));
        while self.held.len() >= PIECE {
            let rest = self.held.split_off(PIECE);
            let piece = std::mem::replace(&mut self.held, rest);
            self.pass(piece);
        }
    }

    /// The recording ended: sends what is left.
    pub fn finish(mut self) {
        let last = std::mem::take(&mut self.held);
        if !last.is_empty() {
            self.pass(last);
        }
    }

    fn pass(&mut self, piece: Vec<i16>) {
        if self.send.as_mut().is_some_and(|send| !send(piece)) {
            self.send = None;
            self.held = Vec::new();
        }
    }
}

/// Live words for a recording made with these settings: off when they would only be shown
/// and there is no capsule.
pub fn wanted(s: &DictationSettings) -> DictationLive {
    if s.live == DictationLive::Paste || s.indicator {
        s.live
    } else {
        DictationLive::Off
    }
}

/// What the capsule gets of the text so far: its end, as one clean line.
pub fn shown(text: &str) -> String {
    tail(&one_line(text)).to_owned()
}

/// The text so far as one clean line.
fn one_line(text: &str) -> String {
    utter_core::text::clean_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The end of `line`, for the capsule (which cuts what still does not fit, with "…").
fn tail(line: &str) -> &str {
    let skip = line.chars().count().saturating_sub(TAIL);
    line.char_indices()
        .nth(skip)
        .and_then(|(i, _)| line.get(i..))
        .unwrap_or("")
}

/// The marker file in the state folder. Updates keep that folder; uninstalling removes it.
const QUIET: &str = "live-paste-window-off";

/// Whether the user turned the "Paste live" window off.
pub fn window_off(state_dir: &Path) -> bool {
    state_dir.join(QUIET).exists()
}

/// Turns the "Paste live" window off for good.
pub fn turn_window_off(state_dir: &Path) -> io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(state_dir.join(QUIET))
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_recording_is_cut_into_100_ms_pieces_with_nothing_lost() {
        let got = RefCell::new(Vec::new());
        let mut p = Pieces::new(Some(|s: Vec<i16>| {
            got.borrow_mut().push(s);
            true
        }));
        for _ in 0..10 {
            p.push(&[0.5; 480]);
        }
        assert_eq!(got.borrow().len(), 3);
        p.push(&[1.0; 100]);
        p.finish();
        let got = got.into_inner();
        assert_eq!(
            got.iter().map(Vec::len).collect::<Vec<_>>(),
            [1600, 1600, 1600, 100]
        );
        assert_eq!(got[0][0], to_i16(&[0.5])[0]);
        assert_eq!(got[3][99], i16::MAX);
    }

    #[test]
    fn pieces_stop_once_the_live_words_are_over() {
        let calls = RefCell::new(0);
        let mut p = Pieces::new(Some(|_: Vec<i16>| {
            *calls.borrow_mut() += 1;
            false
        }));
        p.push(&[0.0; 16_000]);
        p.push(&[0.0; 16_000]);
        assert_eq!(p.held.len(), 0, "nothing piles up");
        p.finish();
        assert_eq!(*calls.borrow(), 1);
    }

    #[test]
    fn words_are_one_line_and_the_newest_are_kept() {
        assert_eq!(one_line(" Hello\n  wide\tworld "), "Hello wide world");
        assert_eq!(tail("short"), "short");
        assert_eq!(tail(""), "");
        let long = format!("{}é end", "word ".repeat(100));
        assert_eq!(tail(&long).chars().count(), TAIL);
        assert!(tail(&long).ends_with("é end"));
        assert_eq!(shown(" a\n\u{202e}b "), "a b", "nothing invisible");
    }

    #[test]
    fn the_window_stays_off_once_turned_off() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(!window_off(dir.path()));
        turn_window_off(dir.path()).expect("saved");
        turn_window_off(dir.path()).expect("twice is fine");
        assert!(window_off(dir.path()));
    }
}
