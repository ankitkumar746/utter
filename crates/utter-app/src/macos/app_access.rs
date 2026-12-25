//! Which apps macOS lets utter press ⌘V in. Since macOS 27.3 a user can allow utter in
//! chosen apps only ("Choose Apps"); the older check (`CGPreflightPostEventAccess`) then
//! still says no. Apple's call for one app has no safe binding, so this is one of the few
//! files allowed unsafe code (see `crates/utter/tests/no_unsafe.rs`; the user's call,
//! 2026-12-24). It only asks macOS; it never shows a window and reads nothing of the app.
//! On an older macOS, or if anything is missing, the answer is no.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;

use objc2_foundation::{NSDictionary, NSString};

/// dlsym's RTLD_DEFAULT: look in everything already loaded.
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
/// The option that names the app (macOS 27.3 and later).
const TARGET_OPTION: &CStr = c"kAXTrustedCheckOptionTargetBundleIdentifier";

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Apple's name for the option, or `None` before macOS 27.3. Looked up while running:
/// linking to it would stop utter from starting on an older macOS.
/// Looked up once: it cannot change while utter runs (what the user allows can, and is
/// asked each time).
fn target_option() -> Option<&'static NSString> {
    static ADDRESS: OnceLock<usize> = OnceLock::new();
    // SAFETY: the handle is dlsym's own constant and the name is a C string literal.
    let address = *ADDRESS
        .get_or_init(|| unsafe { dlsym(RTLD_DEFAULT, TARGET_OPTION.as_ptr()) }.expose_provenance());
    if address == 0 {
        return None;
    }
    let symbol = std::ptr::with_exposed_provenance::<*const NSString>(address);
    // SAFETY: the symbol is Apple's `CFStringRef const` (AXUIElement.h): a pointer to one
    // constant string pointer, set before the framework's code can run, never changed or
    // freed. CFString and NSString are the same object (toll-free bridged).
    unsafe { symbol.read().as_ref() }
}

/// Whether this macOS lets the user allow utter app by app (27.3 and later).
pub fn available() -> bool {
    target_option().is_some()
}

/// Whether utter may press keys in at least one app chosen by the user.
pub fn some_app() -> bool {
    // SAFETY: no arguments; asks only, never prompts.
    available() && unsafe { AXIsProcessTrusted() } != 0
}

/// Whether utter may press keys in the app with this bundle ID.
pub fn this_app(bundle_id: &NSString) -> bool {
    let Some(option) = target_option() else {
        return false;
    };
    let options = NSDictionary::<NSString, NSString>::from_slices(&[option], &[bundle_id]);
    // SAFETY: `options` is a live NSDictionary (toll-free bridged to CFDictionary) for the
    // whole call; its one key is Apple's own and its value a string, as the header asks.
    // Without the prompt option macOS shows nothing.
    unsafe { AXIsProcessTrustedWithOptions((&raw const *options).cast()) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only looks the name up; asks macOS nothing about permissions.
    #[test]
    fn the_option_is_found_exactly_when_macos_has_it() {
        let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
        let has_it = (v.majorVersion, v.minorVersion) >= (27, 3);
        assert_eq!(target_option().is_some(), has_it);
        assert!(target_option().is_none_or(|name| !name.is_empty()));
    }
}
