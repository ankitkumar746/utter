//! Which key types "v" or "z" while ⌘ is held in the current keyboard layout, so utter's ⌘V
//! pastes (and its ⌘Z undoes) on Dvorak, Colemak, German and other layouts too (the user's
//! call; Handy does the same). The answer comes from Carbon's layout data, which has no safe binding: this
//! is one of the few files allowed unsafe code (see `crates/utter/tests/no_unsafe.rs`).
//! Each call is commented with why it is sound. Anything unexpected gives `None`, and
//! the caller presses the key in the QWERTY position instead.

#![allow(unsafe_code)]

use std::ffi::c_void;

/// How many virtual key codes are tried.
const KEYCODES: u16 = 128;
/// UCKeyTranslate's kUCKeyActionDisplay.
const ACTION_DISPLAY: u16 = 3;
/// kUCKeyTranslateNoDeadKeysMask.
const NO_DEAD_KEYS: u32 = 1;
/// Carbon's cmdKey (bit 8), shifted right by 8 as UCKeyTranslate wants it.
const COMMAND: u32 = 1;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn LMGetKbdType() -> u8;
    #[allow(clippy::too_many_arguments)]
    fn UCKeyTranslate(
        layout: *const u8,
        keycode: u16,
        action: u16,
        modifiers: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        actual_length: *mut usize,
        chars: *mut u16,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFRelease(object: *const c_void);
}

/// The current layout's input source, released when dropped.
struct Source(*const c_void);

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from a TIS…Copy… function (we own one reference) and is
        // not null (checked before a `Source` is made); it is released exactly once.
        unsafe { CFRelease(self.0) }
    }
}

/// The key code that types `letter` with ⌘ in the current layout, if macOS can tell;
/// `qwerty`: where it is in QWERTY, tried first. Main thread only (Carbon's text input
/// functions expect it).
pub fn with_command(_main: objc2::MainThreadMarker, letter: char, qwerty: u16) -> Option<u16> {
    // SAFETY: no arguments; returns a new reference (Copy rule) or null.
    let source = unsafe { TISCopyCurrentKeyboardLayoutInputSource() };
    if source.is_null() {
        return None;
    }
    let source = Source(source);
    // SAFETY: `source.0` is a live input source; the key is Carbon's own constant, read
    // once. The result is borrowed from `source` (Get rule), which outlives every use
    // of it below; it may be null (no Unicode layout data).
    let data = unsafe { TISGetInputSourceProperty(source.0, kTISPropertyUnicodeKeyLayoutData) };
    if data.is_null() {
        return None;
    }
    // SAFETY: `data` is a CFData kept alive by `source`; the pointer is valid while
    // `source` lives, which is to the end of this function.
    let layout = unsafe { CFDataGetBytePtr(data) };
    if layout.is_null() {
        return None;
    }
    // SAFETY: no arguments; returns the physical keyboard type.
    let keyboard_type = u32::from(unsafe { LMGetKbdType() });
    find_keycode(letter, qwerty, |keycode| {
        let mut dead = 0u32;
        let mut chars = [0u16; 4];
        let mut length = 0usize;
        // SAFETY: `layout` points to UCKeyboardLayout data kept alive by `source`; every
        // out pointer is to a local of the stated size, and `max_length` is `chars`'
        // real length, so nothing is written past it.
        let status = unsafe {
            UCKeyTranslate(
                layout,
                keycode,
                ACTION_DISPLAY,
                COMMAND,
                keyboard_type,
                NO_DEAD_KEYS,
                &mut dead,
                chars.len(),
                &mut length,
                chars.as_mut_ptr(),
            )
        };
        (status == 0 && length == 1).then(|| char::from_u32(u32::from(chars[0])))?
    })
}

/// The first key code (`qwerty` first) for which `types` gives `letter`.
fn find_keycode(letter: char, qwerty: u16, types: impl Fn(u16) -> Option<char>) -> Option<u16> {
    std::iter::once(qwerty)
        .chain((0..KEYCODES).filter(|&k| k != qwerty))
        .find(|&k| types(k).is_some_and(|c| c.eq_ignore_ascii_case(&letter)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwerty_keeps_the_usual_key() {
        assert_eq!(find_keycode('v', 9, |k| (k == 9).then_some('v')), Some(9));
    }

    #[test]
    fn dvorak_finds_where_v_moved() {
        // Dvorak's V is at QWERTY's period key (47); QWERTY's V position types "k".
        let dvorak = |k: u16| match k {
            9 => Some('k'),
            47 => Some('v'),
            _ => Some('x'),
        };
        assert_eq!(find_keycode('v', 9, dvorak), Some(47));
    }

    #[test]
    fn german_finds_where_z_moved() {
        // German swaps Y (16) and Z (6).
        let german = |k: u16| match k {
            6 => Some('y'),
            16 => Some('z'),
            _ => Some('x'),
        };
        assert_eq!(find_keycode('z', 6, german), Some(16));
    }

    #[test]
    fn no_v_anywhere_gives_none() {
        assert_eq!(find_keycode('v', 9, |_| Some('ж')), None);
    }

    #[test]
    fn the_current_layout_answers_with_a_real_key_code() {
        // Reads the layout only: no prompt, no key pressed. Test threads are not the
        // main thread, so this runs only when the harness happens to use it.
        let Some(main) = objc2::MainThreadMarker::new() else {
            return;
        };
        let key = with_command(main, 'v', 9);
        eprintln!("this Mac's ⌘V key: {key:?}");
        assert!(key.is_none_or(|k| k < KEYCODES));
    }
}
