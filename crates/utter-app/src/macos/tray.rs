//! The menu bar icon and its menu. Everything here runs on the main thread; the daemon's
//! thread sends new states with `DispatchQueue::main().exec_async`.

use std::cell::RefCell;
use std::path::PathBuf;

use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use utter_daemon::app_status::{AppStatus, DaemonPhase};
use utter_daemon::daemon::ControlHandle;

use crate::menu::{
    Change, FIX_POSITION, HideLine, Icon, MenuView, Pane, ROWS, Row, SettingMenu, changes,
    hide_line, needs_paste_window, setting_menus, undo_position, view,
};
use crate::output::Pasteboard;
use crate::window::Section;

struct Ui {
    tray: TrayIcon,
    menu: Menu,
    status: MenuItem,
    dictation: MenuItem,
    /// Shown only while a permission is missing (inserted after the dictation line).
    fix: MenuItem,
    fix_pane: Option<Pane>,
    copy: MenuItem,
    /// "Undo last dictation": there only while it can work.
    undo: MenuItem,
    undo_shown: bool,
    quit: MenuItem,
    /// The submenus that set a setting.
    settings: Vec<SettingUi>,
    /// "Hide capsule in screen sharing", and what it last showed.
    hide: CheckMenuItem,
    hide_shown: HideLine,
    /// The last daemon status, so a dictation change can redraw.
    last: AppStatus,
    shown: MenuView,
}

/// A settings submenu: what it shows and its items, one per choice.
struct SettingUi {
    submenu: Submenu,
    items: Vec<CheckMenuItem>,
    shown: SettingMenu,
}

impl SettingUi {
    fn new(menu: SettingMenu) -> SettingUi {
        let mut ui = SettingUi {
            submenu: Submenu::new(menu.title, true),
            items: Vec::new(),
            shown: menu,
        };
        ui.fill();
        ui
    }

    fn fill(&mut self) {
        for item in self.items.drain(..) {
            let _ = self.submenu.remove(&item);
        }
        for c in &self.shown.choices {
            let item = CheckMenuItem::new(&c.label, c.enabled, c.checked, None);
            let _ = self.submenu.append(&item);
            self.items.push(item);
        }
    }

    /// Ticks `value` (macOS has already changed the clicked item's own tick).
    fn tick(&self, value: &str) {
        for (item, c) in self.items.iter().zip(&self.shown.choices) {
            item.set_checked(c.value == value);
        }
    }
}

/// Opens a System Settings privacy pane.
pub(super) fn open_pane(pane: Pane) {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg(pane.url())
        .spawn();
}

/// Opens utter's window (one that is open comes to the front, see `window::run`), on `page`
/// if one is asked for.
pub(super) fn open_window(page: Option<Section>) {
    let Ok(exe) = std::env::current_exe().and_then(|exe| exe.canonicalize()) else {
        return;
    };
    let mut open = crate::window::open::command(&exe, page);
    // Waited for on a thread of its own, so that no ended process is left behind.
    let waiting = std::thread::Builder::new()
        .name("utter-open".into())
        .spawn(move || {
            if let Err(text) = crate::window::open::finished(&mut open) {
                eprintln!("{text}");
                // The menu is closed by now, and nobody sees this process's output.
                if notifications_on() {
                    utter_daemon::notify::Notifier::Osascript.show(&text, None);
                }
            }
        });
    if let Err(e) = waiting {
        eprintln!("utter: could not open the window ({e})");
    }
}

