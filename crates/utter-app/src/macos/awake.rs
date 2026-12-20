//! Keeps the screen awake during a tap's recording: hands are off the keyboard then, and
//! the idle screen lock would throw the recording away. It needs no permission, and does
//! not stop the user from locking the screen.

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// The screen stays awake while this lives (macOS ends the activity with the object).
#[derive(Debug)]
pub struct Awake(#[allow(dead_code)] Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Awake {
    /// Starts keeping the screen awake.
    pub fn begin() -> Awake {
        Awake(
            NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::IdleDisplaySleepDisabled,
                &NSString::from_str("utter is recording a dictation"),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether macOS lists this process as keeping the display awake.
    fn listed() -> bool {
        let out = std::process::Command::new("/usr/bin/pmset")
            .args(["-g", "assertions"])
            .output()
            .expect("pmset");
        let me = format!("pid {}(", std::process::id());
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.contains(&me) && l.contains("DisplaySleep"))
    }

    #[test]
    fn the_screen_is_kept_awake_until_dropped() {
        objc2::rc::autoreleasepool(|_| {
            assert!(!listed());
            let awake = Awake::begin();
            assert!(listed());
            drop(awake);
        });
        assert!(!listed());
    }
}
