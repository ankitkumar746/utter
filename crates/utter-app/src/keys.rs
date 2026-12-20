//! What a key-tap event means for dictation. Pure, so the rules are tested without a tap.
//! The tap sees modifier keys only; this looks at the trigger key, and for the other
//! modifiers only at whether one went down.

use utter_core::config::DictationKey;

use crate::ptt::Input;

/// Every modifier key: its code and the flags bit macOS sets while it is down (the
/// left/right bits are IOKit's NX_DEVICE masks; Fn has one bit). Caps Lock is left out.
const MODIFIERS: [(i64, u64); 9] = [
    (54, 0x10),   // Right Command
    (55, 0x08),   // Left Command
    (56, 0x02),   // Left Shift
    (58, 0x20),   // Left Option
    (59, 0x01),   // Left Control
    (60, 0x04),   // Right Shift
    (61, 0x40),   // Right Option
    (62, 0x2000), // Right Control
    (63, FN_BIT), // Fn
];
/// Fn's bit. macOS also sets it while an arrow key is down.
const FN_BIT: u64 = 0x80_0000;

/// The trigger key's code and flags bit.
fn code_and_bit(key: DictationKey) -> (i64, u64) {
    match key {
        DictationKey::RightOption => (61, 0x40),
        DictationKey::RightCommand => (54, 0x10),
        DictationKey::Fn => (63, FN_BIT),
        DictationKey::LeftOption => (58, 0x20),
    }
}

/// An event from the key tap, reduced to what the rules need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapEvent {
    /// A modifier changed.
    FlagsChanged {
        /// The key's code.
        keycode: i64,
        /// The event's flags.
        flags: u64,
        /// The process that posted it (0 for the keyboard).
        source_pid: i64,
    },
    /// macOS switched the tap off.
    Disabled,
}

/// The input for `event` with trigger `key`, or `None` to ignore it. Events posted by
/// programs are ignored (utter's own ⌘V included): a filter for well-behaved tools, not
/// a security boundary.
pub fn classify(event: TapEvent, key: DictationKey) -> Option<Input> {
    let (keycode, flags) = match event {
        TapEvent::Disabled => return Some(Input::TapDisabled),
        TapEvent::FlagsChanged { source_pid, .. } if source_pid != 0 => return None,
        TapEvent::FlagsChanged { keycode, flags, .. } => (keycode, flags),
    };
    let (trigger, bit) = code_and_bit(key);
    if keycode == trigger {
        return Some(if flags & bit != 0 {
            Input::TriggerDown
        } else {
            Input::TriggerUp
        });
    }
    MODIFIERS
        .iter()
        .any(|&(code, bit)| code == keycode && flags & bit != 0)
        .then_some(Input::OtherKey)
}

/// Whether the session's flags say the trigger `key` is held (the watchdog's check). An
/// arrow key also reads as Fn held: better to notice a missed release late than to cut a
/// dictation short.
pub fn held(flags: u64, key: DictationKey) -> bool {
    let (_, bit) = code_and_bit(key);
    flags & bit != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTION: u64 = 0x0008_0000;
    const COMMAND: u64 = 0x0010_0000;

    fn flags(key: DictationKey, keycode: i64, flags: u64, source_pid: i64) -> Option<Input> {
        classify(
            TapEvent::FlagsChanged {
                keycode,
                flags,
                source_pid,
            },
            key,
        )
    }

    /// Each trigger with its key code and the flags measured on a Mac (2026-12-19; Left
    /// Option's are from IOKit's header).
    const ROWS: [(DictationKey, i64, u64); 4] = [
        (DictationKey::RightOption, 61, 0x80140),
        (DictationKey::RightCommand, 54, 0x10_0110),
        (DictationKey::Fn, 63, 0x80_0100),
        (DictationKey::LeftOption, 58, 0x80120),
    ];

    #[test]
    fn each_trigger_goes_down_and_up() {
        for (key, code, down) in ROWS {
            assert_eq!(
                flags(key, code, down, 0),
                Some(Input::TriggerDown),
                "{key:?}"
            );
            assert_eq!(
                flags(key, code, 0x100, 0),
                Some(Input::TriggerUp),
                "{key:?}"
            );
            assert!(held(down, key), "{key:?}");
            assert!(!held(0x100, key), "{key:?}");
        }
    }

    #[test]
    fn only_the_chosen_key_is_the_trigger() {
        for (key, ..) in ROWS {
            for (other, code, down) in ROWS {
                if other != key {
                    assert_eq!(flags(key, code, down, 0), Some(Input::OtherKey));
                    assert_eq!(flags(key, code, 0x100, 0), None, "its release is nothing");
                    assert!(!held(down, key), "{key:?} is not {other:?}");
                }
            }
        }
    }

    #[test]
    fn the_same_key_on_the_other_side_still_held_does_not_hide_the_release() {
        assert_eq!(
            flags(DictationKey::RightOption, 61, OPTION | 0x20, 0),
            Some(Input::TriggerUp)
        );
        assert_eq!(
            flags(DictationKey::RightCommand, 54, COMMAND | 0x08, 0),
            Some(Input::TriggerUp)
        );
    }

    #[test]
    fn another_modifier_joining_is_another_key_and_caps_lock_is_not() {
        let right = DictationKey::RightOption;
        assert_eq!(flags(right, 56, 0x40 | 0x02, 0), Some(Input::OtherKey));
        assert_eq!(flags(right, 56, 0x40, 0), None, "shift let go");
        assert_eq!(flags(right, 57, 0x1_0000, 0), None, "caps lock");
    }

    #[test]
    fn a_trigger_without_its_marker_never_starts_dictation() {
        assert_eq!(
            flags(DictationKey::RightOption, 61, OPTION, 0),
            Some(Input::TriggerUp)
        );
    }

    #[test]
    fn events_posted_by_programs_are_ignored() {
        for (key, code, down) in ROWS {
            assert_eq!(flags(key, code, down, 4242), None);
        }
    }

    #[test]
    fn a_disabled_tap_is_reported() {
        assert_eq!(
            classify(TapEvent::Disabled, DictationKey::Fn),
            Some(Input::TapDisabled)
        );
    }

    #[test]
    fn an_arrow_key_pressed_while_fn_is_held_does_not_end_the_hold() {
        // Measured: arrow keys set 0xa00100, so Fn's state is unknown then.
        assert!(held(0xa0_0100, DictationKey::Fn));
    }
}
