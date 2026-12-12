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

use crate::menu::{Change, Icon, MenuView, Pane, changes, view};

/// AppKit's `NSPasteboardTypeString`. Reading the AppKit constant is an unsafe extern
/// static, so the value is written out (the M0 spike checked it matches).
const TYPE_STRING: &str = "public.utf8-plain-text";

struct Ui {
    tray: TrayIcon,
    menu: Menu,
    status: MenuItem,
    dictation: MenuItem,
    /// Shown only while a permission is missing (inserted after the dictation line).
    fix: MenuItem,
    fix_pane: Option<Pane>,
    copy: MenuItem,
    quit: MenuItem,
    /// The last daemon status, so a dictation change can redraw.
    last: AppStatus,
    shown: MenuView,
}

/// The fix line's place: after the status and dictation lines.
const FIX_POSITION: usize = 2;

/// Opens a System Settings privacy pane.
fn open_pane(pane: Pane) {
    let anchor = match pane {
        Pane::InputMonitoring => "Privacy_ListenEvent",
        Pane::Microphone => "Privacy_Microphone",
        Pane::Accessibility => "Privacy_Accessibility",
    };
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{anchor}");
    let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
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
    // Before dictation starts: the menu shows its line once it does.
    let shown = view(first, &crate::macos::dictation::menu_state());
    let status = MenuItem::new(shown.status, false, None);
    let dictation = MenuItem::new(shown.dictation, false, None);
    let fix = MenuItem::new("", true, None);
    let copy = MenuItem::new("Copy last transcript", shown.copy_enabled, None);
    let quit = MenuItem::new("Quit utter", shown.quit_enabled, None);
    let menu = Menu::new();
    menu.append_items(&[
        &status,
        &dictation,
        &PredefinedMenuItem::separator(),
        &copy,
        &PredefinedMenuItem::separator(),
        &quit,
    ])
    .map_err(|e| format!("menu: {e}"))?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_tooltip("utter")
        .build()
        .map_err(|e| format!("menu bar icon: {e}"))?;
    tray.set_icon_templated(icon(shown.icon))
        .map_err(|e| format!("menu bar icon: {e}"))?;
    let (copy_id, quit_id, fix_id) = (copy.id().clone(), quit.id().clone(), fix.id().clone());
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if e.id == quit_id {
            crate::macos::dictation::shutdown();
            handle.shutdown();
            // Show it at once, so a second click cannot happen while the daemon is busy.
            dispatch2::DispatchQueue::main().exec_async(|| {
                let last = UI.with(|ui| ui.borrow().as_ref().map(|ui| ui.last.clone()));
                if let Some(last) = last {
                    update(&AppStatus {
                        phase: DaemonPhase::Stopping,
                        ..last
                    });
                }
            });
        } else if e.id == fix_id {
            let pane = UI.with(|ui| ui.borrow().as_ref().and_then(|ui| ui.fix_pane));
            if let Some(pane) = pane {
                open_pane(pane);
            }
        } else if e.id == copy_id {
            // Text that could not be pasted comes first (it may not be in history).
            if let Some(text) = crate::macos::dictation::unsent() {
                copy_text(&text);
                return;
            }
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
            menu,
            status,
            dictation,
            fix,
            fix_pane: None,
            copy,
            quit,
            last: first.clone(),
            shown: MenuView {
                fix: None,
                ..shown.clone()
            },
        });
    });
    Ok(())
}

/// Shows a new daemon status, touching only what changed. Main thread.
pub fn update(next: &AppStatus) {
    UI.with(|ui| {
        if let Some(ui) = ui.borrow_mut().as_mut() {
            ui.last = next.clone();
        }
    });
    refresh();
}

/// Redraws for the last daemon status and the dictation flow now. Main thread.
pub fn refresh() {
    let dictation = crate::macos::dictation::menu_state();
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        let Some(ui) = ui.as_mut() else { return };
        let wanted = view(&ui.last, &dictation);
        for change in changes(&ui.shown, &wanted) {
            match change {
                Change::Status(text) => ui.status.set_text(text),
                Change::Dictation(text) => ui.dictation.set_text(text),
                Change::Fix(line) => {
                    let _ = ui.menu.remove(&ui.fix);
                    ui.fix_pane = line.map(|(_, pane)| pane);
                    if let Some((text, _)) = line {
                        ui.fix.set_text(text);
                        let _ = ui.menu.insert(&ui.fix, FIX_POSITION);
                    }
                }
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
