//! Whether the person is at the Mac, for the longer idle unload: the screen is unlocked
//! and a key or the pointer was used in the last two minutes. Only the number of seconds
//! since the last input is read, never which key or where (spec 2026-12-16).

use std::sync::Arc;

use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
use utter_daemon::supervisor::PresenceProbe;

/// How recent the last input must be to count as at the Mac.
pub const AT_MAC_WINDOW_S: f64 = 120.0;

/// Whether someone unlocked is at the Mac, from the lock state and the seconds since the
/// last input. A reading that is not a number or below zero counts as just now.
pub fn at_mac(locked: bool, seconds_since_input: f64) -> bool {
    let seconds = if seconds_since_input.is_finite() && seconds_since_input >= 0.0 {
        seconds_since_input
    } else {
        0.0
    };
    !locked && seconds < AT_MAC_WINDOW_S
}

/// Seconds since the last keyboard, mouse or trackpad input in this login session. Needs
/// no permission and tells nothing about what the input was.
pub fn seconds_since_input() -> f64 {
    // `kCGAnyInputEventType` is `~0`.
    CGEventSource::seconds_since_last_event_type(
        CGEventSourceStateID::CombinedSessionState,
        CGEventType(u32::MAX),
    )
}

/// The probe the daemon asks when the idle time is up.
pub fn probe() -> PresenceProbe {
    PresenceProbe(Arc::new(|| {
        at_mac(super::session::session().locked, seconds_since_input())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_is_never_at_mac() {
        assert!(!at_mac(true, 0.0));
    }

    #[test]
    fn recent_input_is_at_mac() {
        assert!(at_mac(false, 119.0));
    }

    #[test]
    fn old_input_is_away() {
        assert!(!at_mac(false, 120.0));
    }

    #[test]
    fn odd_readings_count_as_just_now() {
        assert!(at_mac(false, f64::NAN));
        assert!(at_mac(false, -3.0));
    }
}
