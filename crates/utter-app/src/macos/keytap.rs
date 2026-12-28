//! The key tap: listen-only, for modifier changes, on its own thread for utter's whole
//! life. utter has no tap for ordinary keys: whether one was pressed comes from macOS's
//! counts of key presses and clicks (`session::counts`), never which.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use core_foundation::runloop::CFRunLoop;
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CallbackResult, EventField,
};

use utter_core::config::DictationKey;

use crate::keys::{TapEvent, by_user, classify};
use crate::ptt::{Counts, Input};

/// Re-creations of a disabled tap before giving up.
const MAX_RESTARTS: u32 = 20;
/// A tap that ran this long is healthy: its re-creation count starts again.
const HEALTHY: Duration = Duration::from_secs(60);
/// Where inputs go, with macOS's counts then (called on the tap's thread).
pub type Sink = Arc<dyn Fn(Input, Counts) + Send + Sync>;

/// The trigger key in use, shared with the tap's and the watch's threads.
#[derive(Debug, Clone)]
pub struct TriggerKey(Arc<AtomicU8>);

impl TriggerKey {
    /// Starts as `key`.
    pub fn new(key: DictationKey) -> TriggerKey {
        let shared = TriggerKey(Arc::new(AtomicU8::new(0)));
        shared.set(key);
        shared
    }

    /// The key now.
    pub fn get(&self) -> DictationKey {
        let i = usize::from(self.0.load(Ordering::SeqCst));
        DictationKey::ALL
            .get(i)
            .copied()
            .unwrap_or(DictationKey::RightOption)
    }

    /// Changes it (between dictations only: the old key's release would be missed).
    pub fn set(&self, key: DictationKey) {
        let i = DictationKey::ALL.iter().position(|k| *k == key);
        let i = i.and_then(|i| u8::try_from(i).ok()).unwrap_or(0);
        self.0.store(i, Ordering::SeqCst);
    }
}

/// Why the key tap stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapError {
    /// macOS refused the tap (no Input Monitoring permission).
    Refused,
    /// It was switched off more than 20 times.
    TooManyRestarts,
}

fn tap_event(ty: CGEventType, event: &CGEvent) -> Option<TapEvent> {
    match ty {
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            Some(TapEvent::Disabled)
        }
        CGEventType::FlagsChanged => Some(TapEvent::FlagsChanged {
            keycode: event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
            flags: event.get_flags().bits(),
            source_pid: event.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID),
        }),
        _ => None,
    }
}

/// Starts the tap's thread; `key` is the trigger now. Fails at once if macOS refuses the
/// tap; `on_stop` is called if it later gives up.
pub fn start(
    key: TriggerKey,
    sink: Sink,
    on_stop: impl FnOnce(TapError) + Send + 'static,
) -> Result<(), TapError> {
    let (started_tx, started_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("utter-keytap".into())
        .spawn(move || flags_thread(key, sink, started_tx, on_stop))
        .map_err(|_| TapError::Refused)?;
    match started_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(true) => Ok(()),
        _ => Err(TapError::Refused),
    }
}

fn flags_thread(
    key: TriggerKey,
    sink: Sink,
    started: mpsc::Sender<bool>,
    on_stop: impl FnOnce(TapError),
) {
    let mut restarts = 0;
    let before = Cell::new(false);
    loop {
        let began = std::time::Instant::now();
        let result = CGEventTap::with_enabled(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            vec![CGEventType::FlagsChanged],
            |_proxy, ty, event| {
                let inputs = tap_event(ty, event).map(|e| classify(e, key.get()));
                for input in inputs.unwrap_or_default() {
                    let input = match input {
                        // A program's Control may be in the flags of a real key's event.
                        Input::Control(down) => {
                            let down = by_user(down, super::session::control(), before.get());
                            before.set(down);
                            Input::Control(down)
                        }
                        input => input,
                    };
                    sink(input, super::session::counts());
                    if input == Input::TapDisabled {
                        // Ends this run loop; the loop below makes a fresh tap.
                        CFRunLoop::get_current().stop();
                    }
                }
                CallbackResult::Keep
            },
            || {
                let _ = started.send(true);
                CFRunLoop::run_current();
            },
        );
        if result.is_err() {
            let _ = started.send(false);
            if restarts > 0 {
                on_stop(TapError::Refused);
            }
            return;
        }
        if began.elapsed() >= HEALTHY {
            restarts = 0;
        }
        restarts += 1;
        if restarts > MAX_RESTARTS {
            on_stop(TapError::TooManyRestarts);
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_trigger_key_holds_every_choice() {
        let shared = TriggerKey::new(DictationKey::Fn);
        assert_eq!(shared.get(), DictationKey::Fn);
        let other = shared.clone();
        for key in DictationKey::ALL {
            other.set(key);
            assert_eq!(shared.get(), key);
        }
    }
}
