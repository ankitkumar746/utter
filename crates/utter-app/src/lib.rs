//! utter's menu bar app. Its decisions are plain Rust, tested without a Mac session;
//! the macOS calls live in `macos/`.

pub mod crash_guard;
pub mod dictation;
pub mod handover;
#[cfg(target_os = "macos")]
mod icons;
pub mod keys;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod menu;
pub mod output;
pub mod permissions;
pub mod ptt;

#[cfg(target_os = "macos")]
pub use run::{exit_process, run_menu};

#[cfg(target_os = "macos")]
mod run {
    use std::path::PathBuf;
    use std::time::Duration;

    use tokio::sync::watch;
    use utter_daemon::app_status::AppStatus;
    use utter_daemon::daemon::ControlHandle;

    use crate::macos::tray;

    /// Runs AppKit on this thread, which must be the main one, with the menu for
    /// `first` and every later state from `status` (sent from the daemon's runtime
    /// `rt`). Returns only if this is not the main thread; otherwise the process ends
    /// through [`exit_process`] when the daemon is done.
    pub fn run_menu(
        first: AppStatus,
        mut status: watch::Receiver<Option<AppStatus>>,
        rt: &tokio::runtime::Handle,
        handle: ControlHandle,
        history: PathBuf,
        state_dir: PathBuf,
    ) -> Result<(), String> {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        let mtm = objc2::MainThreadMarker::new().ok_or("not on the main thread")?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        // tray-icon builds the status item once the run loop is running.
        dispatch2::DispatchQueue::main().exec_async(move || {
            crate::crash_guard::begin(&state_dir);
            if let Err(e) = tray::build(&first, handle, history) {
                eprintln!("utter: no menu bar icon ({e}); utter keeps running without it");
            }
            crate::crash_guard::done(&state_dir);
        });
        rt.spawn(async move {
            while status.changed().await.is_ok() {
                let Some(next) = status.borrow_and_update().clone() else {
                    continue;
                };
                dispatch2::DispatchQueue::main().exec_async(move || tray::update(&next));
            }
        });
        app.run();
        Ok(())
    }

    /// Ends the process with `code` from any thread: on the main thread when it is
    /// free (so AppKit is not torn down under a running callback), or after 2 s anyway.
    pub fn exit_process(code: i32) -> ! {
        dispatch2::DispatchQueue::main().exec_async(move || std::process::exit(code));
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(code)
    }
}
