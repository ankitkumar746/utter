//! utter's menu bar app. Its decisions are plain Rust, tested without a Mac session;
//! the macOS calls live in `macos/`.

pub mod crash_guard;
pub mod dictation;
pub mod handover;
#[cfg(target_os = "macos")]
mod icons;
pub mod indicator;
pub mod keys;
pub mod live;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod menu;
pub mod other_app;
pub mod output;
pub mod permissions;
pub mod ptt;
pub mod quick;
pub mod window;

#[cfg(target_os = "macos")]
pub use run::{Channels, MenuFiles, exit_process, run_menu};

#[cfg(target_os = "macos")]
mod run {
    use std::path::PathBuf;
    use std::time::Duration;

    use tokio::sync::watch;
    use utter_daemon::app_status::AppStatus;
    use utter_daemon::daemon::ControlHandle;

    pub use crate::macos::dictation::Channels;
    use crate::macos::tray;

    /// The files the menu bar app reads and writes.
    #[derive(Debug, Clone)]
    pub struct MenuFiles {
        /// The history folder ("Copy last transcript").
        pub history: PathBuf,
        /// The state folder (crash guard, dictation state).
        pub state_dir: PathBuf,
        /// The settings file (the settings submenus write to it).
        pub config_file: PathBuf,
    }

    /// Runs AppKit on this thread, which must be the main one, with the menu for
    /// `first` and every later state from `status` (sent from the daemon's runtime
    /// `rt`). Returns only if this is not the main thread; otherwise the process ends
    /// through [`exit_process`] when the daemon is done.
    pub fn run_menu(
        first: AppStatus,
        mut status: watch::Receiver<Option<AppStatus>>,
        rt: &tokio::runtime::Handle,
        handle: ControlHandle,
        files: MenuFiles,
        to: Channels,
    ) -> Result<(), String> {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        let mtm = objc2::MainThreadMarker::new().ok_or("not on the main thread")?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        crate::macos::reopen::listen(&app, mtm);
        // tray-icon builds the status item once the run loop is running.
        let dictation_rt = rt.clone();
        let MenuFiles {
            history,
            state_dir,
            config_file,
        } = files;
        dispatch2::DispatchQueue::main().exec_async(move || {
            crate::crash_guard::begin(&state_dir);
            match tray::build(&first, handle, history, config_file, state_dir.clone()) {
                // Dictation only with the icon (user call): the menu is where it explains
                // itself. A crash while starting it counts as a menu crash.
                Ok(()) => {
                    if let Err(e) =
                        crate::macos::dictation::start(&first, to, dictation_rt, state_dir.clone())
                    {
                        eprintln!("utter: dictation is off: no key access ({e:?})");
                    }
                }
                Err(e) => {
                    eprintln!("utter: no menu bar icon ({e}); utter keeps running without it");
                }
            }
            crate::crash_guard::done(&state_dir);
        });
        rt.spawn(async move {
            while status.changed().await.is_ok() {
                let Some(next) = status.borrow_and_update().clone() else {
                    continue;
                };
                dispatch2::DispatchQueue::main().exec_async(move || {
                    crate::macos::dictation::status(&next);
                    tray::update(&next);
                });
            }
        });
        app.run();
        Ok(())
    }

    /// Ends the process with `code` from any thread: on the main thread when it is
    /// free (so AppKit is not torn down under a running callback), or after 2 s anyway.
    pub fn exit_process(code: i32) -> ! {
        dispatch2::DispatchQueue::main().exec_async(move || {
            // Put the user's clipboard back before going.
            crate::macos::dictation::shutdown();
            std::process::exit(code)
        });
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(code)
    }
}
