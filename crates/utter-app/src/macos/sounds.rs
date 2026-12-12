//! The system sounds (plan C5): Tink to start, Pop to stop, Basso on failure.

use objc2_app_kit::NSSound;
use objc2_foundation::NSString;

use crate::dictation::Sound;

/// Plays `sound` (returns at once; a missing sound is silent).
pub fn play(sound: Sound) {
    let name = match sound {
        Sound::Start => "Tink",
        Sound::Stop => "Pop",
        Sound::Fail => "Basso",
    };
    if let Some(s) = NSSound::soundNamed(&NSString::from_str(name)) {
        s.play();
    }
}
