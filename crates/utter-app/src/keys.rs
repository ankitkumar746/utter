//! What a key-tap event means for push-to-talk. Pure, so the rules are tested without a
//! tap. Never looks at which character a key types: only Right Option's own key code and
//! its "right side" marker, and for other keys only that one was pressed.

use crate::ptt::Input;

/// The Right Option key's code (kVK_RightOption).
pub const RIGHT_OPTION: i64 = 61;
/// The flags bit macOS sets while the right-hand Option key is down (NX_DEVICERALTKEYMASK).
pub const RIGHT_OPTION_BIT: u64 = 0x40;

/// An event from a key tap, reduced to what the rules need.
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
    /// A key went down (only seen during the first second of a hold).
    KeyDown {
        /// The process that posted it (0 for the keyboard).
        source_pid: i64,
    },
    /// macOS switched the tap off.
    Disabled,
}

/// The push-to-talk input for `event`, or `None` to ignore it. Events posted by programs
/// are ignored (utter's own ⌘V included): a filter for well-behaved tools, not a
/// security boundary.
pub fn classify(event: TapEvent) -> Option<Input> {
    match event {
        TapEvent::Disabled => Some(Input::TapDisabled),
        TapEvent::KeyDown { source_pid } => (source_pid == 0).then_some(Input::OtherKey),
        TapEvent::FlagsChanged {
            keycode,
            flags,
            source_pid,
        } => {
            if source_pid != 0 || keycode != RIGHT_OPTION {
                return None;
            }
            Some(if flags & RIGHT_OPTION_BIT != 0 {
                Input::TriggerDown
            } else {
                Input::TriggerUp
            })
        }
    }
}

/// Whether the session's flags say Right Option is held (the watchdog's check).
pub fn right_option_held(flags: u64) -> bool {
    flags & RIGHT_OPTION_BIT != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTION: u64 = 0x0008_0000;
    const LEFT_BIT: u64 = 0x20;

    fn flags(keycode: i64, flags: u64, source_pid: i64) -> Option<Input> {
        classify(TapEvent::FlagsChanged {
            keycode,
            flags,
            source_pid,
        })
    }

    #[test]
    fn right_option_down_and_up() {
        assert_eq!(
            flags(61, OPTION | RIGHT_OPTION_BIT, 0),
            Some(Input::TriggerDown)
        );
        assert_eq!(flags(61, 0, 0), Some(Input::TriggerUp));
    }

    #[test]
    fn right_option_released_while_left_is_still_held_is_up() {
        assert_eq!(flags(61, OPTION | LEFT_BIT, 0), Some(Input::TriggerUp));
    }

    #[test]
    fn left_option_and_other_modifiers_are_ignored() {
        assert_eq!(flags(58, OPTION | LEFT_BIT, 0), None);
        assert_eq!(flags(55, 0x10_0000, 0), None);
    }

    #[test]
    fn a_right_option_without_its_marker_never_starts_dictation() {
        assert_eq!(flags(61, OPTION, 0), Some(Input::TriggerUp));
    }

    #[test]
    fn events_posted_by_programs_are_ignored() {
        assert_eq!(flags(61, OPTION | RIGHT_OPTION_BIT, 4242), None);
        assert_eq!(classify(TapEvent::KeyDown { source_pid: 4242 }), None);
    }

    #[test]
    fn a_real_key_in_the_first_second_is_another_key() {
        assert_eq!(
            classify(TapEvent::KeyDown { source_pid: 0 }),
            Some(Input::OtherKey)
        );
    }

    #[test]
    fn a_disabled_tap_is_reported() {
        assert_eq!(classify(TapEvent::Disabled), Some(Input::TapDisabled));
    }

    #[test]
    fn the_watchdog_reads_the_right_side_marker() {
        assert!(right_option_held(OPTION | RIGHT_OPTION_BIT));
        assert!(!right_option_held(OPTION | LEFT_BIT));
    }
}
