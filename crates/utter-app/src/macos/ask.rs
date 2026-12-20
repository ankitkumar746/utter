//! The window shown before "Paste live" is turned on. Main thread only.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationOptions,
    NSControlStateValueOn, NSFloatingWindowLevel, NSWorkspace,
};
use objc2_foundation::NSString;
use utter_core::config::DictationLive;

/// The window is open: a second one is not opened over it.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Asks whether to turn on "Paste live", unless the user turned this window off. Waits for
/// the answer. Call it from a menu action, not from a block on the main queue: while such
/// a block waits, no other one runs, and dictation would stand still behind the window.
pub fn paste_live(state_dir: &Path) -> bool {
    if crate::live::window_off(state_dir) {
        return true;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    if OPEN.swap(true, Ordering::SeqCst) {
        return false;
    }
    let (yes, never_again) = show(mtm);
    OPEN.store(false, Ordering::SeqCst);
    if yes
        && never_again
        && let Err(e) = crate::live::turn_window_off(state_dir)
    {
        eprintln!("utter: the Paste live window will show again ({e})");
    }
    yes
}

/// (Turn On was clicked, the checkbox was ticked).
fn show(mtm: MainThreadMarker) -> (bool, bool) {
    let text = NSString::from_str;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&text("Paste the live words?"));
    alert.setInformativeText(&text(DictationLive::PASTE_WARNING));
    alert.addButtonWithTitle(&text("Turn On"));
    alert.addButtonWithTitle(&text("Cancel"));
    alert.setShowsSuppressionButton(true);
    let never_again = alert.suppressionButton();
    if let Some(b) = &never_again {
        b.setTitle(&text("Don\u{2019}t show this again"));
    }
    alert.window().setLevel(NSFloatingWindowLevel);

    // utter has no windows of its own: the app in use gets the keyboard back after.
    let before = NSWorkspace::sharedWorkspace().frontmostApplication();
    #[allow(
        deprecated,
        reason = "activate() may be refused while another app is active"
    )]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let answer = alert.runModal();
    alert.window().orderOut(None);
    if let Some(app) = before {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
    (
        answer == NSAlertFirstButtonReturn,
        never_again.is_some_and(|b| b.state() == NSControlStateValueOn),
    )
}
