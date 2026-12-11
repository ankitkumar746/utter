//! A crash breaker for the menu bar icon. The menu library can abort the process
//! (release builds abort on panic), and launchd would then restart utter into the same
//! crash again and again, taking the API down. A marker file is written before the icon
//! is built and removed once it is up; if a start finds the marker, the last attempt
//! crashed, so this start runs without the icon (the next start tries again).

use std::path::{Path, PathBuf};

const MARKER: &str = "menu-starting";

/// The marker's place in utter's state folder.
fn marker(state_dir: &Path) -> PathBuf {
    state_dir.join(MARKER)
}

/// Whether the last attempt to show the icon crashed. Clears the marker, so only this
/// start goes without the icon.
pub fn crashed_last_time(state_dir: &Path) -> bool {
    std::fs::remove_file(marker(state_dir)).is_ok()
}

/// Call just before building the icon.
pub fn begin(state_dir: &Path) {
    // Created fresh (`create_new` never follows a planted link).
    let _ = create_fresh(&marker(state_dir));
}

fn create_fresh(path: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map(drop)
}

/// Call once the icon is up.
pub fn done(state_dir: &Path) {
    let _ = std::fs::remove_file(marker(state_dir));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_that_crashed_building_the_icon_is_noticed_once() {
        let dir = std::env::temp_dir().join(format!("utter-guard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        assert!(!crashed_last_time(&dir), "fresh");
        begin(&dir);
        // ...the process aborts here...
        assert!(
            crashed_last_time(&dir),
            "the next start runs without the icon"
        );
        assert!(!crashed_last_time(&dir), "and the one after tries again");
        begin(&dir);
        done(&dir);
        assert!(
            !crashed_last_time(&dir),
            "a good start leaves nothing behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
