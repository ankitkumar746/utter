//! Two small windows: before "Paste live" is turned on, and the offer to let utter paste
//! in one more app. The second one runs in a short-lived process of its own, so a
//! dictation never waits for it.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication,
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSControlStateValueOn,
    NSFloatingWindowLevel, NSModalResponse, NSWindowCollectionBehavior, NSWorkspace,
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
    let alert = paste_alert(mtm);
    let answer = show(mtm, &alert);
    OPEN.store(false, Ordering::SeqCst);
    said_yes(&alert, answer, state_dir)
}

/// The question about "Paste live". utter's window shows the same one.
pub(super) fn paste_alert(mtm: MainThreadMarker) -> Retained<NSAlert> {
    let text = NSString::from_str;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&text("Paste the live words?"));
    alert.setInformativeText(&text(DictationLive::PASTE_WARNING));
    alert.addButtonWithTitle(&text("Turn On"));
    alert.addButtonWithTitle(&text("Cancel"));
    alert.setShowsSuppressionButton(true);
    if let Some(b) = alert.suppressionButton() {
        b.setTitle(&text("Don\u{2019}t show this again"));
    }
    alert
}

/// Whether `answer` to [`paste_alert`] was Turn On; if its box was ticked too, it is not
/// asked again.
pub(super) fn said_yes(alert: &NSAlert, answer: NSModalResponse, state_dir: &Path) -> bool {
    let yes = answer == NSAlertFirstButtonReturn;
    let never_again = alert
        .suppressionButton()
        .is_some_and(|b| b.state() == NSControlStateValueOn);
    if yes
        && never_again
        && let Err(e) = crate::live::turn_window_off(state_dir)
    {
        eprintln!("utter: the Paste live window will show again ({e})");
    }
    yes
}

/// Shows `alert` over every app and waits for the answer.
fn show(mtm: MainThreadMarker, alert: &NSAlert) -> NSModalResponse {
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
    answer
}

/// The offer's window is open.
static OFFER_OPEN: AtomicBool = AtomicBool::new(false);

/// How long an offer stays open without a click.
const UNANSWERED: Duration = Duration::from_secs(300);

/// Whether an offer is open now.
pub fn offer_open() -> bool {
    OFFER_OPEN.load(Ordering::SeqCst)
}

/// Offers to let utter paste in the app called `name`, without waiting: `answered` runs on
/// the main thread once the user clicked a button, with `None` if there was no window.
pub fn offer(name: &str, which: Offer, answered: impl FnOnce(Option<Answer>) + Send + 'static) {
    let Ok(exe) = std::env::current_exe() else {
        return answered(None);
    };
    if OFFER_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut window = Command::new(exe);
    window
        .arg("paste-offer")
        .arg(format!("--app={name}"))
        .args(match which {
            Offer::First => None,
            Offer::Last => Some("--last"),
            Offer::Again => Some("--again"),
        })
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    std::thread::spawn(move || {
        let code = window.spawn().ok().and_then(|mut child| {
            // Held open while waiting: it closes when utter stops, and so does the window.
            let _alive = child.stdin.take();
            child.wait().ok()?.code()
        });
        OFFER_OPEN.store(false, Ordering::SeqCst);
        let answer = Answer::from_code(code);
        dispatch2::DispatchQueue::main().exec_async(move || answered(answer));
    });
}

/// `utter paste-offer`: shows the window and waits for a click. It never takes the
/// keyboard: the user can press ⌘V and type on. It ends with the utter that opened it
/// (stdin closes), and counts as "Not Now" after [`UNANSWERED`]. `None` if it could not be
/// shown.
pub fn show_offer(words: &Words) -> Option<Answer> {
    let mtm = MainThreadMarker::new()?;
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        std::process::exit(1);
    });
    std::thread::spawn(|| {
        std::thread::sleep(UNANSWERED);
        let not_now = Answer {
            open: false,
            never: false,
        };
        std::process::exit(not_now.code().into());
    });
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
