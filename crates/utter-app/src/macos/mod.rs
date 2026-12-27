//! The macOS side: thin calls, no decisions. Safe calls only (plan C10), except in the
//! files `crates/utter/tests/no_unsafe.rs` lists.

pub mod app_access;
pub mod ask;
pub mod awake;
pub mod clock;
pub mod dictation;
pub mod indicator;
pub mod keyboard_layout;
pub mod keytap;
pub mod mic;
pub mod pasteboard;
pub mod permits;
pub mod post;
pub mod presence;
pub mod reopen;
pub mod session;
pub mod sounds;
pub mod tray;
pub mod window;
pub mod window_process;
