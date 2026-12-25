//! The other process of utter.app: the one with the window, found by its Dock icon.

use objc2::rc::Retained;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication};
use objc2_foundation::NSString;

/// The windows of utter that are open. Of utter's processes only the one with the window has
/// a Dock icon ("regular").
pub fn open_ones() -> Vec<Retained<NSRunningApplication>> {
    let id = NSString::from_str("local.utter");
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&id)
        .iter()
        .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .collect()
}

/// Closes utter's window if it is open, as its own Close does: a number still being typed is
/// saved first.
pub fn close() {
    for open in open_ones() {
        if !open.terminate() {
            eprintln!("utter: the window could not be closed");
        }
    }
}
