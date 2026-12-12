//! The key taps: a listen-only tap for modifier changes, on its own thread for utter's
//! whole life, and a KeyDown tap that exists only during the first second of a hold (so
//! utter never sees typing otherwise). Neither reads which character a key types.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use core_foundation::base::TCFType;
use core_foundation::runloop::CFRunLoop;
use core_foundation::string::CFString;
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CallbackResult, EventField,
};

use crate::keys::{TapEvent, classify};
use crate::ptt::Input;

/// Re-creations of a disabled tap before giving up.
const MAX_RESTARTS: u32 = 20;
/// A tap that ran this long is healthy: its re-creation count starts again.
const HEALTHY: Duration = Duration::from_secs(60);
/// How often the KeyDown tap's thread checks whether its window closed.
const GRACE_POLL: Duration = Duration::from_millis(50);

/// Where inputs go (called on the tap threads).
pub type Sink = Arc<dyn Fn(Input) + Send + Sync>;

/// Why the key tap stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapError {
    /// macOS refused the tap (no Input Monitoring permission).
    Refused,
    /// It was switched off more than 20 times.
    TooManyRestarts,
}

/// The running taps.
#[derive(Debug)]
pub struct KeyTap {
    grace: mpsc::Sender<u64>,
    window: Arc<AtomicU64>,
    next: AtomicU64,
}

impl KeyTap {
    /// Turns the KeyDown tap on (for one window) or off.
    pub fn grace(&self, on: bool) {
        if on {
            let id = self.next.fetch_add(1, Ordering::SeqCst);
            self.window.store(id, Ordering::SeqCst);
            let _ = self.grace.send(id);
        } else {
            self.window.store(0, Ordering::SeqCst);
        }
    }
}

fn tap_event(ty: CGEventType, event: &CGEvent) -> Option<TapEvent> {
    let pid = || event.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID);
    match ty {
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            Some(TapEvent::Disabled)
        }
        CGEventType::FlagsChanged => Some(TapEvent::FlagsChanged {
            keycode: event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
            flags: event.get_flags().bits(),
            source_pid: pid(),
        }),
        CGEventType::KeyDown => Some(TapEvent::KeyDown { source_pid: pid() }),
        _ => None,
    }
}

/// Starts both tap threads. Fails at once if macOS refuses the tap; `on_stop` is called
/// if it later gives up.
pub fn start(
    sink: Sink,
    on_stop: impl FnOnce(TapError) + Send + 'static,
) -> Result<KeyTap, TapError> {
    let (started_tx, started_rx) = mpsc::channel();
    let flags_sink = sink.clone();
    std::thread::Builder::new()
        .name("utter-keytap".into())
        .spawn(move || flags_thread(flags_sink, started_tx, on_stop))
        .map_err(|_| TapError::Refused)?;
    match started_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(true) => {}
        _ => return Err(TapError::Refused),
    }
    let (grace, grace_rx) = mpsc::channel();
    let window = Arc::new(AtomicU64::new(0));
    let thread_window = window.clone();
    std::thread::Builder::new()
        .name("utter-grace".into())
        .spawn(move || grace_thread(sink, grace_rx, thread_window))
        .map_err(|_| TapError::Refused)?;
    Ok(KeyTap {
        grace,
        window,
        next: AtomicU64::new(1),
    })
}

fn flags_thread(sink: Sink, started: mpsc::Sender<bool>, on_stop: impl FnOnce(TapError)) {
    let mut restarts = 0;
    loop {
        let began = std::time::Instant::now();
        let result = CGEventTap::with_enabled(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            vec![CGEventType::FlagsChanged],
            |_proxy, ty, event| {
                if let Some(input) = tap_event(ty, event).and_then(classify) {
                    sink(input);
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

fn grace_thread(sink: Sink, windows: mpsc::Receiver<u64>, window: Arc<AtomicU64>) {
    // kCFRunLoopDefaultMode's value (reading the constant itself is unsafe); run loops
    // match modes by their string.
    let mode = CFString::from_static_string("kCFRunLoopDefaultMode");
    for id in windows {
        if window.load(Ordering::SeqCst) != id {
            continue; // closed before this thread got to it
        }
        // The tap exists only inside this call: one at most, and none outside a window.
        let _ = CGEventTap::with_enabled(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            vec![CGEventType::KeyDown],
            |_proxy, ty, event| {
                if let Some(input) = tap_event(ty, event).and_then(classify)
                    && input == Input::OtherKey
                {
                    sink(input);
                }
                CallbackResult::Keep
            },
            || {
                while window.load(Ordering::SeqCst) == id {
                    CFRunLoop::run_in_mode(mode.as_concrete_TypeRef(), GRACE_POLL, false);
                }
            },
        );
    }
}
