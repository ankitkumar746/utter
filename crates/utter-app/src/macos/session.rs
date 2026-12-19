//! The login session as macOS's window server sees it, and the watch that tells
//! push-to-talk when a hold was cut off (key let go unseen, screen locked, another user,
//! sleep).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use objc2::runtime::AnyObject;
use objc2_core_foundation::CFType;
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

use super::keytap::TriggerKey;
use crate::keys::held;
use crate::ptt::Input;

/// The watch's period during a hold.
const HELD_PERIOD: Duration = Duration::from_millis(50);
/// Its period otherwise.
const IDLE_PERIOD: Duration = Duration::from_secs(1);
/// A wall-clock jump this much larger than the monotonic clock's means the Mac slept.
const SLEEP_GAP: Duration = Duration::from_secs(2);

/// Whether this process has a window server session to draw a menu bar icon in (not
/// over SSH, not before login).
pub fn has_window_server() -> bool {
    objc2_core_graphics::CGSessionCopyCurrentDictionary().is_some()
}

/// The session as read now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    /// The screen is locked.
    pub locked: bool,
    /// This user's session is the one on screen.
    pub on_console: bool,
    /// A password field has focus (secure input is on).
    pub secure_input: bool,
}

/// Reads the session dictionary (no session: locked, not on console).
pub fn session() -> Session {
    let away = Session {
        locked: true,
        on_console: false,
        secure_input: false,
    };
    let Some(dict) = objc2_core_graphics::CGSessionCopyCurrentDictionary() else {
        return away;
    };
    // CFDictionary -> CFType -> AnyObject are safe steps; the checked cast relies on
    // CFDictionary being toll-free bridged to NSDictionary.
    let cf: &CFType = (*dict).as_ref();
    let object: &AnyObject = cf.as_ref();
    let Some(dict) = object.downcast_ref::<NSDictionary>() else {
        return away;
    };
    let number = |key: &str| {
        dict.objectForKey(&NSString::from_str(key))
            .and_then(|v| v.downcast_ref::<NSNumber>().map(|n| n.longLongValue()))
    };
    Session {
        // Present only while locked (undocumented key).
        locked: number("CGSSessionScreenIsLocked").is_some_and(|v| v != 0),
        // kCGSessionOnConsoleKey (CGSession.h).
        on_console: number("kCGSSessionOnConsoleKey").is_some_and(|v| v != 0),
        // The process holding secure input, present while it is on (undocumented key).
        secure_input: number("kCGSSessionSecureInputPID").is_some_and(|v| v != 0),
    }
}

/// Whether the session's flags say the trigger key is down.
fn key_held(key: &TriggerKey) -> bool {
    let flags = CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).0;
    held(flags, key.get())
}

/// macOS's running count of key presses on the keyboard: a number only, never which key.
/// Modifier keys do not count. It needs no permission.
pub fn key_presses() -> u32 {
    CGEventSource::counter_for_event_type(
        CGEventSourceStateID::HIDSystemState,
        CGEventType::KeyDown,
    )
}

/// Starts the watch. While `active` (a hold is on) it sends `Tick` every 50 ms, and
/// `SessionLost` or `KeyNotHeld` when the hold was cut off (session first, so a lock that
/// also let the key go discards rather than transcribes).
/// Returns the thread, to `unpark` when a hold starts (so the idle 1 s sleep does not
/// delay the first Tick).
pub fn watch(
    active: Arc<AtomicBool>,
    key: TriggerKey,
    sink: impl Fn(Input, u32) + Send + 'static,
) -> Option<std::thread::Thread> {
    std::thread::Builder::new()
        .name("utter-watch".into())
        .spawn(move || {
            let mut last = (Instant::now(), SystemTime::now());
            loop {
                let held = active.load(Ordering::SeqCst);
                std::thread::park_timeout(if held { HELD_PERIOD } else { IDLE_PERIOD });
                let now = (Instant::now(), SystemTime::now());
                let mono = now.0 - last.0;
                let wall = now.1.duration_since(last.1).unwrap_or_default();
                let slept = wall > mono + SLEEP_GAP;
                last = now;
                if !active.load(Ordering::SeqCst) {
                    continue;
                }
                let s = session();
                let presses = key_presses();
                if slept || s.locked || !s.on_console {
                    sink(Input::SessionLost, presses);
                } else if !key_held(&key) {
                    sink(Input::KeyNotHeld, presses);
                }
                sink(Input::Tick, presses);
            }
        })
        .ok()
        .map(|h| h.thread().clone())
}
