use std::cell::Cell;

use utter_daemon::app_status::{DaemonPhase, DictationSettings};

use super::*;
use crate::output::{Item, Press, Snapshot};
use crate::ptt::{Counts, GRACE, TAP};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    MicOpen,
    LiveBegin,
    PasteLive,
    MicStop,
    MicDiscard,
    LiveDrop,
    Play(Sound),
    Warm,
    Send(u64, usize),
    Paste(String),
    Restore,
    RestoreAfter(u64),
}

struct Fake {
    calls: Vec<Call>,
    mic: Result<(), MicError>,
    samples: Result<Vec<i16>, MicError>,
    secure: bool,
    session: bool,
    queue_full: bool,
    may_post: bool,
    post_fails: bool,
    big: bool,
    clip: String,
    count: Cell<i64>,
    /// The microphone opens but is not ready until the test says so.
    slow_mic: bool,
    live: bool,
    live_after: Option<u64>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            calls: vec![],
            mic: Ok(()),
            samples: Ok(vec![1; 16_000]),
            secure: false,
            session: true,
            queue_full: false,
            may_post: true,
            post_fails: false,
            big: false,
            clip: "user's".into(),
            count: Cell::new(1),
            slow_mic: false,
            live: false,
            live_after: None,
        }
    }
}

