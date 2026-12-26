//! utter.app opened while utter runs already: macOS then starts no second copy, but tells the
//! running one, which opens utter's window. AppKit tells it through an Objective-C method,
//! which needs unsafe code.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationDelegate};
use objc2_foundation::{NSObject, NSObjectProtocol};

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and `Reopened` has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "UtterReopened"]
    struct Reopened;

    // SAFETY: NSObjectProtocol has no rules of its own.
    unsafe impl NSObjectProtocol for Reopened {}

    // SAFETY: the one method has the signature NSApplicationDelegate declares.
    unsafe impl NSApplicationDelegate for Reopened {
        // SAFETY: takes the application and a BOOL, and returns a BOOL, as declared.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _app: &NSApplication, _visible: bool) -> bool {
            super::tray::open_window(None);
            // Nothing is left for AppKit to do.
            false
        }
    }
);

/// From now on, opening utter.app opens utter's window. Once, on the main thread, before the
/// app runs.
pub fn listen(app: &NSApplication, mtm: MainThreadMarker) {
    // SAFETY: NSObject's plain initialiser, on an object just allocated.
    let reopened: Retained<Reopened> =
        unsafe { msg_send![super(Reopened::alloc(mtm).set_ivars(())), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*reopened)));
    // The app does not keep it, and needs it until the process ends.
    std::mem::forget(reopened);
}
