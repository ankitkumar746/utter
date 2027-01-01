//! Pressing keys for utter (⌘V; ⌘Z only to take a dictation back), from a private event
//! source (so the user's own modifier keys do not mix in), and the permission it needs. The
//! V and Z keys are the ones that type "v" and "z" with ⌘ in the current layout, else their
//! QWERTY positions.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

use super::app_access;
use crate::other_app::{App, OWN_ID};
use crate::output::{Key, Poster, Press, Reach};

/// The V and Z keys' QWERTY positions (kVK_ANSI_V, kVK_ANSI_Z), when the layout cannot tell.
const KEY_V: u16 = 9;
const KEY_Z: u16 = 6;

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
        let own = front.as_ref().is_some_and(|app| {
            let id = app.bundleIdentifier().map(|id| id.to_string());
            id.as_deref() == Some(OWN_ID) && app.processIdentifier() != own_pid()
        });
        let reach = reach.or_own_window(own);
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

    fn press(&self, key: Key) -> Press {
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) else {
            return Press::Refused;
        };
        let (letter, qwerty) = match key {
            Key::Paste => ('v', KEY_V),
            Key::Undo => ('z', KEY_Z),
        };
        let code = objc2::MainThreadMarker::new()
            .and_then(|main| super::keyboard_layout::with_command(main, letter, qwerty))
            .unwrap_or(qwerty);
        let (Ok(down), Ok(up)) = (
            CGEvent::new_keyboard_event(source.clone(), code, true),
            CGEvent::new_keyboard_event(source, code, false),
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
            Reach::OwnWindow if key == Key::Paste => {
                super::window::ask_to_paste();
                self.went.replace(Some(Went::Sent(None)));
                return Press::Asked;
            }
            Reach::OwnWindow => return Press::NotAllowed,
            Reach::No => {
                // The user moved to another app just now.
                if key == Key::Paste {
                    self.went.replace(Some(Went::NotIn(app)));
                }
                return Press::NotAllowed;
            }
        };
        down.post(to);
        up.post(to);
        if key == Key::Paste {
            self.went.replace(Some(Went::Sent(app)));
        }
        Press::Sent
    }
}

fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(-1)
}

/// Asks macOS for permission to press keys (shows its prompt once).
pub fn request_access() -> bool {
    objc2_core_graphics::CGRequestPostEventAccess()
}