impl Fake {
    fn sounds(&self) -> Vec<Sound> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Play(s) => Some(*s),
                _ => None,
            })
            .collect()
    }
    fn has(&self, call: &Call) -> bool {
        self.calls.contains(call)
    }
    fn pasted(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter_map(|c| match c {
                Call::Paste(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }
}

impl Pasteboard for Fake {
    fn change_count(&self) -> i64 {
        self.count.get()
    }
    fn snapshot(&self, _cap: usize) -> Snapshot {
        if self.big {
            return Snapshot::TooBig;
        }
        Snapshot::Items {
            items: vec![Item(vec![("text".into(), self.clip.clone().into_bytes())])],
            skipped: 0,
        }
    }
    fn write_text(&mut self, text: &str, _transient: bool) -> i64 {
        self.clip = text.into();
        self.calls.push(Call::Paste(text.into()));
        self.count.set(self.count.get() + 1);
        self.count.get()
    }
    fn restore(&mut self, items: &[Item]) {
        self.clip = String::from_utf8(items[0].0[0].1.clone()).expect("utf8");
        self.calls.push(Call::Restore);
        self.count.set(self.count.get() + 1);
    }
    fn clear(&mut self) {
        self.clip.clear();
        self.count.set(self.count.get() + 1);
    }
}

impl Poster for Fake {
    fn may_post(&self) -> bool {
        self.may_post
    }
    fn command_v(&self) -> Press {
        Press::Sent
    }
}

impl Env for Fake {
    fn mic_open(&mut self, live: bool) -> Result<(), MicError> {
        self.calls.push(Call::MicOpen);
        self.live = live;
        self.mic
    }
    fn mic_stop(&mut self) -> Result<Vec<i16>, MicError> {
        self.calls.push(Call::MicStop);
        self.samples.clone()
    }
    fn mic_discard(&mut self) {
        self.calls.push(Call::MicDiscard);
    }
    fn play(&mut self, sound: Sound) {
        self.calls.push(Call::Play(sound));
    }
    fn secure_input(&self) -> bool {
        self.secure
    }
    fn session_ok(&self) -> bool {
        self.session
    }
    fn warm(&mut self) {
        self.calls.push(Call::Warm);
    }
    fn live_drop(&mut self) {
        self.calls.push(Call::LiveDrop);
    }
    fn live_begin(&mut self, after: u64) {
        self.live_after = Some(after);
        assert!(self.live, "the microphone feeds it");
        self.calls.push(Call::LiveBegin);
    }
    fn transcribe(&mut self, seq: u64, wav: Vec<u8>, paste_live: bool) -> bool {
        if paste_live {
            self.calls.push(Call::PasteLive);
        }
        self.calls.push(Call::Send(seq, wav.len()));
        !self.queue_full
    }
    fn output(&mut self) -> (&mut dyn Pasteboard, &dyn Poster) {
        // A fake that is both: hand out the poster as a copy of its one flag.
        let post: &dyn Poster = match (self.may_post, self.post_fails) {
            (false, _) => &NotAllowed,
            (true, false) => &Allowed,
            (true, true) => &Fails,
        };
        (self, post)
    }
    fn restore_after(&mut self, _delay: Duration, timer: u64) {
        self.calls.push(Call::RestoreAfter(timer));
    }
}

struct Allowed;
impl Poster for Allowed {
    fn may_post(&self) -> bool {
        true
    }
    fn command_v(&self) -> Press {
        Press::Sent
    }
}
struct Fails;
impl Poster for Fails {
    fn may_post(&self) -> bool {
        true
    }
    fn command_v(&self) -> Press {
        Press::Refused
    }
}
struct NotAllowed;
impl Poster for NotAllowed {
    fn may_post(&self) -> bool {
        false
    }
    fn command_v(&self) -> Press {
        Press::Sent
    }
}

fn status(loaded: bool) -> AppStatus {
    AppStatus {
        phase: DaemonPhase::Ready,
        has_last: false,
        loaded,
        warming: false,
        sandbox_on: true,
        dictation: DictationSettings::default(),
        idle_unload_minutes: 5,
    }
}

struct T {
    flow: Flow,
    env: Fake,
    now: Instant,
}

impl T {
    fn new(loaded: bool) -> T {
        let mut t = T {
            flow: Flow::default(),
            env: Fake::default(),
            now: Instant::now(),
        };
        t.ev(Event::Status(status(loaded)));
        t
    }
    fn ev(&mut self, e: Event) {
        let opens = |env: &Fake| env.calls.iter().filter(|c| **c == Call::MicOpen).count();
        let before = opens(&self.env);
        self.flow.handle(&mut self.env, e, self.now);
        if opens(&self.env) > before && !self.env.slow_mic {
            self.flow.handle(&mut self.env, Event::MicReady, self.now);
        }
    }
    fn key(&mut self, i: Input) {
        self.ev(Event::Key(i, Counts::default()));
    }
    fn wait(&mut self, d: Duration) {
        self.now += d;
        self.key(Input::Tick);
    }
    /// Down, held past the tap time, released.
    fn dictate(&mut self) {
        self.key(Input::TriggerDown);
        self.wait(TAP);
        self.key(Input::TriggerUp);
    }
    fn answer(&mut self, seq: u64, text: &str) {
        self.ev(Event::Transcribed(
            seq,
            Ok(Dictated {
                id: utter_core::ids::id_from_parts(seq, [0; 10]),
                text: text.into(),
            }),
        ));
    }
}

#[test]
fn a_hold_records_from_key_down_and_types_the_text() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    assert_eq!(
        t.env.calls[0],
        Call::MicOpen,
        "words before the ding are kept"
    );
    t.wait(TAP);
    assert_eq!(t.flow.phase(), Phase::Listening);
    t.key(Input::TriggerUp);
    assert_eq!(t.flow.phase(), Phase::Transcribing);
    assert_eq!(t.env.sounds(), vec![Sound::Start, Sound::Stop]);
    let stop = t.env.calls.iter().position(|c| *c == Call::MicStop);
    let pop = t
        .env
        .calls
        .iter()
        .position(|c| *c == Call::Play(Sound::Stop));
    assert!(stop < pop, "the mic stops before the Pop is heard");
    assert!(t.env.has(&Call::Send(1, 44 + 32_000)));
    t.answer(1, "hello\nworld");
    assert_eq!(t.env.pasted(), vec!["hello world"]);
    assert!(t.env.has(&Call::RestoreAfter(1)));
    t.ev(Event::RestoreDue(1));
    assert_eq!(t.env.clip, "user's", "clipboard put back");
    assert_eq!(t.flow.phase(), Phase::Idle);
}

#[test]
fn a_tap_does_nothing_audible() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.key(Input::TriggerUp);
    assert!(t.env.has(&Call::MicDiscard));
    assert!(t.env.sounds().is_empty());
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
    assert_eq!(t.flow.phase(), Phase::Idle);
}

#[test]
fn the_start_sound_waits_for_the_model() {
    let mut t = T::new(false);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    assert!(t.env.has(&Call::Warm));
    assert_eq!(t.flow.phase(), Phase::Loading);
    assert!(t.env.sounds().is_empty());
    t.ev(Event::Status(status(true)));
    assert_eq!(t.env.sounds(), vec![Sound::Start]);
    assert_eq!(t.flow.phase(), Phase::Listening);
    t.ev(Event::Status(status(true)));
    assert_eq!(t.env.sounds(), vec![Sound::Start], "played once");
}

