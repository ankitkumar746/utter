//! Pressing ⌘V for utter, from a private event source (so the user's own modifier keys
//! do not mix in), and the permission it needs. The V key is the one that types "v" with
//! ⌘ in the current layout, else the QWERTY V position.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

use super::app_access;
use crate::other_app::App;
use crate::output::{Poster, Press, Reach};

/// The V key's QWERTY position (kVK_ANSI_V), when the layout cannot tell.
const KEY_V: u16 = 9;

/// Whether utter asked macOS for permission to press keys in this run.
static ASKED: AtomicBool = AtomicBool::new(false);

/// What became of a paste, for the menu and the offer to add the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Went {
    /// ⌘V was sent. With the app in front, if the user chose it ("Choose Apps").
    Sent(Option<App>),
    /// utter may not press keys in this app (`None`: no app utter could offer to add).
    NotIn(Option<App>),
}

/// Posts keys.
#[derive(Debug, Default)]
pub struct Keys {
    went: RefCell<Option<Went>>,
}

impl Keys {
    /// What became of the last paste, once.
    pub fn take_went(&self) -> Option<Went> {
        self.went.take()
    }

    /// Where utter may press keys now. Asked for each paste: the user can change it any
    /// time. With the app in front, unless the answer is everywhere.
    fn reach() -> (Reach, Option<App>) {
        let mut front = None;
        let reach = Reach::of(objc2_core_graphics::CGPreflightPostEventAccess(), || {
            front = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication();
            front
                .as_ref()
                .and_then(|app| app.bundleIdentifier())
                .is_some_and(|id| app_access::this_app(&id))
        });
        let app = front.and_then(|app| {
            let name = app.localizedName().map(|n| n.to_string());
            App::new(
                &app.bundleIdentifier()?.to_string(),
                &name.unwrap_or_default(),
            )
        });
        (reach, app)
    }
}

impl Poster for Keys {
    fn may_post(&self) -> bool {
        let (reach, app) = Self::reach();
        if reach != Reach::No {
            return true;
        }
        self.went.replace(Some(Went::NotIn(app)));
        // The first time typing is needed: macOS's prompt, once per run. This dictation
        // goes to the clipboard; the next ones are typed once access is given. Not when
        // the user chose some apps and this is not one of them.
        if !app_access::some_app() && !ASKED.swap(true, Ordering::SeqCst) {
            request_access();
        }
        false
    }

    fn command_v(&self) -> Press {
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) else {
            return Press::Refused;
        };
        let key = objc2::MainThreadMarker::new()
            .and_then(super::keyboard_layout::command_v)
            .unwrap_or(KEY_V);
        let (Ok(down), Ok(up)) = (
            CGEvent::new_keyboard_event(source.clone(), key, true),
            CGEvent::new_keyboard_event(source, key, false),
        ) else {
            return Press::Refused;
        };
        down.set_flags(CGEventFlags::CGEventFlagCommand);
        up.set_flags(CGEventFlags::CGEventFlagCommand);
        // Saving the clipboard can take a moment, and focus may have moved meanwhile.
        if !super::session::session().may_paste() {
            return Press::Refused;
        }
        // Keys sent the usual way (HID) never reach an app allowed by "Choose Apps"; sent
        // to the login session they do (device test, 2026-12-24).
        let (reach, app) = Self::reach();
        let to = match reach {
            Reach::Everywhere => CGEventTapLocation::HID,
            Reach::ThisApp => CGEventTapLocation::Session,
            Reach::No => {
                // The user moved to another app just now.
                self.went.replace(Some(Went::NotIn(app)));
                return Press::NotAllowed;
            }
        };
        down.post(to);
        up.post(to);
        self.went.replace(Some(Went::Sent(app)));
        Press::Sent
    }
}

/// Asks macOS for permission to press keys (shows its prompt once).
pub fn request_access() -> bool {
    objc2_core_graphics::CGRequestPostEventAccess()
}