/// The user's setting; on when it cannot be read.
fn notifications_on() -> bool {
    utter_core::paths::UtterHome::resolve()
        .ok()
        .and_then(|home| utter_core::config::load_config(&home.config_file()).ok())
        .is_none_or(|config| config.notifications)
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
    state_dir: PathBuf,
) -> Result<(), String> {
    // Before dictation starts: the menu shows its line once it does.
    let shown = view(first, &crate::macos::dictation::menu_state());
    let status = MenuItem::new(shown.status, false, None);
    let dictation = MenuItem::new(&shown.dictation, false, None);
    let fix = MenuItem::new("", true, None);
    let copy = MenuItem::new("Copy last transcript", shown.copy_enabled, None);
    let undo = MenuItem::new("Undo last dictation", true, None);
    let open = MenuItem::new("Open utter…", true, None);
    let about = MenuItem::new("About utter", true, None);
    let quit = MenuItem::new("Quit utter", shown.quit_enabled, None);
    let settings: Vec<SettingUi> = setting_menus(first).map(SettingUi::new).into();
    let hide_shown = hide_line(first);
    let hide = CheckMenuItem::new(hide_shown.label, true, hide_shown.checked, None);
    let menu = Menu::new();
    for row in ROWS {
        let line = PredefinedMenuItem::separator();
        let items: Vec<&dyn IsMenuItem> = match row {
            Row::Status => vec![&status],
            Row::Dictation => vec![&dictation],
            Row::Line => vec![&line],
            Row::Copy => vec![&copy],
            Row::Settings => settings
                .iter()
                .map(|s| &s.submenu as &dyn IsMenuItem)
                .chain([&hide as _])
                .collect(),
            Row::Open => vec![&open],
            Row::About => vec![&about],
            Row::Quit => vec![&quit],
        };
        menu.append_items(&items)
            .map_err(|e| format!("menu: {e}"))?;
    }
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_tooltip("utter")
        .build()
        .map_err(|e| format!("menu bar icon: {e}"))?;
    tray.set_icon_templated(icon(shown.icon))
        .map_err(|e| format!("menu bar icon: {e}"))?;
    let (copy_id, quit_id, fix_id) = (copy.id().clone(), quit.id().clone(), fix.id().clone());
    let (open_id, about_id) = (open.id().clone(), about.id().clone());
    let undo_id = undo.id().clone();
    TrayIconEvent::set_event_handler(Some(|e| {
        // Sent just before the menu shows.
        if let TrayIconEvent::Click {
            button_state: MouseButtonState::Down,
            ..
        } = e
        {
            show_undo(crate::macos::dictation::menu_opens());
        }
    }));
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
        if e.id == quit_id {
            crate::macos::dictation::shutdown();
            handle.shutdown();
            // Quit means all of utter: its window too.
            super::window_process::close();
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
        } else if e.id == undo_id {
            crate::macos::dictation::undo();
        } else if e.id == open_id {
            open_window(None);
        } else if e.id == about_id {
            open_window(Some(Section::About));
        } else if e.id == fix_id {
            let pane = UI.with(|ui| ui.borrow().as_ref().and_then(|ui| ui.fix_pane));
            if let Some(pane) = pane {
                open_pane(pane);
            }
        } else if let Some((key, value)) = setting_clicked(&e) {
            let live = UI.with(|ui| ui.borrow().as_ref().map(|ui| ui.last.dictation.live));
            if live.is_some_and(|now| needs_paste_window(key, &value, now)) {
                // macOS ticked the choice already; it is not made until the answer.
                tick(key, None);
                if !super::ask::paste_live(&state_dir) {
                    return;
                }
            }
            // Show the choice at once; the daemon applies the file within about 2 s.
            tick(key, Some(&value));
            let file = config_file.clone();
            // Writing the settings file is file work: not on the main thread.
            std::thread::spawn(move || {
                if let Err(e) = utter_core::config::set_setting(&file, key, &value) {
                    eprintln!("utter: could not save {key} ({e})");
                    // Put the tick back on the value still in use.
                    dispatch2::DispatchQueue::main().exec_async(move || tick(key, None));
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
            undo,
            undo_shown: false,
            quit,
            settings,
            hide,
            hide_shown,
            last: first.clone(),
            shown: MenuView {
                fix: None,
                ..shown.clone()
            },
        });
    });
    Ok(())
}

/// Shows or hides "Undo last dictation". Main thread, before the menu opens.
fn show_undo(show: bool) {
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        let Some(ui) = ui.as_mut().filter(|ui| ui.undo_shown != show) else {
            return;
        };
        let _ = if show {
            ui.menu
                .insert(&ui.undo, undo_position(ui.shown.fix.is_some()))
        } else {
            ui.menu.remove(&ui.undo)
        };
        ui.undo_shown = show;
    });
}

/// Shows a new daemon status, touching only what changed. Main thread.
pub fn update(next: &AppStatus) {
    UI.with(|ui| {
        if let Some(ui) = ui.borrow_mut().as_mut() {
            ui.last = next.clone();
            for (menu, wanted) in ui.settings.iter_mut().zip(setting_menus(&ui.last)) {
                if menu.shown != wanted {
                    menu.shown = wanted;
                    menu.fill();
                }
            }
            let hide = hide_line(&ui.last);
            if ui.hide_shown != hide {
                ui.hide_shown = hide;
                ui.hide.set_checked(hide.checked);
            }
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
                    ui.fix_pane = line.as_ref().map(|(_, pane)| *pane);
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

/// Ticks `value` for setting `key`; `None`: the value in use.
fn tick(key: &str, value: Option<&str>) {
    UI.with(|ui| {
        let ui = ui.borrow();
        if key == HideLine::KEY {
            if let Some(ui) = ui.as_ref() {
                let on = value.map_or(ui.hide_shown.checked, |v| v == HideLine::value(true));
                ui.hide.set_checked(on);
            }
            return;
        }
        let Some(menu) = ui
            .as_ref()
            .and_then(|ui| ui.settings.iter().find(|m| m.shown.key == key))
        else {
            return;
        };
        let in_use = menu.shown.choices.iter().find(|c| c.checked);
        if let Some(value) = value.or(in_use.map(|c| c.value.as_str())) {
            menu.tick(value);
        }
    });
}

/// The setting and the value `e` clicked, if it was one.
fn setting_clicked(e: &MenuEvent) -> Option<(&'static str, String)> {
    UI.with(|ui| {
        let ui = ui.borrow();
        let ui = ui.as_ref()?;
        if ui.hide.id() == &e.id {
            // macOS has already changed its tick.
            let value = HideLine::value(ui.hide.is_checked());
            return Some((HideLine::KEY, value.to_owned()));
        }
        ui.settings.iter().find_map(|m| {
            let i = m.items.iter().position(|item| item.id() == &e.id)?;
            Some((m.shown.key, m.shown.choices.get(i)?.value.clone()))
        })
    })
}

/// A plain copy, as the user asked for it (not marked temporary).
fn copy_text(text: &str) {
    super::pasteboard::General.write_text(text, false);
}