#[test]
fn a_password_field_records_nothing_and_says_why() {
    let mut t = T::new(true);
    t.env.secure = true;
    t.key(Input::TriggerDown);
    assert!(!t.env.has(&Call::MicOpen));
    t.wait(TAP);
    assert_eq!(t.env.sounds(), vec![Sound::Fail]);
    t.key(Input::TriggerUp);
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::SecureInput));
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

#[test]
fn a_tap_in_a_password_field_is_silent() {
    let mut t = T::new(true);
    t.env.secure = true;
    t.key(Input::TriggerDown);
    t.key(Input::TriggerUp);
    assert!(t.env.sounds().is_empty());
}

#[test]
fn no_microphone_fails_when_the_hold_is_confirmed() {
    let mut t = T::new(true);
    t.env.mic = Err(MicError::NoDevice);
    t.dictate();
    assert_eq!(t.env.sounds(), vec![Sound::Fail]);
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Mic(MicError::NoDevice))
    );
}

#[test]
fn the_microphone_lost_mid_hold_drops_the_dictation_and_the_next_works() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    t.ev(Event::MicFailed(MicError::Disconnected));
    assert!(t.env.has(&Call::MicDiscard));
    t.key(Input::TriggerUp);
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Mic(MicError::Disconnected))
    );
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
    t.dictate();
    assert!(t.env.has(&Call::Send(1, 44 + 32_000)));
}

#[test]
fn locking_while_held_drops_it_silently_and_says_why() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    t.key(Input::SessionLost);
    assert!(t.env.has(&Call::MicDiscard));
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::Interrupted));
    assert_eq!(
        t.env.sounds(),
        vec![Sound::Start],
        "no fail sound: the user is away"
    );
    t.key(Input::TriggerUp);
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

#[test]
fn locking_while_transcribing_types_nothing() {
    let mut t = T::new(true);
    t.dictate();
    t.key(Input::TriggerDown);
    t.key(Input::SessionLost);
    t.answer(1, "secret words");
    assert!(
        t.env.pasted().is_empty(),
        "nothing typed after an interruption"
    );
    t.dictate();
    t.answer(2, "later");
    assert_eq!(t.env.pasted(), vec!["later"], "the next hold works");
}

#[test]
fn a_locked_screen_at_typing_time_types_nothing() {
    let mut t = T::new(true);
    t.dictate();
    t.env.session = false;
    t.answer(1, "hello");
    assert!(t.env.pasted().is_empty());
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::Interrupted));
    assert!(
        !t.env.sounds().contains(&Sound::Fail),
        "silent: the user is away"
    );
}

#[test]
fn a_second_hold_while_the_first_is_transcribing_keeps_their_order() {
    let mut t = T::new(true);
    t.dictate();
    t.dictate();
    assert!(t.env.has(&Call::Send(2, 44 + 32_000)));
    t.answer(1, "one");
    t.answer(2, "two");
    t.ev(Event::RestoreDue(1));
    assert_eq!(t.env.pasted(), vec!["one", "two"]);
}

#[test]
fn a_full_queue_says_busy() {
    let mut t = T::new(true);
    t.env.queue_full = true;
    t.dictate();
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Daemon(DictationError::Busy))
    );
}

#[test]
fn nothing_heard_fails_with_a_sound() {
    let mut t = T::new(true);
    t.dictate();
    t.ev(Event::Transcribed(1, Err(DictationError::Empty)));
    assert_eq!(t.env.sounds().last(), Some(&Sound::Fail));
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Daemon(DictationError::Empty))
    );
}

#[test]
fn sounds_off_plays_nothing() {
    let mut t = T::new(true);
    let mut s = status(true);
    s.dictation.sounds = false;
    t.ev(Event::Status(s));
    t.dictate();
    t.ev(Event::Transcribed(1, Err(DictationError::Empty)));
    assert!(t.env.sounds().is_empty());
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Daemon(DictationError::Empty)),
        "the menu still says why"
    );
}

#[test]
fn dictation_off_ignores_the_key_and_drops_a_hold() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    let mut off = status(true);
    off.dictation.on = false;
    t.ev(Event::Status(off.clone()));
    assert!(t.env.has(&Call::MicDiscard));
    assert_eq!(t.flow.phase(), Phase::Off);
    let before = t.env.calls.len();
    t.dictate();
    assert_eq!(t.env.calls.len(), before, "no mic, no tap");
}

