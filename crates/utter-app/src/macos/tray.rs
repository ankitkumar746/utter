//! The menu bar icon and its menu. Everything here runs on the main thread; the daemon's
//! thread sends new states with `DispatchQueue::main().exec_async`.

use std::cell::RefCell;
use std::path::PathBuf;

use objc2_app_kit::NSPasteboard;
use objc2_foundation::NSString;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{TrayIcon, TrayIconBuilder};
use utter_daemon::app_status::{AppStatus, DaemonPhase};
use utter_daemon::daemon::ControlHandle;

use crate::menu::{Change, Icon, MenuView, Pane, changes, unload_choices, view};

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
    /// "Unload after": its items and the minutes each one sets.
    unload: Submenu,
    unload_items: Vec<(CheckMenuItem, u32)>,
    /// The `idle_unload_minutes` the submenu shows.
    unload_shown: u32,
    /// The last daemon status, so a dictation change can redraw.
    last: AppStatus,
    shown: MenuView,
}

/// The fix line's place: after the status and dictation lines.
const FIX_POSITION: usize = 2;

/// Opens a System Settings privacy pane.
fn open_pane(pane: Pane) {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg(pane.url())
        .spawn();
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
pub fn build(
    first: &AppStatus,
    handle: ControlHandle,
    history: PathBuf,
    config_file: PathBuf,
) -> Result<(), String> {
    // Before dictation starts: the menu shows its line once it does.
    let shown = view(first, &crate::macos::dictation::menu_state());
    let status = MenuItem::new(shown.status, false, None);
    let dictation = MenuItem::new(shown.dictation, false, None);
    let fix = MenuItem::new("", true, None);
    let copy = MenuItem::new("Copy last transcript", shown.copy_enabled, None);
    let quit = MenuItem::new("Quit utter", shown.quit_enabled, None);
    let unload = Submenu::new("Unload after", true);
    let unload_items = fill_unload(&unload, first.idle_unload_minutes);
    let menu = Menu::new();
    menu.append_items(&[
        &status,
        &dictation,
        &PredefinedMenuItem::separator(),
        &unload,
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
        } else if let Some(minutes) = unload_clicked(&e) {
            // Show the choice at once; the daemon applies the file within about 2 s.
            UI.with(|ui| {
                if let Some(ui) = ui.borrow().as_ref() {
                    for (item, m) in &ui.unload_items {
                        item.set_checked(*m == minutes);
                    }
                }
            });
            let file = config_file.clone();
            // Writing the settings file is file work: not on the main thread.
            std::thread::spawn(move || {
                if let Err(e) = utter_core::config::set_setting(
                    &file,
                    "idle_unload_minutes",
                    &minutes.to_string(),
                ) {
                    eprintln!("utter: could not save idle_unload_minutes ({e})");
                    // Put the tick back on the value still in use.
                    dispatch2::DispatchQueue::main().exec_async(|| {
                        UI.with(|ui| {
                            if let Some(ui) = ui.borrow().as_ref() {
                                for (item, m) in &ui.unload_items {
                                    item.set_checked(*m == ui.last.idle_unload_minutes);
                                }
                            }
                        });
                    });
                }
            });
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
            unload,
            unload_items,
            unload_shown: first.idle_unload_minutes,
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
        if ui.last.idle_unload_minutes != ui.unload_shown {
            for (item, _) in ui.unload_items.drain(..) {
                let _ = ui.unload.remove(&item);
            }
            ui.unload_items = fill_unload(&ui.unload, ui.last.idle_unload_minutes);
            ui.unload_shown = ui.last.idle_unload_minutes;
        }
    });
}

/// Adds the "Unload after" choices for `current` minutes to `submenu`. A value set by
/// command that is not a choice is shown checked but cannot be clicked.
fn fill_unload(submenu: &Submenu, current: u32) -> Vec<(CheckMenuItem, u32)> {
    let fixed = unload_choices(0).len() - 1;
    unload_choices(current)
        .into_iter()
        .enumerate()
        .map(|(i, (label, minutes, checked))| {
            let item = CheckMenuItem::new(label, i <= fixed, checked, None);
            let _ = submenu.append(&item);
            (item, minutes)
        })
        .collect()
}

/// The minutes of the "Unload after" choice `e` clicked, if it was one.
fn unload_clicked(e: &MenuEvent) -> Option<u32> {
    UI.with(|ui| {
        ui.borrow().as_ref().and_then(|ui| {
            ui.unload_items
                .iter()
                .find(|(item, _)| item.id() == &e.id)
                .map(|(_, minutes)| *minutes)
        })
    })
}

/// A plain copy, as the user asked for it (not marked temporary).
fn copy_text(text: &str) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    pb.setString_forType(&NSString::from_str(text), &NSString::from_str(TYPE_STRING));
}
