//! The login session as macOS's window server sees it.

/// Whether this process has a window server session to draw a menu bar icon in (not
/// over SSH, not before login).
pub fn has_window_server() -> bool {
    objc2_core_graphics::CGSessionCopyCurrentDictionary().is_some()
}