#[test]
fn clipboard_output_only_copies() {
    let mut t = T::new(true);
    let mut s = status(true);
    s.dictation.output = OutputKind::Clipboard;
    t.ev(Event::Status(s));
    t.dictate();
    t.answer(1, "hello");
    assert_eq!(t.env.clip, "hello");
    assert!(
        !t.env
            .calls
            .iter()
            .any(|c| matches!(c, Call::RestoreAfter(_)))
    );
}

#[test]
fn no_accessibility_leaves_the_text_on_the_clipboard() {
    let mut t = T::new(true);
    t.env.may_post = false;
    t.dictate();
    t.answer(1, "hello");
    assert_eq!(t.env.clip, "hello");
    // The user is told: pressing ⌘V is left to them. Nothing went wrong, so no fail sound.
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::Copied));
    assert!(!t.env.calls.contains(&Call::Play(Sound::Fail)));
}

#[test]
fn quitting_puts_the_clipboard_back_and_types_nothing_more() {
    let mut t = T::new(true);
    t.dictate();
    t.answer(1, "one");
    t.dictate();
    t.flow.shutdown(&mut t.env);
    assert_eq!(t.env.clip, "user's");
    t.answer(2, "two");
    assert_eq!(t.env.pasted(), vec!["one"]);
}

#[test]
fn a_recording_is_cut_at_five_minutes() {
    let mut t = T::new(true);
    t.env.samples = Ok(vec![1; MAX_SAMPLES + 10]);
    t.dictate();
    assert!(t.env.has(&Call::Send(1, 44 + MAX_SAMPLES * 2)));
}

#[test]
fn another_key_in_the_first_second_cancels_quietly() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    t.key(Input::OtherKey);
    assert!(t.env.has(&Call::MicDiscard));
    t.wait(GRACE);
    t.key(Input::TriggerUp);
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

#[test]
fn a_mic_that_fails_to_open_after_key_down_fails_only_once_confirmed() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.ev(Event::MicFailed(MicError::Denied));
    assert!(t.env.sounds().is_empty(), "still possibly a tap");
    t.wait(TAP);
    assert_eq!(t.env.sounds(), vec![Sound::Fail]);
    t.key(Input::TriggerUp);
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Mic(MicError::Denied))
    );
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

#[test]
fn a_mic_failure_when_no_hold_is_ignored() {
    let mut t = T::new(true);
    t.ev(Event::MicFailed(MicError::Failed));
    assert!(t.env.sounds().is_empty());
    assert_eq!(t.flow.phase(), Phase::Idle);
}

#[test]
fn the_key_watch_is_fast_only_during_a_hold() {
    let mut t = T::new(true);
    assert!(!t.flow.key_active());
    t.key(Input::TriggerDown);
    assert!(t.flow.key_active());
    t.wait(TAP);
    t.key(Input::TriggerUp);
    assert!(!t.flow.key_active());
}

#[test]
fn text_that_could_not_be_typed_is_kept_until_the_next_dictation() {
    let mut t = T::new(true);
    t.env.post_fails = true;
    t.dictate();
    t.answer(1, "hello there");
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::NotDelivered(Reason::PostFailed))
    );
    assert_eq!(t.flow.unsent(), Some("hello there"));
    assert_eq!(t.env.clip, "user's", "the clipboard was put back");
    t.env.post_fails = false;
    t.dictate();
    assert_eq!(
        t.flow.unsent(),
        None,
        "dropped once the next dictation is confirmed"
    );
}

#[test]
fn typed_text_is_not_kept_in_memory() {
    let mut t = T::new(true);
    t.dictate();
    t.answer(1, "hello");
    assert_eq!(t.flow.unsent(), None);
}

#[test]
fn a_failure_is_recent_for_a_few_seconds() {
    let mut t = T::new(true);
    assert!(!t.flow.recent_failure(t.now));
    t.dictate();
    t.ev(Event::Transcribed(1, Err(DictationError::Empty)));
    assert!(t.flow.recent_failure(t.now));
    assert!(!t.flow.recent_failure(t.now + FAIL_ICON));
    t.key(Input::TriggerDown);
    assert!(!t.flow.recent_failure(t.now), "a new hold clears it");
}

