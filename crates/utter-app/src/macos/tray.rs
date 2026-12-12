//! The menu bar icon and its menu. Everything here runs on the main thread; the daemon's
//! thread sends new states with `DispatchQueue::main().exec_async`.

use std::cell::RefCell;
use std::path::PathBuf;

use objc2_app_kit::NSPasteboard;
use objc2_foundation::NSString;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};
use utter_daemon::app_status::{AppStatus, DaemonPhase};
use utter_daemon::daemon::ControlHandle;

use crate::menu::{Change, Icon, MenuView, changes, view};

/// AppKit's `NSPasteboardTypeString`. Reading the AppKit constant is an unsafe extern
/// static, so the value is written out (the M0 spike checked it matches).
const TYPE_STRING: &str = "public.utf8-plain-text";

struct Ui {
    tray: TrayIcon,
    status: MenuItem,
    copy: MenuItem,
    quit: MenuItem,
    shown: MenuView,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// The icon for a state: 36 px drawn at scale 2 (18 pt), as a template image.
fn icon(which: Icon) -> Option<tray_icon::Icon> {
    let bytes: &[u8] = match which {
        Icon::Idle => include_bytes!("../../assets/menu-idle.png"),
        Icon::Listening => include_bytes!("../../assets/menu-listening.png"),
        Icon::Transcribing => include_bytes!("../../assets/menu-transcribing.png"),
        Icon::Attention => include_bytes!("../../assets/menu-attention.png"),
    };
    let (rgba, w, h) = crate::icons::decode(bytes)?;
    tray_icon::Icon::from_rgba_with_scale(rgba, w, h, 2.0).ok()
}

/// Builds the icon and menu for the first status. Main thread, once the run loop
/// runs. `Err` leaves utter running without a menu (never a crash: launchd would
/// restart utter again and again, taking the API down with it).
pub fn build(first: &AppStatus, handle: ControlHandle, history: PathBuf) -> Result<(), String> {
    let shown = view(first);
    let status = MenuItem::new(shown.status, false, None);
    let copy = MenuItem::new("Copy last transcript", shown.copy_enabled, None);
    let quit = MenuItem::new("Quit utter", shown.quit_enabled, None);
    let menu = Menu::new();
    menu.append_items(&[
        &status,
        &PredefinedMenuItem::separator(),
        &copy,
        &PredefinedMenuItem::separator(),
        &quit,
    ])
    .map_err(|e| format!("menu: {e}"))?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("utter")
        .build()
        .map_err(|e| format!("menu bar icon: {e}"))?;
    tray.set_icon_templated(icon(shown.icon))
        .map_err(|e| format!("menu bar icon: {e}"))?;
    let (copy_id, quit_id) = (copy.id().clone(), quit.id().clone());
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if e.id == quit_id {
            crate::macos::dictation::shutdown();
            handle.shutdown();
            // Show it at once, so a second click cannot happen while the daemon is busy.
            dispatch2::DispatchQueue::main().exec_async(|| {
                update(&AppStatus {
                    phase: DaemonPhase::Stopping,
                    has_last: false,
                    loaded: false,
                    warming: false,
                    sandbox_on: true,
                    dictation: Default::default(),
                });
            });
        } else if e.id == copy_id {
            let dir = history.clone();
            // Reading history is file work: not on the main thread.
            std::thread::spawn(move || {
                if let Ok(Some(text)) = utter_daemon::history::last_dictation_text(&dir) {
                    dispatch2::DispatchQueue::main().exec_async(move || copy_text(&text));
                }
            });
        }
    })));
    UI.with(|ui| {
        *ui.borrow_mut() = Some(Ui {
            tray,
            status,
            copy,
            quit,
            shown,
        });
    });
    Ok(())
}

/// Shows a new status, touching only what changed. Main thread.
pub fn update(next: &AppStatus) {
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        let Some(ui) = ui.as_mut() else { return };
        let wanted = view(next);
        for change in changes(&ui.shown, &wanted) {
            match change {
                Change::Status(text) => ui.status.set_text(text),
                Change::Icon(which) => {
                    let _ = ui.tray.set_icon_templated(icon(which));
                }
                Change::Copy(on) => ui.copy.set_enabled(on),
                Change::Quit(on) => ui.quit.set_enabled(on),
            }
        }
        ui.shown = wanted;
    });
}

/// A plain copy, as the user asked for it (not marked temporary).
fn copy_text(text: &str) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    pb.setString_forType(&NSString::from_str(text), &NSString::from_str(TYPE_STRING));
}
