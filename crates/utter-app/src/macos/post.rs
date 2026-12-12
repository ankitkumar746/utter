//! Pressing ⌘V for utter, from a private event source (so the user's own modifier keys
//! do not mix in), and the Accessibility permission it needs. The V key is the one that
//! types "v" with ⌘ in the current layout, else the QWERTY V position.

use std::sync::atomic::{AtomicBool, Ordering};

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

use crate::output::Poster;

/// The V key's QWERTY position (kVK_ANSI_V), when the layout cannot tell.
const KEY_V: u16 = 9;

/// Whether macOS's Accessibility prompt was shown in this run.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Posts keys.
#[derive(Debug, Default)]
pub struct Keys;

impl Poster for Keys {
    fn may_post(&self) -> bool {
        if objc2_core_graphics::CGPreflightPostEventAccess() {
            return true;
        }
        // The first time typing is needed: macOS's prompt, once per run. This dictation
        // goes to the clipboard; the next ones are typed once access is given.
        if !ASKED.swap(true, Ordering::SeqCst) {
            request_access();
        }
        false
    }

    fn command_v(&self) -> bool {
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) else {
            return false;
        };
        let key = objc2::MainThreadMarker::new()
            .and_then(super::keyboard_layout::command_v)
            .unwrap_or(KEY_V);
        let (Ok(down), Ok(up)) = (
            CGEvent::new_keyboard_event(source.clone(), key, true),
            CGEvent::new_keyboard_event(source, key, false),
        ) else {
            return false;
        };
        down.set_flags(CGEventFlags::CGEventFlagCommand);
        up.set_flags(CGEventFlags::CGEventFlagCommand);
        down.post(CGEventTapLocation::HID);
        up.post(CGEventTapLocation::HID);
        true
    }
}

/// Asks macOS for permission to press keys (shows its prompt once).
pub fn request_access() -> bool {
    objc2_core_graphics::CGRequestPostEventAccess()
}