#[test]
fn a_failure_can_be_asked_about_for_any_window() {
    let mut t = T::new(true);
    let three = Duration::from_secs(3);
    assert!(!t.flow.failed_within(t.now, three));
    assert_eq!(t.flow.failed_at(), None);
    t.dictate();
    t.ev(Event::Transcribed(1, Err(DictationError::Empty)));
    assert!(t.flow.failed_at().is_some());
    assert!(t.flow.failed_within(t.now, three));
    assert!(!t.flow.failed_within(t.now + three, three));
    assert!(
        t.flow.recent_failure(t.now + three),
        "the icon's window is longer"
    );
    t.key(Input::TriggerDown);
    assert!(!t.flow.failed_within(t.now, three), "a new hold clears it");
    assert_eq!(t.flow.failed_at(), None);
}

#[test]
fn a_second_text_waits_for_the_first_restore_and_old_timers_are_ignored() {
    let mut t = T::new(true);
    t.dictate();
    t.dictate();
    t.answer(1, "one");
    t.answer(2, "two");
    assert_eq!(t.env.pasted(), vec!["one"], "two waits for one's restore");
    t.ev(Event::RestoreDue(1));
    assert_eq!(t.env.pasted(), vec!["one", "two"]);
    assert!(t.env.has(&Call::RestoreAfter(2)));
    assert_eq!(t.env.clip, "two");
    t.ev(Event::RestoreDue(1));
    assert_eq!(t.env.clip, "two", "a stale timer restores nothing");
    t.ev(Event::RestoreDue(2));
    assert_eq!(t.env.clip, "user's");
}

#[test]
fn a_password_field_focused_while_transcribing_gets_nothing() {
    let mut t = T::new(true);
    t.dictate();
    t.env.secure = true;
    t.answer(1, "hello");
    assert!(t.env.pasted().is_empty());
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::SecureInput));
    assert_eq!(
        t.flow.unsent(),
        Some("hello"),
        "still copyable from the menu"
    );
}

#[test]
fn debug_output_never_shows_text() {
    let mut t = T::new(true);
    t.env.post_fails = true;
    t.dictate();
    t.answer(1, "secret words");
    assert!(!format!("{:?}", t.flow).contains("secret"));
}

#[test]
fn a_second_hold_during_a_cold_load_does_not_take_the_queue_slot_with_a_warm() {
    let mut t = T::new(false);
    t.dictate();
    let warms = t.env.calls.iter().filter(|c| **c == Call::Warm).count();
    t.dictate();
    assert_eq!(
        t.env.calls.iter().filter(|c| **c == Call::Warm).count(),
        warms,
        "the first dictation already loads the model"
    );
    assert!(t.env.has(&Call::Send(2, 44 + 32_000)));
}

#[test]
fn a_release_soon_after_the_tap_limit_is_still_sent() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.now += TAP + Duration::from_millis(100);
    t.key(Input::TriggerUp);
    assert!(t.env.has(&Call::Send(1, 44 + 32_000)));
}

#[test]
fn a_clipboard_too_large_to_keep_is_said_after_typing() {
    let mut t = T::new(true);
    t.env.big = true;
    t.dictate();
    t.answer(1, "hello");
    assert_eq!(t.env.pasted(), vec!["hello"]);
    t.ev(Event::RestoreDue(1));
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::ClipboardNotRestored));
    assert!(
        !t.env.sounds().contains(&Sound::Fail),
        "the dictation itself worked"
    );
}

#[test]
fn stopping_utter_drops_a_hold_and_ignores_the_key() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    let mut stopping = status(true);
    stopping.phase = DaemonPhase::Stopping;
    t.ev(Event::Status(stopping));
    assert!(t.env.has(&Call::MicDiscard), "the mic closes at once");
    let before = t.env.calls.len();
    t.dictate();
    assert_eq!(t.env.calls.len(), before, "no new hold while stopping");
}

#[test]
fn type_and_copy_types_then_leaves_the_text_on_the_clipboard() {
    let mut t = T::new(true);
    let mut s = status(true);
    s.dictation.output = OutputKind::TypeAndCopy;
    t.ev(Event::Status(s));
    t.dictate();
    t.answer(1, "hello");
    assert_eq!(t.env.pasted(), vec!["hello"]);
    t.ev(Event::RestoreDue(1));
    assert_eq!(t.env.clip, "hello");
}

fn tapping() -> T {
    let mut t = T::new(true);
    let mut s = status(true);
    s.dictation.mode = crate::ptt::Mode::Tap;
    t.ev(Event::Status(s));
    t
}

