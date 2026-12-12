//! Pressing ⌘V for utter, from a private event source (so the user's own modifier keys
//! do not mix in), and the Accessibility permission it needs.

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

use crate::output::Poster;

/// The V key's position (kVK_ANSI_V).
const KEY_V: u16 = 9;

/// Posts keys.
#[derive(Debug, Default)]
pub struct Keys;

impl Poster for Keys {
    fn may_post(&self) -> bool {
        objc2_core_graphics::CGPreflightPostEventAccess()
    }

    fn command_v(&self) -> bool {
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) else {
            return false;
        };
        let (Ok(down), Ok(up)) = (
            CGEvent::new_keyboard_event(source.clone(), KEY_V, true),
            CGEvent::new_keyboard_event(source, KEY_V, false),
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
