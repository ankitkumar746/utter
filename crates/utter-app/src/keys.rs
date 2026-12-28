//! What a key-tap event means for dictation. Pure, so the rules are tested without a tap.
//! The tap sees modifier keys only; this looks at the trigger key, and for the other
//! modifiers only at whether one went down.

use utter_core::config::DictationKey;

use crate::ptt::{Input, Quick};

/// The modifier keys that can be the trigger, or another key: the code and the flags bit
/// macOS sets while it is down (the left/right bits are IOKit's NX_DEVICE masks; Fn has one
/// bit). Caps Lock is left out.
const MODIFIERS: [(i64, u64); 5] = [
    (54, 0x10),   // Right Command
    (55, 0x08),   // Left Command
    (58, 0x20),   // Left Option
    (61, 0x40),   // Right Option
    (63, FN_BIT), // Fn
];
/// Left and right Shift, and left and right Control: the code, and its own side's bit.
const QUICK_KEYS: [(i64, u64); 4] = [(56, 0x02), (60, 0x04), (59, 0x01), (62, 0x2000)];
/// The bits of either Shift, and of either Control: macOS's own, and one for each side.
const SHIFT_BITS: u64 = 0x2_0000 | 0x02 | 0x04;
const CONTROL_BITS: u64 = 0x4_0000 | 0x01 | 0x2000;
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

/// The inputs for `event` with trigger `key`, in order; none to ignore it. Events posted by
/// programs are ignored (utter's own ⌘V included): a filter for well-behaved tools, not
/// a security boundary.
pub fn classify(event: TapEvent, key: DictationKey) -> Vec<Input> {
    let (keycode, flags) = match event {
        TapEvent::Disabled => return vec![Input::TapDisabled],
        TapEvent::FlagsChanged { source_pid, .. } if source_pid != 0 => return vec![],
        TapEvent::FlagsChanged { keycode, flags, .. } => (keycode, flags),
    };
    let (trigger, bit) = code_and_bit(key);
    if keycode == trigger {
        let input = if flags & bit != 0 {
            Input::TriggerDown
        } else {
            Input::TriggerUp
        };
        return vec![Input::Quick(quick(flags)), input];
    }
    if let Some(&(_, side)) = QUICK_KEYS.iter().find(|&&(code, _)| code == keycode) {
        let down = quick(flags);
        let kind = if SHIFT_BITS & side != 0 {
            SHIFT_BITS
        } else {
            CONTROL_BITS
        };
        let sides = kind & 0xffff;
        // The second of two went down: told as let go and pressed, for it is a key pressed.
        if flags & sides == sides {
            return vec![Input::Quick(quick(flags & !kind)), Input::Quick(down)];
        }
        return vec![Input::Quick(down)];
    }
    let other = MODIFIERS
        .iter()
        .any(|&(code, bit)| code == keycode && flags & bit != 0);
    if other { vec![Input::OtherKey] } else { vec![] }
}

/// Which of Shift and Control `flags` say are down.
pub fn quick(flags: u64) -> Quick {
    Quick {
        shift: flags & SHIFT_BITS != 0,
        control: flags & CONTROL_BITS != 0,
    }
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
    /// Neither Shift nor Control.
    const UP: Input = Input::Quick(Quick {
        shift: false,
        control: false,
    });

    fn flags(key: DictationKey, keycode: i64, flags: u64, source_pid: i64) -> Vec<Input> {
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
                [UP, Input::TriggerDown],
                "{key:?}"
            );
            assert_eq!(
                flags(key, code, 0x100, 0),
                [UP, Input::TriggerUp],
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
                    assert_eq!(flags(key, code, down, 0), [Input::OtherKey]);
                    assert_eq!(flags(key, code, 0x100, 0), [], "its release is nothing");
                    assert!(!held(down, key), "{key:?} is not {other:?}");
                }
            }
        }
    }

    #[test]
    fn the_same_key_on_the_other_side_still_held_does_not_hide_the_release() {
        assert_eq!(
            flags(DictationKey::RightOption, 61, OPTION | 0x20, 0),
            [UP, Input::TriggerUp]
        );
        assert_eq!(
            flags(DictationKey::RightCommand, 54, COMMAND | 0x08, 0),
            [UP, Input::TriggerUp]
        );
    }

    #[test]
    fn shift_and_control_are_told_whenever_one_changes_and_with_the_trigger() {
        let right = DictationKey::RightOption;
        let told = |shift, control| Input::Quick(Quick { shift, control });
        for code in [56, 60] {
            assert_eq!(flags(right, code, 0x2_0142, 0), [told(true, false)]);
        }
        for code in [59, 62] {
            assert_eq!(flags(right, code, 0x4_0141, 0), [told(false, true)]);
        }
        assert_eq!(flags(right, 56, 0x40, 0), [UP], "shift let go");
        assert_eq!(
            flags(right, 56, 0x2_0144, 0),
            [told(true, false)],
            "the other shift is still down"
        );
        assert_eq!(
            flags(right, 60, 0x2_0146, 0),
            [UP, told(true, false)],
            "the other side joins"
        );
        assert_eq!(
            flags(right, 62, 0x6_2143, 0),
            [told(true, false), told(true, true)]
        );
        assert_eq!(
            flags(right, 61, 0x6_0103, 0),
            [told(true, true), Input::TriggerUp]
        );
        assert_eq!(flags(right, 57, 0x1_0000, 0), [], "caps lock");
    }

    #[test]
    fn a_trigger_without_its_marker_never_starts_dictation() {
        assert_eq!(
            flags(DictationKey::RightOption, 61, OPTION, 0),
            [UP, Input::TriggerUp]
        );
    }

    #[test]
    fn events_posted_by_programs_are_ignored() {
        for (key, code, down) in ROWS {
            assert_eq!(flags(key, code, down, 4242), []);
        }
    }

    #[test]
    fn a_disabled_tap_is_reported() {
        assert_eq!(
            classify(TapEvent::Disabled, DictationKey::Fn),
            [Input::TapDisabled]
        );
    }

    #[test]
    fn an_arrow_key_pressed_while_fn_is_held_does_not_end_the_hold() {
        // Measured: arrow keys set 0xa00100, so Fn's state is unknown then.
        assert!(held(0xa0_0100, DictationKey::Fn));
    }
}