fn tap(t: &mut T) {
    t.key(Input::TriggerDown);
    t.now += Duration::from_millis(100);
    t.key(Input::TriggerUp);
}

#[test]
fn tap_mode_records_between_two_taps_and_types_the_text() {
    let mut t = tapping();
    tap(&mut t);
    assert_eq!(t.flow.phase(), Phase::Listening);
    assert_eq!(t.env.sounds(), vec![Sound::Start]);
    t.wait(Duration::from_secs(90));
    assert!(t.flow.key_active(), "the session watch keeps running");
    tap(&mut t);
    assert!(t.env.has(&Call::Send(1, 44 + 32_000)));
    t.answer(1, "a long one");
    assert_eq!(t.env.pasted(), vec!["a long one"]);
}

#[test]
fn a_tap_refused_by_a_password_field_does_not_leave_a_recording_on() {
    let mut t = tapping();
    t.env.secure = true;
    tap(&mut t);
    assert_eq!(t.env.sounds(), vec![Sound::Fail]);
    assert!(!t.flow.key_active());
    t.env.secure = false;
    tap(&mut t);
    assert_eq!(t.flow.phase(), Phase::Listening, "one tap starts the next");
}

#[test]
fn a_microphone_lost_in_tap_mode_ends_the_recording_and_types_what_was_said() {
    let mut t = tapping();
    tap(&mut t);
    t.ev(Event::MicFailed(MicError::Failed));
    assert!(!t.flow.key_active());
    assert_eq!(t.env.sounds(), vec![Sound::Start, Sound::Fail]);
    assert!(t.env.has(&Call::Send(1, 44 + 32_000)));
    t.answer(1, "four minutes of talk");
    assert_eq!(t.env.pasted(), vec!["four minutes of talk"]);
    tap(&mut t);
    assert_eq!(t.flow.phase(), Phase::Listening);
}

#[test]
fn a_microphone_lost_with_nothing_captured_only_fails() {
    let mut t = tapping();
    tap(&mut t);
    t.env.samples = Err(MicError::Failed);
    t.ev(Event::MicFailed(MicError::Failed));
    assert_eq!(t.env.sounds(), vec![Sound::Start, Sound::Fail], "once");
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

#[test]
fn the_start_sound_waits_for_the_microphone() {
    for mut t in [tapping(), T::new(true)] {
        t.env.slow_mic = true;
        tap(&mut t);
        if !t.flow.key_active() {
            // Hold mode: that was too short; hold it.
            t.key(Input::TriggerDown);
            t.wait(TAP);
        }
        assert!(t.env.sounds().is_empty());
        assert_eq!(t.flow.phase(), Phase::Loading);
        t.ev(Event::MicReady);
        assert_eq!(t.env.sounds(), vec![Sound::Start]);
        assert_eq!(t.flow.phase(), Phase::Listening);
    }
}

#[test]
fn a_password_field_taking_focus_ends_a_held_recording() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    t.env.secure = true;
    t.wait(Duration::from_millis(50));
    assert!(
        t.env.has(&Call::Send(1, 44 + 32_000)),
        "what came before is kept"
    );
    assert_eq!(t.env.sounds(), vec![Sound::Start, Sound::Stop]);
    // The key is still down: nothing more is recorded or sent until it is pressed again.
    t.wait(Duration::from_secs(2));
    t.key(Input::TriggerUp);
    assert!(!t.flow.key_active());
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(2, _))));
    t.answer(1, "before the password");
    assert!(t.env.pasted().is_empty());
    assert_eq!(t.flow.unsent(), Some("before the password"));
    t.env.secure = false;
    t.dictate();
    assert!(t.env.has(&Call::Send(2, 44 + 32_000)), "the next one works");
}

#[test]
fn a_password_field_right_after_the_press_drops_what_was_recorded() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.env.secure = true;
    t.wait(Duration::from_millis(50));
    assert!(t.env.has(&Call::MicDiscard));
    assert!(t.env.sounds().is_empty(), "it may still be a tap");
    t.wait(TAP);
    assert_eq!(t.env.sounds(), vec![Sound::Fail]);
    t.key(Input::TriggerUp);
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::SecureInput));
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

/// The lock screen has a password field of its own.
#[test]
fn locking_drops_the_recording_also_with_the_lock_screens_password_field() {
    for mut t in [T::new(true), tapping()] {
        tap(&mut t);
        if !t.flow.latched() {
            t.key(Input::TriggerDown);
            t.wait(TAP);
        }
        t.env.secure = true;
        t.key(Input::SessionLost);
        assert_eq!(t.flow.phase(), Phase::Failed(Failure::Interrupted));
        assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
    }
}

