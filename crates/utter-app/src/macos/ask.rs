//! Two small windows: before "Paste live" is turned on, and the offer to let utter paste
//! in one more app. The second one runs in a short-lived process of its own, so a
//! dictation never waits for it.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication,
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSControlStateValueOn,
    NSFloatingWindowLevel, NSWindowCollectionBehavior, NSWorkspace,
};
use objc2_foundation::NSString;
use utter_core::config::DictationLive;

use crate::other_app::{Answer, Offer, Words};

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

/// The offer's window is open.
static OFFER_OPEN: AtomicBool = AtomicBool::new(false);

/// Whether an offer is open now.
pub fn offer_open() -> bool {
    OFFER_OPEN.load(Ordering::SeqCst)
}

/// Offers to let utter paste in the app called `name`, without waiting: `answered` runs on
/// the main thread once the user clicked a button.
pub fn offer(name: &str, which: Offer, answered: impl FnOnce(Answer) + Send + 'static) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if OFFER_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut window = Command::new(exe);
    window
        .arg("paste-offer")
        .arg(format!("--app={name}"))
        .args((which == Offer::Last).then_some("--last"))
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    std::thread::spawn(move || {
        let code = window.status().ok().and_then(|s| s.code());
        OFFER_OPEN.store(false, Ordering::SeqCst);
        if let Some(answer) = Answer::from_code(code) {
            dispatch2::DispatchQueue::main().exec_async(move || answered(answer));
        }
    });
}

/// `utter paste-offer`: shows the window and waits for a click. It never takes the
/// keyboard: the user can press ⌘V and type on. `None` if it could not be shown.
pub fn show_offer(words: &Words) -> Option<Answer> {
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let text = NSString::from_str;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&text(&words.title));
    alert.setInformativeText(&text(&words.text));
    alert.addButtonWithTitle(&text("Open Settings\u{2026}"));
    alert.addButtonWithTitle(&text("Not Now"));
    alert.setShowsSuppressionButton(true);
    let never = alert.suppressionButton();
    if let Some(b) = &never {
        b.setTitle(&text(&words.never));
    }
    let window = alert.window();
    window.setLevel(NSFloatingWindowLevel);
    // Over the app in use, also when that is full screen.
    window.setCollectionBehavior(NSWindowCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces.0
            | NSWindowCollectionBehavior::FullScreenAuxiliary.0,
    ));
    let clicked = alert.runModal();
    (clicked == NSAlertFirstButtonReturn || clicked == NSAlertSecondButtonReturn).then(|| Answer {
        open: clicked == NSAlertFirstButtonReturn,
        never: never.is_some_and(|b| b.state() == NSControlStateValueOn),
    })
}