/// The lock screen's password field may be seen before the lock itself.
#[test]
fn a_lock_seen_first_by_its_password_field_drops_the_recording() {
    for mut t in [T::new(true), tapping()] {
        tap(&mut t);
        if !t.flow.latched() {
            t.key(Input::TriggerDown);
            t.wait(TAP);
        }
        t.env.secure = true;
        t.env.session = false;
        t.wait(Duration::from_millis(50));
        t.key(Input::SessionLost);
        assert_eq!(t.flow.phase(), Phase::Failed(Failure::Interrupted));
        assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
    }
}

#[test]
fn a_release_that_meets_a_password_field_leaves_the_key_ready() {
    let mut t = T::new(true);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    t.env.secure = true;
    t.key(Input::TriggerUp);
    assert!(t.env.calls.iter().any(|c| matches!(c, Call::Send(1, _))));
    assert!(!t.flow.key_active(), "the key is up");
}

#[test]
fn a_password_field_taking_focus_ends_a_tap_recording() {
    let mut t = tapping();
    tap(&mut t);
    t.env.secure = true;
    t.wait(Duration::from_millis(50));
    assert!(!t.flow.key_active(), "not recorded");
    assert!(
        t.env.has(&Call::Send(1, 44 + 32_000)),
        "what came before is kept"
    );
    t.answer(1, "before the password");
    assert!(t.env.pasted().is_empty());
    assert_eq!(t.flow.unsent(), Some("before the password"));
}

#[test]
fn a_mode_changed_during_a_recording_applies_after_it() {
    let mut t = tapping();
    tap(&mut t);
    t.ev(Event::Status(status(true)));
    tap(&mut t);
    assert!(
        t.env.has(&Call::Send(1, 44 + 32_000)),
        "the tap still ends it"
    );
    t.env.calls.clear();
    t.key(Input::TriggerDown);
    assert!(t.env.has(&Call::MicOpen), "holding now");
}

#[test]
fn turning_dictation_off_during_a_tap_recording_drops_it() {
    let mut t = tapping();
    tap(&mut t);
    let mut s = status(true);
    s.dictation.on = false;
    t.ev(Event::Status(s));
    assert!(t.env.has(&Call::MicDiscard));
    assert!(!t.flow.key_active());
}

fn live(mode: DictationLive) -> T {
    let mut t = T::new(true);
    let mut s = status(true);
    s.dictation.live = mode;
    t.ev(Event::Status(s));
    t
}

fn words(t: &mut T, text: &str) {
    t.ev(Event::LiveText(LiveText(text.into())));
}

#[test]
fn live_words_show_while_recording_and_the_setting_decides_what_is_typed() {
    for (mode, paste) in [
        (DictationLive::Preview, false),
        (DictationLive::Paste, true),
    ] {
        let mut t = live(mode);
        t.key(Input::TriggerDown);
        assert!(!t.env.has(&Call::LiveBegin), "not for a shortcut");
        t.wait(TAP);
        assert!(t.env.has(&Call::LiveBegin));
        assert!(!t.env.has(&Call::Warm), "the live words load the model");
        assert_eq!(t.flow.live_words(), None, "none yet");
        words(&mut t, "move the\nmeeting");
        assert_eq!(t.flow.live_words(), Some("move the meeting"));
        t.key(Input::TriggerUp);
        assert_eq!(t.flow.live_words(), None, "over");
        assert_eq!(t.env.has(&Call::PasteLive), paste);
        assert!(t.env.has(&Call::Send(1, 44 + 32_000)), "the recording too");
        words(&mut t, "late");
        t.key(Input::TriggerDown);
        t.wait(TAP);
        assert_eq!(t.flow.live_words(), None, "not the last dictation's");
    }
}

#[test]
fn live_words_wait_for_the_start_sound() {
    let mut t = live(DictationLive::Preview);
    t.env.slow_mic = true;
    t.key(Input::TriggerDown);
    t.wait(TAP);
    words(&mut t, "hello");
    assert_eq!(t.flow.live_words(), None);
    t.ev(Event::MicReady);
    assert_eq!(t.flow.live_words(), Some("hello"));
}

#[test]
fn without_live_words_nothing_changes() {
    let mut t = live(DictationLive::Off);
    t.dictate();
    assert!(!t.env.live && !t.env.has(&Call::LiveBegin) && !t.env.has(&Call::PasteLive));
}

#[test]
fn a_preview_nobody_can_see_is_not_made() {
    for (mode, made) in [
        (DictationLive::Preview, false),
        (DictationLive::Paste, true),
    ] {
        let mut t = live(mode);
        let mut s = status(true);
        s.dictation.live = mode;
        s.dictation.indicator = false;
        t.ev(Event::Status(s));
        t.dictate();
        assert_eq!(t.env.has(&Call::LiveBegin), made, "{mode:?}");
    }
}

#[test]
fn a_setting_changed_while_recording_waits_for_the_next_one() {
    let mut t = live(DictationLive::Off);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    let mut s = status(true);
    s.dictation.live = DictationLive::Paste;
    t.ev(Event::Status(s));
    t.key(Input::TriggerUp);
    assert!(!t.env.has(&Call::PasteLive));
}

#[test]
fn debug_never_shows_the_words() {
    let mut t = live(DictationLive::Preview);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    words(&mut t, "my secret");
    assert!(!format!("{:?}", t.flow).contains("secret"));
    let e = Event::LiveText(LiveText("my secret".into()));
    assert!(!format!("{e:?}").contains("secret"));
}

#[test]
fn live_words_that_stop_leave_the_bars_and_the_recording() {
    let mut t = live(DictationLive::Preview);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    words(&mut t, "hello");
    words(&mut t, "");
    assert_eq!(t.flow.live_words(), None);
    assert_eq!(t.flow.phase(), Phase::Listening);
    t.key(Input::TriggerUp);
    assert!(t.env.has(&Call::Send(1, 44 + 32_000)));
}

#[test]
fn live_words_wait_for_the_dictations_the_daemon_still_has() {
    let mut t = live(DictationLive::Preview);
    t.dictate();
    assert_eq!(t.env.live_after, Some(0), "nothing before it");
    t.env.queue_full = true;
    t.dictate();
    assert_eq!(t.env.live_after, Some(1));
    t.dictate();
    assert_eq!(
        t.env.live_after,
        Some(1),
        "the refused one is never answered"
    );
}

#[test]
fn a_dropped_recording_leaves_no_words_behind() {
    let mut t = live(DictationLive::Preview);
    t.key(Input::TriggerDown);
    t.wait(TAP);
    words(&mut t, "my secret");
    t.key(Input::SessionLost);
    assert!(t.env.has(&Call::MicDiscard));
    assert!(t.flow.words.is_empty() && t.flow.words.capacity() == 0);
}

#[test]
fn a_mic_that_sends_only_zeros_is_called_muted_and_nothing_is_sent() {
    let mut t = T::new(true);
    t.env.samples = Ok(vec![0; 16_000]);
    t.dictate();
    assert_eq!(t.flow.phase(), Phase::Failed(Failure::Mic(MicError::Muted)));
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

#[test]
fn a_mic_that_sends_nothing_is_called_no_sound() {
    let mut t = T::new(true);
    t.env.samples = Ok(Vec::new());
    t.dictate();
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Mic(MicError::NoSound))
    );
}

#[test]
fn a_quiet_room_is_still_sent_for_transcription() {
    let mut t = T::new(true);
    let mut room = vec![0_i16; 16_000];
    room[8_000] = 1;
    t.env.samples = Ok(room);
    t.dictate();
    assert!(t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}

#[test]
fn a_recording_that_is_not_sent_ends_its_live_words() {
    for samples in [vec![0_i16; 16_000], Vec::new()] {
        let mut t = live(DictationLive::Preview);
        t.env.samples = Ok(samples);
        t.dictate();
        assert!(t.env.has(&Call::LiveDrop), "else they hold the engine");
        assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
    }
}

#[test]
fn a_mic_lost_in_tap_mode_after_only_silence_fails_once_with_the_real_reason() {
    let mut t = tapping();
    tap(&mut t);
    t.env.samples = Ok(vec![0; 8_000]);
    t.ev(Event::MicFailed(MicError::Disconnected));
    assert_eq!(t.env.sounds(), vec![Sound::Start, Sound::Fail], "once");
    assert_eq!(
        t.flow.phase(),
        Phase::Failed(Failure::Mic(MicError::Disconnected))
    );
    assert!(!t.env.calls.iter().any(|c| matches!(c, Call::Send(..))));
}
