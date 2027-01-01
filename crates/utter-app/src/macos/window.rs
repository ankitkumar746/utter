//! utter's window, drawn with AppKit: `crate::window` decides what it shows, this puts
//! native controls where `crate::window::layout` says and hands clicks back. It runs only
//! in the short-lived `utter window` process, never in the one that holds the key listener
//! and the microphone; that one only sends this one a word (`show_open`, `ask_to_paste`).
//!
//! One of the few files allowed unsafe code (see `crates/utter/tests/no_unsafe.rs`):
//! AppKit reports a click by calling a method of an Objective-C object, which needs
//! `define_class!`, and objc2 marks a few calls (setting a target, the parent view, making a
//! PNG) unsafe. All of it is at the end; everything else is safe code.

#![allow(unsafe_code)]

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAlert, NSAlertFirstButtonReturn, NSAppearance, NSApplication,
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationOcclusionState, NSApplicationTerminateReply, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBeep, NSBezelStyle, NSBezierPath, NSBitmapImageFileType, NSButton,
    NSButtonType, NSCellImagePosition, NSColor, NSColorSystemEffect, NSControl, NSControlSize,
    NSControlStateValueOn, NSControlTextEditingDelegate, NSDragOperation, NSDraggingDestination,
    NSDraggingInfo, NSFloatingWindowLevel, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSImage, NSImageScaling, NSImageSymbolConfiguration,
    NSImageView, NSLineBreakMode, NSModalResponseOK, NSOpenPanel, NSPanel, NSPopUpButton,
    NSProgressIndicator, NSProgressIndicatorStyle, NSResponder, NSRunningApplication, NSScreen,
    NSScrollElasticity, NSScrollView, NSSplitViewController, NSSplitViewItem, NSStepper, NSSwitch,
    NSTableCellView, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate,
    NSTableViewRowSizeStyle, NSTableViewStyle, NSText, NSTextAlignment, NSTextField,
    NSTextFieldDelegate, NSToolbar, NSView, NSViewController, NSWindow, NSWindowCollectionBehavior,
    NSWindowDelegate, NSWindowOrderingMode, NSWindowStyleMask, NSWindowTitleVisibility,
    NSWorkspace,
};
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSArray, NSAttributedString, NSData, NSDictionary,
    NSDistributedNotificationCenter, NSIndexSet, NSMutableAttributedString, NSNotification,
    NSNotificationSuspensionBehavior, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRange,
    NSRect, NSSize, NSString, NSURL,
};
use tray_icon::menu::{Menu, PredefinedMenuItem, Submenu};
use utter_core::paths::UtterHome;

use crate::window::guide::{self, Front, Next, Watch};
use crate::window::layout::{
    Dot, Face, HEAD, Piece, Placed, Rect, Ruler, Style, TITLE, place, place_sheet, spans,
};
use crate::window::recording;
use crate::window::removal;
use crate::window::screen::{FOOT, place_as_sheet, place_foot, place_screen};
use crate::window::setup::{self, Screen, Step};
use crate::window::{
    Action, Alert, Button, Click, Daemon, Facts, Job, Look, Mark, Permission, Press, Question,
    Section, State, Status, Tint, View, job, question, serve, uninstall_sheet, view, write_new,
};

const WIDTH: f64 = 840.0;
/// The same for every page, so the window does not jump; a page that needs more scrolls.
const MAX_HEIGHT: f64 = 740.0;
const SHEET_WIDTH: f64 = 480.0;
/// The steps for pasting have long lines.
const STEPS_WIDTH: f64 = 540.0;
/// The window while setup is not done.
const SETUP_WIDTH: f64 = 680.0;
const SETUP_HEIGHT: f64 = 560.0;
/// Below the title bar.
const SETUP_TOP: f64 = 42.0;
const SETUP_PAD: f64 = 60.0;
const SIDEBAR: f64 = 220.0;
/// Where the sidebar's list starts: below the title bar's buttons.
const LIST_TOP: f64 = 46.0;
const ROW: f64 = 36.0;
/// A label draws its text this far inside its frame.
const LABEL_INSET: f64 = 2.0;
/// Tag of the sheet's controls; a page's controls are tagged with their place in it.
const SHEET_TAG: isize = 2_000_000;
/// The sheet's hidden button for the Esc key.
const ESCAPE_TAG: isize = 3_000_000;
/// The controls in the bar at the bottom of setup.
const FOOT_TAG: isize = 4_000_000;
/// The controls in the box beside System Settings.
const GUIDE_TAG: isize = 5_000_000;
/// How often the box looks where System Settings is.
const GUIDE_LOOKS: Duration = Duration::from_millis(200);
/// Longest wait for the last change when the window closes. A restart cut off half way
/// would leave utter stopped; `utter restart` itself gives up after 50 seconds.
const LAST_CHANGE: Duration = Duration::from_secs(60);
/// Switches slide and the window becomes active before its picture is taken.
const SETTLE: Duration = Duration::from_millis(1200);
/// The value of `NSPasteboardTypeFileURL`, which is unsafe to read.
const FILE_URL: &str = "public.file-url";
/// The most sizes of texts that are remembered.
const SIZES: usize = 5_000;

/// Light or dark, instead of the Mac's own setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    /// Light.
    Light,
    /// Dark.
    Dark,
}

/// A sheet of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetKind {
    /// What uninstalling removes.
    Uninstall,
    /// How to let utter paste.
    PasteSteps,
}

/// What the page's part of the window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Showing {
    Page(Section),
    Step(Step),
    /// Uninstalling; `true` once it is over.
    Removal(bool),
}

/// How to open the window.
#[derive(Debug, Clone)]
pub struct Options {
    /// The settings file.
    pub file: PathBuf,
    /// Light or dark; `None` follows the Mac.
    pub appearance: Option<Appearance>,
    /// The page to show, also in a window that is open already; `None`: General, or the one
    /// that window shows.
    pub page: Option<Section>,
    /// Opens this sheet at once (development).
    pub sheet: Option<SheetKind>,
    /// Draws the box about this permission, for its picture (development).
    pub guide: Option<Permission>,
    /// Makes the window as high as its page, so nothing has to scroll (development).
    pub whole: bool,
    /// Writes a picture of the window, of its sheet or of the box, to this new file and ends
    /// (development, with a pretended utter only: a picture may show dictations).
    /// Nothing comes on screen, so the picture shows a window that is not the active one:
    /// its switches and its main button are grey.
    pub snapshot: Option<PathBuf>,
    /// When the process started, for the line on stderr that says how long it took.
    pub started: Instant,
}

thread_local! {
    /// Main thread only (other threads see their own, empty, slot).
    static UI: OnceCell<Ui> = const { OnceCell::new() };
}

/// Shows the window and runs until it is closed; the process then ends in AppKit's
/// `terminate:`, so this returns only on an error. Main thread.
pub fn run(daemon: impl Daemon + 'static, options: Options) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    if options.snapshot.is_none() && show_the_open_one(&app, options.page) {
        return Ok(());
    }
    // A Dock icon while the window is open; utter.app itself has none.
    let policy = if options.snapshot.is_some() {
        NSApplicationActivationPolicy::Prohibited
    } else {
        NSApplicationActivationPolicy::Regular
    };
    if let Some(which) = options.appearance {
        set_appearance(&app, which);
    }
    let menu = main_menu().map_err(|e| format!("menu: {e}"))?;
    let (jobs, waiting) = channel();
    let (done, saved) = channel();
    let file = options.file.clone();
    let ui = Ui::new(mtm, menu, jobs, saved, options);
    app.setDelegate(Some(ProtocolObject::from_ref(&*ui.kit.target)));
    // It is also asked about files that are dragged over the window.
    ui.window
        .setDelegate(Some(ProtocolObject::from_ref(&*ui.kit.target)));
    let files = NSArray::from_retained_slice(&[NSString::from_str(FILE_URL)]);
    ui.window.registerForDraggedTypes(&files);
    hear_requests(&ui.kit.target);
    UI.with(|slot| slot.set(ui).map_err(|_| "the window is already open"))?;
    // Last: other processes find the window by its Dock icon, and may ask it for a page.
    app.setActivationPolicy(policy);

    std::thread::spawn(move || {
        serve(&waiting, &file, daemon, &mut show_in_finder, &mut |facts| {
            DispatchQueue::main().exec_async(move || {
                with_ui(|ui| ui.show(facts));
            });
        });
        let _ = done.send(());
    });
    app.run();
    Ok(())
}

/// Closes a window that is open already, so that a new one can start with setup.
pub fn close_open() {
    super::window_process::close_and_wait();
}

/// Brings the window of another process of utter to the front; whether there is one.
pub fn show_open() -> bool {
    MainThreadMarker::new()
        .is_some_and(|mtm| show_the_open_one(&NSApplication::sharedApplication(mtm), None))
}

/// Brings a window that is open already to the front; whether there is one. This process has
/// no Dock icon yet, so it does not find itself.
fn show_the_open_one(app: &NSApplication, page: Option<Section>) -> bool {
    let Some(open) = super::window_process::open_ones().into_iter().next() else {
        return false;
    };
    if let Some(page) = page {
        ask_for(page);
    }
    // macOS lets an app come forward when the active one makes way for it: this process was
    // just opened by the user, so it may become active, and hands that on.
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    if app.respondsToSelector(sel!(yieldActivationToApplication:)) {
        app.yieldActivationToApplication(&open);
    }
    open.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
    true
}

fn with_ui<T>(f: impl FnOnce(&Ui) -> T) -> Option<T> {
    UI.try_with(|slot| slot.get().map(f)).ok().flatten()
}

/// Shows the settings file in Finder, or utter's folder when there is no file yet.
fn show_in_finder(file: &Path) {
    let mut open = std::process::Command::new("/usr/bin/open");
    if file.exists() {
        open.arg("-R").arg(file);
    } else if let Some(folder) = file.parent() {
        open.arg(folder);
    }
    if let Err(e) = open.status() {
        eprintln!("utter window: could not open Finder ({e})");
    }
}

/// ⌘Q, ⌘W, ⌘C and the like work only with a main menu.
fn main_menu() -> Result<Menu, tray_icon::menu::Error> {
    use PredefinedMenuItem as P;
    let utter = Submenu::with_items(
        "utter",
        true,
        &[
            &P::hide(None),
            &P::hide_others(None),
            &P::separator(),
            &P::quit(Some("Close utter’s Window")),
        ],
    )?;
    let edit = Submenu::with_items(
        "Edit",
        true,
        &[
            &P::undo(None),
            &P::redo(None),
            &P::separator(),
            &P::cut(None),
            &P::copy(None),
            &P::paste(None),
            &P::select_all(None),
        ],
    )?;
    let window = Submenu::with_items(
        "Window",
        true,
        &[&P::minimize(None), &P::close_window(None)],
    )?;
    let menu = Menu::with_items(&[&utter, &edit, &window])?;
    menu.init_for_nsapp();
    Ok(menu)
}

/// What controls are made and measured with.
struct Kit {
    mtm: MainThreadMarker,
    /// Holds the click method; controls keep only a weak reference to it.
    target: Retained<Target>,
    rulers: Rulers,
}

/// A piece on screen.
struct Drawn {
    piece: Piece,
    what: Widget,
}

enum Widget {
    Fill(Retained<Fill>),
    Image(Retained<NSImageView>),
    Text(Retained<NSTextField>),
    Button(Retained<NSButton>),
    Switch(Retained<NSSwitch>),
    Stepper(Retained<NSStepper>),
    PopUp(Retained<NSPopUpButton>),
    Spinner(Retained<NSProgressIndicator>),
}

impl Widget {
    fn view(&self) -> &NSView {
        match self {
            Widget::Fill(v) => v,
            Widget::Image(v) => v,
            Widget::Text(v) => v,
            Widget::Button(v) => v,
            Widget::Switch(v) => v,
            Widget::Stepper(v) => v,
            Widget::PopUp(v) => v,
            Widget::Spinner(v) => v,
        }
    }

    fn control(&self) -> Option<&NSControl> {
        match self {
            Widget::Fill(_) | Widget::Image(_) | Widget::Spinner(_) => None,
            Widget::Text(v) => Some(v),
            Widget::Button(v) => Some(v),
            Widget::Switch(v) => Some(v),
            Widget::Stepper(v) => Some(v),
            Widget::PopUp(v) => Some(v),
        }
    }
}

/// A page or a sheet on screen.
struct Surface {
    view: Retained<Fill>,
    drawn: RefCell<Vec<Drawn>>,
    /// The tag of its first piece.
    tag: isize,
}

impl Surface {
    fn new(view: Retained<Fill>, tag: isize) -> Surface {
        Surface {
            view,
            drawn: RefCell::default(),
            tag,
        }
    }

    /// Shows `placed`. A view that can show a new piece is kept, so the keyboard stays where
    /// it is and switches slide. With `settled`, fields show the facts whatever was typed.
    fn draw(&self, kit: &Kit, placed: Placed, settled: bool) {
        // Busy only if AppKit showed new facts in the middle of drawing; the next ones draw
        // it again.
        let Ok(mut drawn) = self.drawn.try_borrow_mut() else {
            return;
        };
        let mut old: Vec<Option<Drawn>> = drawn.drain(..).map(Some).collect();
        for (i, (rect, piece)) in placed.pieces.into_iter().enumerate() {
            let kept = old
                .iter_mut()
                .find(|d| d.as_ref().is_some_and(|d| can_become(&d.piece, &piece)))
                .and_then(Option::take);
            let (what, before) = match kept {
                Some(d) => (d.what, Some(d.piece)),
                None => {
                    let what = kit.build(&piece, rect);
                    let place = if matches!(piece, Piece::Group | Piece::Frame) {
                        NSWindowOrderingMode::Below
                    } else {
                        NSWindowOrderingMode::Above
                    };
                    self.view
                        .addSubview_positioned_relativeTo(what.view(), place, None);
                    (what, None)
                }
            };
            if let Some(control) = what.control() {
                control.setTag(self.tag + i as isize);
            }
            update(&what, before.as_ref(), &piece, settled);
            set_rect(&what, rect);
            drawn.push(Drawn { piece, what });
        }
        for gone in old.into_iter().flatten() {
            gone.what.view().removeFromSuperview();
        }
    }

    /// Takes everything away.
    fn clear(&self) {
        // Busy only as in `draw`.
        let Ok(mut drawn) = self.drawn.try_borrow_mut() else {
            return;
        };
        for old in drawn.drain(..) {
            old.what.view().removeFromSuperview();
        }
    }

    /// What using the control tagged `tag` means.
    fn click(&self, tag: isize) -> Option<Click> {
        // Busy only while it is drawn, which uses no control.
        let drawn = self.drawn.try_borrow().ok()?;
        let d = drawn.get(usize::try_from(tag - self.tag).ok()?)?;
        Some(match (&d.piece, &d.what) {
            (Piece::Button(b, _), _) => Click::Press(b.press),
            (Piece::Tick(tick, ..), Widget::Button(v)) => {
                let on = v.state() == NSControlStateValueOn;
                Click::Press(Press::Act(tick.action(on)))
            }
            (Piece::Switch { switch, .. }, Widget::Switch(v)) => {
                Click::Switch(*switch, v.state() == NSControlStateValueOn)
            }
            (Piece::Field(n, _), Widget::Text(v)) => Click::Number {
                number: n.clone(),
                text: v.stringValue().to_string(),
            },
            (Piece::Stepper(n, _), Widget::Stepper(v)) => Click::Number {
                number: n.clone(),
                text: v.integerValue().to_string(),
            },
            (Piece::PopUp { key, choices, .. }, Widget::PopUp(v)) => {
                let i = usize::try_from(v.indexOfSelectedItem()).ok()?;
                Click::Choice {
                    key,
                    value: choices.get(i)?.value.clone(),
                }
            }
            (Piece::Radio(r), _) => Click::Choice {
                key: r.radio.key,
                value: r.radio.value.clone(),
            },
            _ => return None,
        })
    }

    /// The box for the first dictation, if it is here.
    fn try_box(&self) -> Option<Retained<NSTextField>> {
        let drawn = self.drawn.try_borrow().ok()?;
        drawn.iter().find_map(|d| match (&d.piece, &d.what) {
            (Piece::TryBox, Widget::Text(v)) => Some(v.clone()),
            _ => None,
        })
    }

    /// Whether its box is ticked.
    fn ticked(&self) -> bool {
        let Ok(drawn) = self.drawn.try_borrow() else {
            return false;
        };
        drawn.iter().any(|d| match (&d.piece, &d.what) {
            (Piece::Check(_), Widget::Button(v)) => v.state() == NSControlStateValueOn,
            _ => false,
        })
    }
}

/// The sidebar: macOS's own list, so that clicks, keys, VoiceOver and the look of the chosen
/// row are the system's.
struct Sidebar {
    item: Retained<NSSplitViewItem>,
    table: Retained<NSTableView>,
    dot: Retained<Fill>,
    status: [Retained<NSTextField>; 2],
}

struct OpenSheet {
    kind: SheetKind,
    window: Retained<NSWindow>,
    surface: Surface,
}

/// The box beside System Settings.
struct Guide {
    watch: Watch,
    panel: Retained<NSPanel>,
    surface: Surface,
    size: (f64, f64),
    /// What it was last drawn for: whether the permission is there.
    drawn: Option<bool>,
}

struct Ui {
    kit: Kit,
    window: Retained<NSWindow>,
    _menu: Menu,
    sidebar: Sidebar,
    title: Retained<NSTextField>,
    /// The line under the title of a page that scrolls.
    edge: Retained<Fill>,
    scroll: Retained<NSScrollView>,
    /// The pages, in the sidebar's order. Each keeps its controls once it was shown: building
    /// them again for every click is slower, and AppKit does not give all their memory back.
    /// Only the one with recent dictations is emptied when it is left.
    pages: [Surface; Section::ALL.len()],
    /// The screens of setup and of uninstalling.
    screen: Surface,
    /// The bar at the bottom of setup.
    foot: Surface,
    /// Whether the window has setup's shape; `None` before it is first drawn.
    in_setup: Cell<Option<bool>>,
    toolbar: Retained<NSToolbar>,
    /// How many letters are in the box for the first dictation.
    typed: Cell<usize>,
    /// The sheet that is open.
    sheet: RefCell<Option<OpenSheet>>,
    /// The sheet that was open last, kept until the next one: this runs while AppKit is
    /// still busy with the click on its button.
    closed_sheet: RefCell<Option<OpenSheet>>,
    /// The box beside System Settings, while the user is there to allow something.
    guide: RefCell<Option<Guide>>,
    /// The box that was there last, kept until the next one: AppKit may still be busy with a
    /// click on its button.
    closed_guide: RefCell<Option<Guide>>,
    /// The next look at System Settings is on its way.
    following: Cell<bool>,
    section: Cell<Section>,
    /// What was last drawn, and its [`Facts::answers`].
    shown: Cell<Option<(Showing, u32)>>,
    /// Shared, so that nothing holds the cell while AppKit runs: it may show new facts then.
    facts: RefCell<Option<Rc<Facts>>>,
    /// `None` once the window is closing: the worker then finishes and ends.
    jobs: RefCell<Option<Sender<Job>>>,
    saved: Receiver<()>,
    options: Options,
    open: Cell<bool>,
    /// Whether to lose a recording's text is being asked, because the window should close.
    asking: Cell<bool>,
    /// The window may close: there is nothing to lose, or the user said so.
    may_close: Cell<bool>,
    /// utter stops when the window is gone: Quit in the Dock.
    stops: Cell<bool>,
}

impl Ui {
    fn new(
        mtm: MainThreadMarker,
        menu: Menu,
        jobs: Sender<Job>,
        saved: Receiver<()>,
        options: Options,
    ) -> Ui {
        let kit = Kit {
            mtm,
            target: Target::new(mtm),
            rulers: Rulers::new(mtm),
        };
        let window = new_window(
            mtm,
            (WIDTH, MAX_HEIGHT),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::FullSizeContentView,
        );
        window.setTitle(&NSString::from_str("utter"));
        window.setBackgroundColor(Some(&NSColor::textBackgroundColor()));
        let content = Fill::new(mtm, Paint::Window);
        let sidebar = Sidebar::new(&kit, options.page.unwrap_or(Section::General));
        let panes = NSSplitViewController::new(mtm);
        panes.addSplitViewItem(&sidebar.item);
        let pane = NSViewController::new(mtm);
        pane.setView(&content);
        panes.addSplitViewItem(&NSSplitViewItem::splitViewItemWithViewController(&pane));
        window.setContentViewController(Some(&panes));

        let title = new_text(mtm, Style::Title);
        let edge = Fill::new(mtm, Paint::Line);
        let scroll = NSScrollView::new(mtm);
        scroll.setDrawsBackground(false);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setHorizontalScrollElasticity(NSScrollElasticity::None);
        let foot = Fill::new(mtm, Paint::Nothing);
        for v in [&scroll as &NSView, &title, &edge, &foot] {
            content.addSubview(v);
        }

        Ui {
            kit,
            window,
            _menu: menu,
            sidebar,
            title,
            edge,
            scroll,
            pages: Section::ALL.map(|_| Surface::new(Fill::new(mtm, Paint::Nothing), 0)),
            screen: Surface::new(Fill::new(mtm, Paint::Nothing), 0),
            foot: Surface::new(foot, FOOT_TAG),
            in_setup: Cell::new(None),
            // An empty one: macOS then puts the title bar's buttons inside the sidebar, away
            // from the corner, as in its own apps.
            toolbar: NSToolbar::new(mtm),
            typed: Cell::new(0),
            sheet: RefCell::default(),
            closed_sheet: RefCell::default(),
            guide: RefCell::default(),
            closed_guide: RefCell::default(),
            following: Cell::new(false),
            section: Cell::new(options.page.unwrap_or(Section::General)),
            shown: Cell::new(None),
            facts: RefCell::new(None),
            jobs: RefCell::new(Some(jobs)),
            saved,
            options,
            open: Cell::new(false),
            asking: Cell::new(false),
            may_close: Cell::new(false),
            stops: Cell::new(false),
        }
    }

    /// Shows new facts; the first ones open the window.
    fn show(&self, facts: Facts) {
        self.facts.replace(Some(Rc::new(facts)));
        self.draw();
        if self.open.replace(true) {
            return;
        }
        if self.options.snapshot.is_some() {
            // Never on screen: whoever is at the Mac is not disturbed.
            if let Some(kind) = self.options.sheet {
                self.open_sheet(kind);
            }
            if let Some(what) = self.options.guide {
                let mut guide = self.new_guide(what);
                self.draw_guide(&mut guide);
                self.guide.replace(Some(guide));
            }
            super::indicator::after_main(SETTLE, || {
                with_ui(Ui::snapshot);
            });
            return;
        }
        self.window.center();
        self.window.makeKeyAndOrderFront(None);
        // No number ready to be typed over by accident.
        self.leave_page();
        // The user just asked for this window. The newer `activate` only asks the app in
        // front to step back, and a process started from another one often stays behind.
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.kit.mtm).activateIgnoringOtherApps(true);
        self.window.displayIfNeeded();
        eprintln!(
            "utter window: on screen after {} ms",
            self.options.started.elapsed().as_millis()
        );
        if let Some(kind) = self.options.sheet {
            self.open_sheet(kind);
        }
    }

    fn draw(&self) {
        let Some(facts) = self.facts.borrow().clone() else {
            return;
        };
        let State { setup, removal, .. } = &facts.state;
        self.take_shape(setup.is_some() || removal.is_some());
        if let Some(removal) = removal {
            let over = matches!(removal, removal::Removal::Done(_));
            let screen = removal::screen(&facts, removal);
            self.draw_screen(&screen, Showing::Removal(over), facts.answers);
            return;
        }
        if let Some(setup) = setup {
            let showing = Showing::Step(setup.progress.step);
            self.draw_screen(&setup::screen(&facts, setup), showing, facts.answers);
            return;
        }
        let section = self.section.get();
        let View { page, status } = view(&facts, section);
        let placed = place(&page, WIDTH - SIDEBAR, &self.kit.rulers);
        let (new_page, settled) = self.turn_to(Showing::Page(section), facts.answers);
        if new_page {
            self.title.setStringValue(&NSString::from_str(page.title));
        }
        let height = self.fit(HEAD + placed.height);
        self.sidebar.show(status);
        self.lay_out_page(height, placed.height);
        let on_top = matches!(
            placed.pieces.first(),
            Some((_, Piece::Text(Style::Problem, _)))
        );
        self.page().draw(&self.kit, placed, settled);
        if new_page || (on_top && settled) {
            self.page().view.scrollPoint(NSPoint::new(0.0, 0.0));
        }
    }

    /// What the page's part of the window shows now.
    fn page(&self) -> &Surface {
        match self.shown.get() {
            Some((Showing::Page(section), _)) => self.page_of(section),
            _ => &self.screen,
        }
    }

    fn page_of(&self, section: Section) -> &Surface {
        let at = Section::ALL.iter().position(|s| *s == section);
        at.and_then(|i| self.pages.get(i)).unwrap_or(&self.screen)
    }

    /// Notes what is drawn next; whether that is another page, and whether the user's changes
    /// were dealt with since the last time.
    fn turn_to(&self, now: Showing, answers: u32) -> (bool, bool) {
        let new_page = self.shown.get().is_none_or(|(s, _)| s != now);
        if new_page {
            // Ends typing in a field now, while its page is still the one shown: its number is
            // saved.
            self.leave_page();
        }
        let shown = self.shown.replace(Some((now, answers)));
        if new_page {
            // Also when setup ends: the box for the first dictation holds its words.
            self.screen.clear();
            self.scroll.setDocumentView(Some(&self.page().view));
            // The words of recent dictations do not stay in a page nobody sees.
            if let Some((Showing::Page(Section::Privacy), _)) = shown {
                self.page_of(Section::Privacy).clear();
            }
        }
        // A page shown again may hold what was typed there before.
        let settled = new_page || shown.is_none_or(|(_, a)| a != answers);
        (new_page, settled)
    }

    /// Takes the keyboard out of the page: to the sidebar, where there is one.
    fn leave_page(&self) {
        let table = (self.in_setup.get() == Some(false)).then_some(&**self.sidebar.table);
        self.window
            .makeFirstResponder(table.map(|t| t as &NSResponder));
    }

    /// Gives the window the shape for setup (and uninstalling) or for the settings.
    fn take_shape(&self, setup: bool) {
        if self.in_setup.replace(Some(setup)) == Some(setup) {
            return;
        }
        // Read first: hiding the sidebar may already change it.
        let NSRect { origin, size } = self.window.frame();
        self.sidebar.item.setCollapsed(setup);
        self.title.setHidden(setup);
        self.edge.setHidden(setup);
        self.foot.view.setHidden(!setup);
        self.foot.clear();
        let (width, height, title) = if setup {
            self.window.setToolbar(None);
            (SETUP_WIDTH, SETUP_HEIGHT, NSWindowTitleVisibility::Visible)
        } else {
            self.window.setToolbar(Some(&self.toolbar));
            (WIDTH, self.most(), NSWindowTitleVisibility::Hidden)
        };
        self.window.setTitleVisibility(title);
        // Around the same middle, with the title bar where it is.
        let x = origin.x + ((size.width - width) / 2.0).round();
        let y = origin.y + size.height - height;
        let frame = ns_rect(x, y, width, height);
        self.window.setFrame_display(frame, true);
    }

    /// Draws one of the screens without a sidebar.
    fn draw_screen(&self, screen: &Screen, showing: Showing, answers: u32) {
        let rulers = &self.kit.rulers;
        let placed = place_screen(screen, SETUP_WIDTH, SETUP_PAD, rulers);
        let (new_page, settled) = self.turn_to(showing, answers);
        let height = self.fit(SETUP_TOP + placed.height + FOOT);
        let room = height - SETUP_TOP - FOOT;
        self.scroll
            .setFrame(ns_rect(0.0, SETUP_TOP, SETUP_WIDTH, room));
        let page = ns_rect(0.0, 0.0, SETUP_WIDTH, placed.height.max(room));
        self.page().view.setFrame(page);
        self.edge
            .setFrame(ns_rect(0.0, height - FOOT, SETUP_WIDTH, 1.0));
        self.edge.setHidden(placed.height <= room);
        self.foot
            .view
            .setFrame(ns_rect(0.0, height - FOOT, SETUP_WIDTH, FOOT));
        let had_box = self.page().try_box().is_some();
        self.page().draw(&self.kit, placed, settled);
        let foot = place_foot(&screen.foot, SETUP_WIDTH, rulers);
        self.foot.draw(&self.kit, foot, settled);
        if new_page {
            self.page().view.scrollPoint(NSPoint::new(0.0, 0.0));
        }
        // It may come later than its page, when the model is ready.
        if new_page || !had_box {
            self.typed.set(0);
            if let Some(field) = self.page().try_box() {
                self.window.makeFirstResponder(Some(&field));
            }
        }
    }

    /// The text in the box for the first dictation changed. Its length is looked at and
    /// nothing else: several letters at once were pasted, not typed.
    fn typed(&self) {
        let Some(field) = self.page().try_box() else {
            return;
        };
        let now = field.stringValue().length();
        let before = self.typed.replace(now);
        if now > before + 1 {
            self.send(Job::Act(Action::Tried));
        }
    }

    /// utter's words are on the clipboard, and this window is in front: they go where the
    /// cursor is. If that is in no text, as when the user did not click in the box to try
    /// utter in, they go to the end of the box. With nowhere to go there is a beep, as for
    /// ⌘V, and the words stay on the clipboard.
    fn paste_asked_for(&self) {
        // Too late, or someone else asked: what is there now is not for this window.
        if !super::pasteboard::typing_now() {
            return;
        }
        if !self.window.isKeyWindow() {
            return NSBeep();
        }
        if text_with_cursor(&self.window).is_none()
            && let Some(field) = self.page().try_box()
        {
            self.window.makeFirstResponder(Some(&field));
            if let Some(text) = text_with_cursor(&self.window) {
                text.setSelectedRange(NSRange::new(text.string().length(), 0));
            }
        }
        match text_with_cursor(&self.window) {
            Some(text) => paste_into(&text),
            None => NSBeep(),
        }
    }

    /// The height of the window with the settings: less on a small screen.
    fn most(&self) -> f64 {
        let screen = self.window.screen().map(|s| s.visibleFrame().size.height);
        screen.map_or(MAX_HEIGHT, |h| MAX_HEIGHT.min(h))
    }

    /// Makes the window high enough for `wanted`, up to a limit; the height it has then. It
    /// never shrinks.
    fn fit(&self, wanted: f64) -> f64 {
        let frame = self.window.frame();
        let most = if self.options.whole {
            f64::MAX
        } else {
            self.most()
        };
        let height = wanted.min(most).max(frame.size.height);
        let more = height - frame.size.height;
        if more > 0.0 {
            // Downwards: the title bar stays where it is.
            let NSRect { origin, size } = frame;
            let frame = ns_rect(origin.x, origin.y - more, size.width, height);
            self.window.setFrame_display(frame, true);
        }
        self.window
            .contentView()
            .map_or(height, |c| c.frame().size.height)
    }

    fn lay_out_page(&self, height: f64, needed: f64) {
        let width = WIDTH - SIDEBAR;
        let (x, y) = (TITLE.0 - LABEL_INSET, TITLE.1);
        self.title
            .setFrame(ns_rect(x, y, width - 2.0 * TITLE.0, 25.0));
        let room = height - HEAD;
        self.scroll.setFrame(ns_rect(0.0, HEAD, width, room));
        self.page()
            .view
            .setFrame(ns_rect(0.0, 0.0, width, needed.max(room)));
        self.edge.setFrame(ns_rect(0.0, HEAD, width, 1.0));
        self.edge.setHidden(needed <= room);
    }

    /// A control was used.
    fn clicked(&self, sender: &NSControl) {
        let tag = sender.tag();
        if tag >= GUIDE_TAG {
            // Its only button closes it. Once AppKit is done with the click on it.
            DispatchQueue::main().exec_async(|| {
                with_ui(Ui::close_guide);
            });
        } else if tag >= FOOT_TAG {
            if let Some(click) = self.foot.click(tag) {
                self.act(click);
            }
        } else if tag == ESCAPE_TAG {
            self.answer(false);
        } else if tag >= SHEET_TAG {
            let click = self
                .sheet
                .borrow()
                .as_ref()
                .and_then(|open| open.surface.click(tag));
            if let Some(Click::Press(Press::Answer(yes))) = click {
                self.answer(yes);
            }
        } else if let Some(click) = self.page().click(tag) {
            self.act(click);
        }
    }

    /// Does what a click asks for, after asking the user where that is due.
    fn act(&self, click: Click) {
        if click == Click::Press(Press::Quit) {
            // The process ends with it.
            self.may_close.set(true);
            self.close_guide();
            self.window.close();
            return;
        }
        let question = self
            .facts
            .borrow()
            .as_ref()
            .and_then(|facts| question(&click, facts));
        match question {
            None => self.go_on(click),
            Some(Question::Uninstall) => self.open_sheet(SheetKind::Uninstall),
            Some(Question::PasteSteps) => self.open_sheet(SheetKind::PasteSteps),
            Some(Question::Alert(a)) => {
                self.ask(&new_alert(self.kit.mtm, &a), move |answer| {
                    if answer == NSAlertFirstButtonReturn {
                        let click = click.clone();
                        // After the question is gone: what follows may be a sheet too.
                        DispatchQueue::main().exec_async(move || {
                            with_ui(|ui| ui.go_on(click));
                        });
                    }
                    None
                });
            }
            Some(Question::PasteLive) => {
                let folder = self.options.file.parent().unwrap_or(Path::new("."));
                let state = UtterHome::at(folder).state_dir();
                if crate::live::window_off(&state) {
                    self.send(job(click));
                    return;
                }
                let alert = super::ask::paste_alert(self.kit.mtm);
                let shown = alert.clone();
                self.ask(&alert, move |answer| {
                    super::ask::said_yes(&shown, answer, &state).then(|| job(click.clone()))
                });
            }
        }
    }

    /// Does what a click asks for: everything was asked.
    fn go_on(&self, click: Click) {
        match click {
            Click::Press(Press::ChooseRecording) => self.choose_file(),
            Click::Press(Press::ChooseFolder) => self.choose_folder(),
            click => self.send(job(click)),
        }
    }

    /// Asks for a recording. Files of every kind can be chosen: macOS does not know some that
    /// utter reads.
    fn choose_file(&self) {
        let panel = NSOpenPanel::openPanel(self.kit.mtm);
        panel.setMessage(Some(&NSString::from_str("Choose a recording or a video.")));
        self.choose(&panel, Click::Recording);
    }

    /// Asks where the texts of recordings are saved, starting in the folder of now.
    fn choose_folder(&self) {
        let panel = NSOpenPanel::openPanel(self.kit.mtm);
        panel.setCanChooseFiles(false);
        panel.setCanChooseDirectories(true);
        panel.setCanCreateDirectories(true);
        let message = "Choose where utter saves the texts of recordings.";
        panel.setMessage(Some(&NSString::from_str(message)));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let folder = self.facts.borrow().as_ref().zip(home).map(|(facts, home)| {
            let config = facts.settings.as_ref().ok();
            config.map(|c| c.recordings_folder_in(&home))
        });
        if let Some(folder) = folder.flatten().filter(|f| f.is_dir()) {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&folder.to_string_lossy()));
            panel.setDirectoryURL(Some(&url));
        }
        self.choose(&panel, Click::Folder);
    }

    /// Shows `panel` on the window; `then` is what the chosen one means.
    fn choose(&self, panel: &Retained<NSOpenPanel>, then: fn(PathBuf) -> Click) {
        panel.setPrompt(Some(&NSString::from_str("Choose")));
        panel.setPreventsApplicationTerminationWhenModal(false);
        let shown = panel.clone();
        let chosen = RcBlock::new(move |answer| {
            if answer != NSModalResponseOK {
                return;
            }
            if let Some(path) = shown.URL().and_then(|url| url.path()) {
                let click = then(PathBuf::from(path.to_string()));
                with_ui(|ui| ui.go_on(click));
            }
        });
        panel.beginSheetModalForWindow_completionHandler(&self.window, &chosen);
    }

    /// Whether a file can be dropped now: on the page for it, unless another one is under way
    /// or something is being asked.
    fn takes_files(&self) -> bool {
        let page = Some(Showing::Page(Section::Recordings));
        self.shown.get().map(|(showing, _)| showing) == page
            && self.window.attachedSheet().is_none()
            && self.facts.borrow().as_ref().is_some_and(|facts| {
                let now = facts.state.recording.as_ref();
                now.is_none_or(recording::Recording::is_over)
            })
    }

    /// Whether the window may close now. If the text of a recording would be lost, the user is
    /// asked, and it closes after a yes.
    fn closes(&self) -> bool {
        let closes = self.may_close.get() || self.nothing_to_lose();
        if closes {
            // utter's process ends with its last window, and the box is one.
            self.close_guide();
        }
        closes
    }

    /// Whether nothing is lost when the window closes; otherwise the user is asked.
    fn nothing_to_lose(&self) -> bool {
        let question = self.facts.borrow().as_ref().and_then(|facts| {
            // Uninstalling hides the page, and has asked.
            let recording = facts.state.recording.as_ref();
            recording::closing(recording.filter(|_| facts.state.removal.is_none()))
        });
        let Some(question) = question else {
            return true;
        };
        if self.asking.replace(true) {
            return false;
        }
        // Quit in the menu bar, while another app is in front.
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.kit.mtm).activateIgnoringOtherApps(true);
        if self.window.isMiniaturized() {
            self.window.deminiaturize(None);
        }
        self.ask(&new_alert(self.kit.mtm, &question), |answer| {
            with_ui(|ui| {
                ui.asking.set(false);
                if answer != NSAlertFirstButtonReturn {
                    ui.stops.set(false);
                }
            });
            if answer == NSAlertFirstButtonReturn {
                DispatchQueue::main().exec_async(|| {
                    with_ui(|ui| {
                        ui.may_close.set(true);
                        ui.close_guide();
                        // The process ends with it.
                        ui.window.close();
                    });
                });
            }
            None
        });
        false
    }

    /// Shows `alert` on the window; `then` turns the answer into work. Without any, the
    /// control that was clicked goes back.
    fn ask(&self, alert: &NSAlert, then: impl Fn(isize) -> Option<Job> + 'static) {
        let answered = RcBlock::new(move |answer| {
            let job = then(answer).unwrap_or(Job::Refresh);
            with_ui(|ui| ui.send(job));
        });
        alert
            .window()
            .setPreventsApplicationTerminationWhenModal(false);
        alert.beginSheetModalForWindow_completionHandler(&self.window, Some(&answered));
    }

    fn send(&self, job: Job) {
        if let Job::Act(Action::SetUp(what)) = job
            && guide::has(what)
        {
            self.guide(what);
        }
        if let Some(jobs) = self.jobs.borrow().as_ref() {
            let _ = jobs.send(job);
        }
    }

    /// Opens a sheet.
    fn open_sheet(&self, kind: SheetKind) {
        if self.sheet.borrow().is_some() {
            return;
        }
        let Some(facts) = self.facts.borrow().clone() else {
            return;
        };
        let mtm = self.kit.mtm;
        let rulers = &self.kit.rulers;
        let (width, placed) = match kind {
            SheetKind::Uninstall => {
                let sheet = uninstall_sheet(&facts);
                (SHEET_WIDTH, place_sheet(&sheet, SHEET_WIDTH, rulers))
            }
            SheetKind::PasteSteps => {
                let steps = setup::paste_steps(&facts);
                (STEPS_WIDTH, place_as_sheet(&steps, STEPS_WIDTH, rulers))
            }
        };
        let size = (width, placed.height);
        let window = new_window(mtm, size, NSWindowStyleMask::Titled);
        // Quit in the menu bar closes the window with its sheet.
        window.setPreventsApplicationTerminationWhenModal(false);
        let content = Fill::new(mtm, Paint::Sheet);
        window.setContentView(Some(&content));
        let surface = Surface::new(content, SHEET_TAG);
        surface.draw(&self.kit, placed, true);
        // Esc closes it, whatever Return does.
        let escape = NSButton::new(mtm);
        escape.setTransparent(true);
        escape.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        escape.setRefusesFirstResponder(true);
        escape.setAccessibilityElement(false);
        escape.setTag(ESCAPE_TAG);
        wire(&escape, &self.kit.target);
        surface.view.addSubview(&escape);
        self.sheet.replace(Some(OpenSheet {
            kind,
            window: window.clone(),
            surface,
        }));
        if self.options.snapshot.is_none() {
            self.window.beginSheet_completionHandler(&window, None);
        }
    }

    /// The user is sent to System Settings for `what`: the box goes there too.
    fn guide(&self, what: Permission) {
        self.close_guide();
        self.guide.replace(Some(self.new_guide(what)));
        if !self.following.replace(true) {
            look_later();
        }
    }

    fn new_guide(&self, what: Permission) -> Guide {
        let mtm = self.kit.mtm;
        let panel = new_box(mtm);
        let content = Fill::new(mtm, Paint::Box);
        panel.setContentView(Some(&content));
        Guide {
            watch: Watch::new(what, Instant::now()),
            panel,
            surface: Surface::new(content, GUIDE_TAG),
            size: (0.0, 0.0),
            drawn: None,
        }
    }

    fn close_guide(&self) {
        if let Some(guide) = self.guide.take() {
            self.put_away(guide);
        }
    }

    fn put_away(&self, guide: Guide) {
        guide.panel.orderOut(None);
        self.closed_guide.replace(Some(guide));
    }

    /// Whether macOS allows `what` now, as far as this window knows.
    fn allows(&self, what: Permission) -> bool {
        self.facts.borrow().as_ref().is_some_and(|facts| {
            let setup = facts.state.setup.as_ref().map(setup::Setup::grants);
            setup.unwrap_or(facts.state.grants).allows(what)
        })
    }

    fn draw_guide(&self, guide: &mut Guide) {
        let what = guide.watch.what;
        let done = self.allows(what);
        if guide.drawn.replace(done) == Some(done) {
            return;
        }
        let facts = self.facts.borrow().clone();
        let chosen_apps = facts.is_some_and(|facts| facts.state.chosen_apps);
        let screen = guide::screen(what, chosen_apps, done);
        let placed = place_screen(&screen, guide::WIDTH, guide::PAD, &self.kit.rulers);
        guide.size = (guide::WIDTH, placed.height);
        let size = NSSize::new(guide.size.0, guide.size.1);
        guide.panel.setContentSize(size);
        guide.surface.draw(&self.kit, placed, true);
    }

    /// Puts the box where System Settings is now, and looks again soon.
    fn follow(&self) {
        // Taken out: AppKit may come back here while it moves the box.
        let Some(mut guide) = self.guide.take() else {
            self.following.set(false);
            return;
        };
        let now = settings_now(self.allows(guide.watch.what));
        match guide.watch.look(Instant::now(), now) {
            Next::Close => {
                self.put_away(guide);
                self.following.set(false);
                return;
            }
            Next::Hide => guide.panel.orderOut(None),
            Next::Show(window) => {
                self.draw_guide(&mut guide);
                let (screens, height) = screens(self.kit.mtm);
                if let Some(screen) = guide::screen_of(window, &screens) {
                    let (x, y) = guide::beside(window, screen, guide.size);
                    // AppKit counts from the bottom of the first screen.
                    let at = NSPoint::new(x, height - y - guide.size.1);
                    if guide.panel.frame().origin != at {
                        guide.panel.setFrameOrigin(at);
                    }
                    if !guide.panel.isVisible() {
                        guide.panel.orderFrontRegardless();
                    }
                }
            }
        }
        self.guide.replace(Some(guide));
        look_later();
    }

    /// A button of the sheet was pressed. `yes` does what it is about; the sheet closes, but
    /// the steps for pasting stay, to be read beside System Settings.
    fn answer(&self, yes: bool) {
        let steps = |open: &OpenSheet| open.kind == SheetKind::PasteSteps;
        if yes && self.sheet.borrow().as_ref().is_some_and(steps) {
            self.send(Job::Act(Action::SetUp(Permission::Paste)));
            return;
        }
        let Some(open) = self.sheet.take() else {
            return;
        };
        let keychain = open.surface.ticked();
        self.window.endSheet(&open.window);
        open.window.orderOut(None);
        self.closed_sheet.replace(Some(open));
        if yes {
            self.send(Job::Act(Action::Uninstall { keychain }));
        }
    }

    /// Another row of the sidebar was chosen.
    fn chosen(&self) {
        let index = usize::try_from(self.sidebar.table.selectedRow());
        let Some(section) = index.ok().and_then(|i| Section::ALL.get(i)) else {
            return;
        };
        if self.section.replace(*section) == *section {
            return;
        }
        self.draw();
        // A problem on the page left behind is over. Without one, asking utter again would
        // only draw the new page twice.
        let problem = |f: &Rc<Facts>| f.problem.is_some();
        if self.facts.borrow().as_ref().is_some_and(problem) {
            self.send(Job::Refresh);
        }
    }

    /// "About utter" in the menu, while the window is open: its row is chosen. Not during setup
    /// or uninstalling, and not under a question. Before the first facts (`None`), it is the
    /// page the window opens on.
    fn asked_for(&self, page: Section) {
        if self.in_setup.get() != Some(true) && self.window.attachedSheet().is_none() {
            self.sidebar.choose(page);
        }
    }

    /// utter.app was opened while the window is open. Whether utter runs is asked then: a
    /// window out of sight does not know.
    fn opened_again(&self) {
        self.send(Job::Opened);
    }

    /// The window came in sight, or went out of it.
    fn sight_changed(&self) {
        // The app's own state: the event is about that one, and besides the window there is
        // only the box beside System Settings, which wants to know what is allowed too.
        let now = NSApplication::sharedApplication(self.kit.mtm).occlusionState();
        self.send(Job::Watch(
            now.contains(NSApplicationOcclusionState::Visible),
        ));
    }

    /// Before the process ends: takes a number still being typed, and waits for the last
    /// change to be finished.
    fn finish(&self) {
        self.window.makeFirstResponder(None);
        self.window.orderOut(None);
        // Closed for the user: no Dock icon, and not the window that "Open utter…" looks for.
        NSApplication::sharedApplication(self.kit.mtm)
            .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        if self.stops.get() {
            self.send(Job::StopAtTheEnd);
        }
        if self.jobs.take().is_some() && self.saved.recv_timeout(LAST_CHANGE).is_err() {
            eprintln!("utter window: the last change may not be finished");
        }
    }

    fn snapshot(&self) {
        let Some(file) = &self.options.snapshot else {
            return;
        };
        let (sheet, guide) = (self.sheet.borrow(), self.guide.borrow());
        let window = match (&*guide, &*sheet) {
            (Some(guide), _) => &*guide.panel,
            (_, Some(open)) => &*open.window,
            _ => &*self.window,
        };
        let png = window.contentView().and_then(|content| {
            // The frame around the content has the title bar's buttons.
            let frame = superview(&content);
            picture(frame.as_deref().unwrap_or(&content))
        });
        let result = match png {
            Some(png) => write_new(file, &png.to_vec()).map_err(|e| e.to_string()),
            None => Err("AppKit made no picture".to_owned()),
        };
        match &result {
            Ok(()) => eprintln!("utter window: picture in {}", file.display()),
            Err(e) => eprintln!("utter window: no picture ({e})"),
        }
        // A sheet would keep the window, and so the process.
        std::process::exit(i32::from(result.is_err()));
    }
}

impl Sidebar {
    fn new(kit: &Kit, page: Section) -> Sidebar {
        let mtm = kit.mtm;
        let view = Fill::new(mtm, Paint::Nothing);
        // Any size will do: its parts keep to its top and its bottom.
        view.setFrame(ns_rect(0.0, 0.0, SIDEBAR, MAX_HEIGHT));

        let table = NSTableView::new(mtm);
        table.setStyle(NSTableViewStyle::SourceList);
        table.setHeaderView(None);
        table.setRowSizeStyle(NSTableViewRowSizeStyle::Custom);
        table.setRowHeight(ROW);
        table.setIntercellSpacing(NSSize::new(0.0, 2.0));
        table.setAllowsEmptySelection(false);
        table.setBackgroundColor(&NSColor::clearColor());
        let name = NSString::from_str("sections");
        table.addTableColumn(&NSTableColumn::initWithIdentifier(
            NSTableColumn::alloc(mtm),
            &name,
        ));
        set_spoken_name(&table, "Pages");
        fill_table(&table, &kit.target);
        let list = NSScrollView::new(mtm);
        list.setDrawsBackground(false);
        list.setAutomaticallyAdjustsContentInsets(false);
        list.setVerticalScrollElasticity(NSScrollElasticity::None);
        list.setHorizontalScrollElasticity(NSScrollElasticity::None);
        list.setDocumentView(Some(&table));
        let rows = Section::ALL.len() as f64 * (ROW + 2.0) + 20.0;
        list.setFrame(ns_rect(0.0, LIST_TOP, SIDEBAR, rows));
        list.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        view.addSubview(&list);

        let dot = Fill::new(mtm, Paint::Dot(false));
        let status = [0.3, 0.0]
            .map(|weight| new_label(mtm, "", &NSFont::systemFontOfSize_weight(11.0, weight)));
        status[1].setTextColor(Some(&NSColor::secondaryLabelColor()));
        let line = Fill::new(mtm, Paint::Line);
        let text = SIDEBAR - 56.0;
        for (v, x, up, w, h) in [
            (&line as &NSView, 17.0, 64.0, SIDEBAR - 34.0, 1.0),
            (&dot, 25.0, 49.0, 8.0, 8.0),
            (&status[0], 40.0, 53.0, text, 14.0),
            (&status[1], 40.0, 38.0, text, 14.0),
        ] {
            v.setFrame(ns_rect(x, MAX_HEIGHT - up, w, h));
            v.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
            view.addSubview(v);
        }

        let pane = NSViewController::new(mtm);
        pane.setView(&view);
        let item = NSSplitViewItem::sidebarWithViewController(&pane);
        item.setMinimumThickness(SIDEBAR);
        item.setMaximumThickness(SIDEBAR);
        // By the user, that is: setup has no sidebar.
        item.setCanCollapse(false);
        let sidebar = Sidebar {
            item,
            table,
            dot,
            status,
        };
        sidebar.choose(page);
        sidebar
    }

    fn choose(&self, page: Section) {
        let at = Section::ALL.iter().position(|s| *s == page).unwrap_or(0);
        let row = NSIndexSet::indexSetWithIndex(at);
        (self.table).selectRowIndexes_byExtendingSelection(&row, false);
    }

    fn show(&self, status: Status) {
        self.dot.paint(Paint::Dot(status.running));
        set_text(&self.status[0], status.title);
        set_text(&self.status[1], status.detail);
    }
}

/// A row of the sidebar.
fn new_row(mtm: MainThreadMarker, section: Section) -> Retained<NSTableCellView> {
    let cell = NSTableCellView::new(mtm);
    let (symbol, tint) = section.tile();
    let tile = new_tile(mtm, symbol, tint);
    tile.setFrame(ns_rect(2.0, (ROW - 24.0) / 2.0, 24.0, 24.0));
    cell.addSubview(&tile);
    let font = NSFont::systemFontOfSize_weight(13.0, 0.23);
    let label = new_label(mtm, section.title(), &font);
    label.setFrame(ns_rect(33.0, (ROW - 17.0) / 2.0, 140.0, 17.0));
    cell.addSubview(&label);
    set_label(&cell, &label);
    cell
}

impl Kit {
    /// The view for a piece; what can change later is set by [`update`].
    fn build(&self, piece: &Piece, rect: Rect) -> Widget {
        let mtm = self.mtm;
        let what = match piece {
            Piece::Group => Widget::Fill(Fill::new(mtm, Paint::Group)),
            Piece::CodeBox => Widget::Fill(Fill::new(mtm, Paint::CodeBox)),
            Piece::Line => Widget::Fill(Fill::new(mtm, Paint::Line)),
            Piece::Icon => Widget::Image(new_icon(mtm)),
            Piece::Tile((symbol, tint)) => Widget::Fill(new_tile(mtm, symbol, *tint)),
            Piece::Mark(mark) => Widget::Fill(new_mark(mtm, *mark, rect.w)),
            Piece::Text(style, _) => Widget::Text(new_text(mtm, *style)),
            Piece::Button(b, row) => {
                let button = new_button(mtm, b);
                if !row.is_empty() {
                    set_spoken_name(&button, &format!("{}, {row}", b.label));
                }
                Widget::Button(button)
            }
            Piece::Switch { label, .. } => {
                let switch = NSSwitch::new(mtm);
                set_spoken_name(&switch, label);
                Widget::Switch(switch)
            }
            Piece::Field(n, _) => {
                let field = NSTextField::textFieldWithString(&NSString::from_str(""), mtm);
                field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
                    13.0, 0.0,
                )));
                field.setAlignment(NSTextAlignment::Right);
                if let Some(cell) = field.cell() {
                    // Leaving the field saves it, not only Return.
                    cell.setSendsActionOnEndEditing(true);
                }
                set_spoken_name(&field, &n.title);
                Widget::Text(field)
            }
            Piece::Stepper(n, _) => {
                let stepper = NSStepper::new(mtm);
                stepper.setMinValue(f64::from(n.min));
                stepper.setMaxValue(f64::from(n.max));
                stepper.setIncrement(f64::from(n.step));
                stepper.setValueWraps(false);
                set_spoken_name(&stepper, &n.title);
                Widget::Stepper(stepper)
            }
            Piece::PopUp { label, .. } => {
                let popup = new_popup(mtm);
                set_spoken_name(&popup, label);
                Widget::PopUp(popup)
            }
            Piece::Radio(r) => {
                let radio = new_toggle(mtm, NSButtonType::Radio, "");
                set_spoken_name(&radio, &r.label);
                Widget::Button(radio)
            }
            Piece::Check(title) => Widget::Button(new_toggle(mtm, NSButtonType::Switch, title)),
            Piece::Spinner => {
                let spinner = NSProgressIndicator::new(mtm);
                spinner.setStyle(NSProgressIndicatorStyle::Spinning);
                spinner.setControlSize(NSControlSize::Small);
                spin(&spinner);
                Widget::Spinner(spinner)
            }
            Piece::Frame => Widget::Fill(Fill::new(mtm, Paint::Frame)),
            Piece::Tag(strong) => Widget::Fill(Fill::new(mtm, Paint::Tag(*strong))),
            Piece::Dot(dot) => Widget::Fill(Fill::new(mtm, Paint::Step(*dot))),
            Piece::Bar(_) => {
                let bar = NSProgressIndicator::new(mtm);
                bar.setStyle(NSProgressIndicatorStyle::Bar);
                bar.setIndeterminate(false);
                bar.setMaxValue(100.0);
                Widget::Spinner(bar)
            }
            Piece::Tick(_, title, _) => {
                Widget::Button(new_toggle(mtm, NSButtonType::Switch, title))
            }
            Piece::TryBox => Widget::Text(new_try_box(mtm, &self.target)),
        };
        let silent = matches!(piece, Piece::Text(..) | Piece::TryBox);
        if let (Some(control), false) = (what.control(), silent) {
            wire(control, &self.target);
        }
        what
    }
}

/// Whether the view drawn for `old` can show `new`.
fn can_become(old: &Piece, new: &Piece) -> bool {
    match (old, new) {
        (Piece::Tile(a), Piece::Tile(b)) => a.0 == b.0,
        (Piece::Mark(a), Piece::Mark(b)) => a == b,
        (Piece::Text(a, _), Piece::Text(b, _)) => a == b,
        (Piece::Button(a, x), Piece::Button(b, y)) => a == b && x == y,
        (Piece::Tick(a, ..), Piece::Tick(b, ..)) => a == b,
        (Piece::Tag(a), Piece::Tag(b)) => a == b,
        (Piece::Switch { switch: a, .. }, Piece::Switch { switch: b, .. }) => a == b,
        (Piece::Field(a, _), Piece::Field(b, _)) | (Piece::Stepper(a, _), Piece::Stepper(b, _)) => {
            a.key == b.key
        }
        (Piece::PopUp { key: a, .. }, Piece::PopUp { key: b, .. }) => a == b,
        (Piece::Radio(a), Piece::Radio(b)) => {
            (a.radio.key, &a.radio.value) == (b.radio.key, &b.radio.value)
        }
        _ => std::mem::discriminant(old) == std::mem::discriminant(new),
    }
}

/// Makes a view show `piece`, touching only what differs: the control may be ahead of the
/// facts (the user just clicked it) or behind them (the file was edited elsewhere).
fn update(what: &Widget, before: Option<&Piece>, piece: &Piece, settled: bool) {
    match (what, piece) {
        (Widget::Fill(v), Piece::Tile((_, tint))) => v.paint(Paint::Tile(*tint)),
        (Widget::Fill(v), Piece::Dot(dot)) => v.paint(Paint::Step(*dot)),
        (Widget::Spinner(v), Piece::Bar(percent)) => v.setDoubleValue(f64::from(*percent)),
        (Widget::Button(v), Piece::Tick(_, _, on)) => v.setState((*on).into()),
        (Widget::Text(v), Piece::Text(style, text)) if before != Some(piece) => {
            if style.has_marks() {
                v.setAttributedStringValue(&marked(*style, text));
            } else {
                v.setStringValue(&NSString::from_str(text));
            }
        }
        (Widget::Switch(v), Piece::Switch { on, enabled, .. }) => {
            let state = isize::from(*on);
            if v.state() != state {
                v.setState(state);
            }
            v.setEnabled(*enabled);
        }
        (Widget::Text(v), Piece::Field(n, enabled)) => {
            // What is being typed stays, unless it was just dealt with or the value changed.
            if settled || before != Some(piece) || v.currentEditor().is_none() {
                set_text(v, &n.value.to_string());
            }
            v.setEnabled(*enabled);
        }
        (Widget::Stepper(v), Piece::Stepper(n, enabled)) => {
            v.setIntegerValue(n.value as isize);
            v.setEnabled(*enabled);
        }
        (
            Widget::PopUp(v),
            Piece::PopUp {
                choices, enabled, ..
            },
        ) => {
            if before != Some(piece) {
                v.removeAllItems();
                for c in choices {
                    v.addItemWithTitle(&NSString::from_str(&c.label));
                    if let Some(item) = v.lastItem() {
                        item.setEnabled(c.enabled);
                    }
                }
            }
            let on = choices.iter().position(|c| c.checked);
            // None for a value that is not in the menu; one past the end would raise.
            let on = on.map_or(-1, |i| i as isize);
            v.selectItemAtIndex(if on < v.numberOfItems() { on } else { -1 });
            v.setEnabled(*enabled);
        }
        (Widget::Button(v), Piece::Radio(r)) => {
            v.setState(r.radio.on.into());
            v.setEnabled(r.enabled);
        }
        _ => {}
    }
}

fn set_text(field: &NSTextField, text: &str) {
    let text = NSString::from_str(text);
    if field.stringValue() != text {
        field.setStringValue(&text);
    }
}

fn set_rect(what: &Widget, r: Rect) {
    let rect = ns_rect(r.x, r.y, r.w, r.h);
    let frame = match what {
        Widget::Text(v) if !v.isEditable() => {
            ns_rect(r.x - LABEL_INSET, r.y, r.w + 2.0 * LABEL_INSET, r.h)
        }
        Widget::Fill(_) | Widget::Image(_) | Widget::Text(_) | Widget::Spinner(_) => rect,
        Widget::Button(_) | Widget::Switch(_) | Widget::Stepper(_) | Widget::PopUp(_) => {
            what.view().frameForAlignmentRect(rect)
        }
    };
    what.view().setFrame(frame);
}

fn ns_rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn new_label(mtm: MainThreadMarker, text: &str, font: &NSFont) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(font));
    label
}

fn font(style: Style) -> Retained<NSFont> {
    match style {
        Style::Title => NSFont::systemFontOfSize_weight(20.0, 0.4),
        Style::Question => NSFont::systemFontOfSize_weight(15.0, 0.4),
        Style::Heading => NSFont::systemFontOfSize_weight(12.0, 0.3),
        Style::Strong => NSFont::systemFontOfSize_weight(13.0, 0.3),
        Style::Body | Style::Spoken | Style::OneLine | Style::Point | Style::Unit => {
            NSFont::systemFontOfSize(13.0)
        }
        Style::Small | Style::Quiet | Style::Problem => NSFont::systemFontOfSize(11.5),
        Style::Good | Style::Warn => NSFont::systemFontOfSize_weight(12.0, 0.23),
        Style::Path => NSFont::monospacedSystemFontOfSize_weight(10.5, 0.0),
        Style::Code => NSFont::monospacedSystemFontOfSize_weight(12.0, 0.0),
        Style::Hero => NSFont::systemFontOfSize_weight(28.0, 0.4),
        Style::HeroText => NSFont::systemFontOfSize(15.0),
        Style::Big => NSFont::systemFontOfSize_weight(24.0, 0.4),
        Style::Lead => NSFont::systemFontOfSize(14.0),
        Style::Sentence => NSFont::systemFontOfSize(12.5),
        Style::Centre => NSFont::systemFontOfSize(11.5),
        Style::Tag | Style::TagStrong => NSFont::systemFontOfSize_weight(10.0, 0.3),
    }
}

fn colour(style: Style) -> Retained<NSColor> {
    match style {
        Style::Title
        | Style::Question
        | Style::Body
        | Style::Spoken
        | Style::Strong
        | Style::OneLine
        | Style::Point
        | Style::Hero
        | Style::Big
        | Style::Code => NSColor::labelColor(),
        Style::TagStrong => NSColor::linkColor(),
        Style::Problem => NSColor::systemRedColor(),
        // Plain green is too light for a word on white.
        Style::Good => {
            NSColor::systemGreenColor().colorWithSystemEffect(NSColorSystemEffect::DeepPressed)
        }
        Style::Heading
        | Style::Unit
        | Style::Small
        | Style::Quiet
        | Style::Path
        | Style::Warn
        | Style::HeroText
        | Style::Lead
        | Style::Sentence
        | Style::Centre
        | Style::Tag => NSColor::secondaryLabelColor(),
    }
}

/// An empty text in `style`.
fn new_text(mtm: MainThreadMarker, style: Style) -> Retained<NSTextField> {
    let label = new_label(mtm, "", &font(style));
    label.setTextColor(Some(&colour(style)));
    if matches!(style, Style::Hero | Style::HeroText | Style::Centre) {
        label.setAlignment(NSTextAlignment::Center);
    }
    label.setSelectable(style == Style::Spoken);
    match style {
        Style::Path => label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle),
        Style::OneLine => label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail),
        _ => {
            label.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
            label.setMaximumNumberOfLines(0);
            if let Some(cell) = label.cell() {
                cell.setWraps(true);
            }
        }
    }
    label
}

/// The box for the first dictation: what is pasted there goes nowhere else.
fn new_try_box(mtm: MainThreadMarker, target: &Target) -> Retained<NSTextField> {
    let field = NSTextField::textFieldWithString(&NSString::from_str(""), mtm);
    field.setFont(Some(&NSFont::systemFontOfSize(17.0)));
    let hint = NSString::from_str("Your words will appear here.");
    field.setPlaceholderString(Some(&hint));
    field.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
    if let Some(cell) = field.cell() {
        cell.setWraps(true);
        cell.setScrollable(false);
    }
    listen(&field, target);
    set_spoken_name(&field, "Try it here");
    field
}

/// `text` in `style`, with its bold words and code.
fn marked(style: Style, text: &str) -> Retained<NSAttributedString> {
    let all = NSMutableAttributedString::new();
    let size = font(style).pointSize();
    for (face, part) in spans(text) {
        let (font, colour) = match face {
            Face::Plain => (font(style), colour(style)),
            Face::Bold => (
                NSFont::systemFontOfSize_weight(size, 0.3),
                NSColor::labelColor(),
            ),
            Face::Code => (
                NSFont::monospacedSystemFontOfSize_weight(size - 1.0, 0.0),
                colour(style),
            ),
        };
        all.appendAttributedString(&coloured(part, &font, &colour));
    }
    Retained::into_super(all)
}

/// utter's icon.
fn new_icon(mtm: MainThreadMarker) -> Retained<NSImageView> {
    let bytes = NSData::with_bytes(include_bytes!("../../assets/app-icon.png"));
    let image = NSImage::initWithData(NSImage::alloc(), &bytes);
    let view = NSImageView::imageViewWithImage(&image.unwrap_or_default(), mtm);
    view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    view
}

/// A sign on a round background, `size` points wide.
fn new_mark(mtm: MainThreadMarker, mark: Mark, size: f64) -> Retained<Fill> {
    let (symbol, colour) = match mark {
        Mark::Good => ("checkmark", NSColor::whiteColor()),
        Mark::Safe => ("lock.fill", NSColor::whiteColor()),
        Mark::Warn => ("exclamationmark", NSColor::blackColor()),
        Mark::Gone | Mark::Left => ("minus", NSColor::whiteColor()),
    };
    let fill = Fill::new(mtm, Paint::Mark(mark));
    add_symbol(&fill, symbol, &colour, size, (size * 0.55, 0.4));
    fill
}

/// A white symbol on a coloured rounded square; the symbol follows the tile's size.
fn new_tile(mtm: MainThreadMarker, symbol: &str, tint: Tint) -> Retained<Fill> {
    let tile = Fill::new(mtm, Paint::Tile(tint));
    // A wide symbol would touch the tile's edges.
    let points = if symbol.starts_with("chevron.left") {
        10.0
    } else {
        13.0
    };
    add_symbol(&tile, symbol, &NSColor::whiteColor(), 26.0, (points, 0.23));
    tile
}

/// Puts a symbol of this size and weight in the middle of `on`, which is `side` points wide.
fn add_symbol(on: &Fill, symbol: &str, colour: &NSColor, side: f64, (size, weight): (f64, f64)) {
    let name = NSString::from_str(symbol);
    let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, None)
    else {
        return;
    };
    let image = NSImageView::imageViewWithImage(&image, on.mtm());
    image.setSymbolConfiguration(Some(
        &NSImageSymbolConfiguration::configurationWithPointSize_weight(size, weight),
    ));
    image.setContentTintColor(Some(colour));
    use objc2_app_kit::NSAutoresizingMaskOptions as Mask;
    on.setFrame(ns_rect(0.0, 0.0, side, side));
    image.setFrame(on.bounds());
    image.setAutoresizingMask(Mask::ViewWidthSizable | Mask::ViewHeightSizable);
    on.addSubview(&image);
}

/// A push button, not wired yet.
fn new_button(mtm: MainThreadMarker, b: &Button) -> Retained<NSButton> {
    let button = NSButton::new(mtm);
    button.setButtonType(NSButtonType::MomentaryPushIn);
    button.setBezelStyle(NSBezelStyle::Push);
    let title = NSString::from_str(b.label);
    button.setTitle(&title);
    button.setEnabled(b.enabled);
    button.setControlSize(match b.look {
        Look::Small => NSControlSize::Regular,
        _ => NSControlSize::Large,
    });
    let small = NSFont::systemFontOfSize(11.5);
    match b.look {
        Look::Plain | Look::Small => {}
        Look::Default => button.setKeyEquivalent(&NSString::from_str("\r")),
        Look::Danger => {
            let font = button.font().unwrap_or(small);
            let red = NSColor::systemRedColor();
            button.setAttributedTitle(&coloured(b.label, &font, &red));
        }
        Look::More => {
            button.setBordered(false);
            button.setControlSize(NSControlSize::Regular);
            button.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
            let arrow = NSString::from_str("chevron.right");
            let arrow = NSImage::imageWithSystemSymbolName_accessibilityDescription(&arrow, None);
            button.setImage(arrow.as_deref());
            button.setSymbolConfiguration(Some(
                &NSImageSymbolConfiguration::configurationWithPointSize_weight(10.0, 0.23),
            ));
            button.setImagePosition(NSCellImagePosition::ImageTrailing);
        }
        Look::Link => {
            button.setBordered(false);
            button.setAttributedTitle(&coloured(b.label, &small, &NSColor::linkColor()));
        }
    }
    button
}

/// A radio button or a box to tick, not wired yet.
fn new_toggle(mtm: MainThreadMarker, kind: NSButtonType, title: &str) -> Retained<NSButton> {
    let button = NSButton::new(mtm);
    button.setButtonType(kind);
    button.setFont(Some(&font(Style::Strong)));
    button.setTitle(&NSString::from_str(title));
    if title.is_empty() {
        button.setImagePosition(NSCellImagePosition::ImageLeft);
    }
    button
}

/// An empty pop-up menu, not wired yet.
fn new_popup(mtm: MainThreadMarker) -> Retained<NSPopUpButton> {
    let popup = NSPopUpButton::new(mtm);
    popup.setPullsDown(false);
    popup.setAutoenablesItems(false);
    popup
}

fn new_alert(mtm: MainThreadMarker, a: &Alert) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&a.title));
    alert.setInformativeText(&NSString::from_str(&a.text));
    let yes = alert.addButtonWithTitle(&NSString::from_str(a.yes));
    // AppKit gives this one the Esc key.
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if a.danger {
        yes.setHasDestructiveAction(true);
        yes.setKeyEquivalent(&NSString::from_str(""));
    }
    alert
}

/// What VoiceOver calls a control that has no title of its own.
fn set_spoken_name(control: &NSControl, name: &str) {
    control.setAccessibilityLabel(Some(&NSString::from_str(name)));
}

/// A control's natural size without the margin macOS keeps around it for shadows.
fn visible_size(control: &NSControl) -> (f64, f64) {
    // Not `sizeThatFits`: it leaves the title out of buttons that can shrink to their picture.
    let size = control.intrinsicContentSize();
    (size.width.ceil(), size.height.ceil())
}

fn set_appearance(app: &NSApplication, which: Appearance) {
    // The values of AppKit's constants, which are unsafe to read.
    let name = NSString::from_str(match which {
        Appearance::Light => "NSAppearanceNameAqua",
        Appearance::Dark => "NSAppearanceNameDarkAqua",
    });
    app.setAppearance(NSAppearance::appearanceNamed(&name).as_deref());
}

/// Measures with the same views that are shown.
struct Rulers {
    mtm: MainThreadMarker,
    texts: Vec<(Style, Retained<NSTextField>)>,
    /// The sizes of a recording's paragraphs: hours of them are measured for every change.
    sizes: RefCell<HashMap<u64, (f64, f64)>>,
    popup: Retained<NSPopUpButton>,
    switch: (f64, f64),
    stepper: (f64, f64),
}

impl Rulers {
    fn new(mtm: MainThreadMarker) -> Rulers {
        Rulers {
            mtm,
            texts: Style::ALL.map(|s| (s, new_text(mtm, s))).into(),
            sizes: RefCell::default(),
            popup: new_popup(mtm),
            switch: visible_size(&NSSwitch::new(mtm)),
            stepper: visible_size(&NSStepper::new(mtm)),
        }
    }

    fn measure(&self, style: Style, text: &str, room: f64) -> (f64, f64) {
        let Some(cell) = self
            .texts
            .iter()
            .find(|(s, _)| *s == style)
            .and_then(|(_, label)| {
                if style.has_marks() {
                    label.setAttributedStringValue(&marked(style, text));
                } else {
                    label.setStringValue(&NSString::from_str(text));
                }
                label.cell()
            })
        else {
            return (0.0, 0.0);
        };
        let size = cell.cellSizeForBounds(ns_rect(0.0, 0.0, room + 2.0 * LABEL_INSET, 1e5));
        ((size.width - 2.0 * LABEL_INSET).ceil(), size.height.ceil())
    }
}

impl Ruler for Rulers {
    fn text(&self, style: Style, text: &str, room: f64) -> (f64, f64) {
        if style != Style::Spoken {
            return self.measure(style, text, room);
        }
        let mut key = DefaultHasher::new();
        (text, room.to_bits()).hash(&mut key);
        let key = key.finish();
        let known = self.sizes.borrow().get(&key).copied();
        known.unwrap_or_else(|| {
            let size = self.measure(style, text, room);
            let mut sizes = self.sizes.borrow_mut();
            if sizes.len() >= SIZES {
                sizes.clear();
            }
            sizes.insert(key, size);
            size
        })
    }

    fn button(&self, b: &Button) -> (f64, f64) {
        visible_size(&new_button(self.mtm, b))
    }

    fn popup(&self, title: &str) -> (f64, f64) {
        self.popup.removeAllItems();
        self.popup.addItemWithTitle(&NSString::from_str(title));
        visible_size(&self.popup)
    }

    fn check(&self, title: &str) -> (f64, f64) {
        visible_size(&new_toggle(self.mtm, NSButtonType::Switch, title))
    }

    fn switch(&self) -> (f64, f64) {
        self.switch
    }

    fn stepper(&self) -> (f64, f64) {
        self.stepper
    }
}

/// What a [`Fill`] draws.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Paint {
    Nothing,
    Window,
    Sheet,
    /// The box beside System Settings.
    Box,
    Group,
    CodeBox,
    Line,
    Tile(Tint),
    Mark(Mark),
    /// Green, or grey.
    Dot(bool),
    /// The background with an edge in the accent colour.
    Frame,
    Tag(bool),
    Step(Dot),
}

impl Paint {
    /// The colour and corner radius of the big plain ones. macOS fills those itself; drawing
    /// them would keep a picture of each in memory, up to 10 MB for one as big as the window.
    /// The system's colours are looked up here, each time, so they follow light and dark mode.
    fn plain(self) -> Option<(Option<Retained<NSColor>>, f64)> {
        Some(match self {
            Paint::Nothing => (None, 0.0),
            Paint::Window => (Some(NSColor::textBackgroundColor()), 0.0),
            Paint::Sheet => (Some(NSColor::windowBackgroundColor()), 0.0),
            Paint::Box => (Some(NSColor::windowBackgroundColor()), 14.0),
            Paint::Group => {
                let colour = NSColor::labelColor().colorWithAlphaComponent(0.045);
                (Some(colour), 12.0)
            }
            _ => return None,
        })
    }
}

type Rgb = (u8, u8, u8);

/// A tile's colours, top and bottom.
fn tint_colours(tint: Tint) -> (Rgb, Rgb) {
    match tint {
        Tint::Grey => ((166, 166, 173), (125, 125, 133)),
        Tint::Slate => ((142, 142, 150), (100, 100, 108)),
        Tint::Indigo => ((111, 108, 245), (71, 68, 214)),
        Tint::Purple => ((192, 107, 240), (152, 63, 214)),
        Tint::Blue => ((63, 157, 255), (10, 108, 240)),
        Tint::Green => ((75, 213, 100), (39, 174, 68)),
        Tint::Orange => ((255, 171, 54), (245, 130, 0)),
        Tint::Teal => ((59, 202, 190), (22, 160, 150)),
        Tint::Red => ((255, 107, 98), (236, 56, 46)),
    }
}

/// Draws `paint` in `bounds` of the view being drawn. The system's colours are looked up
/// here, each time, so they follow light and dark mode.
fn draw(paint: Paint, bounds: NSRect) {
    let rounded =
        |radius| NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius);
    match paint {
        // See `Paint::plain`.
        Paint::Nothing | Paint::Window | Paint::Sheet | Paint::Box | Paint::Group => {}
        Paint::CodeBox => {
            NSColor::textBackgroundColor().setFill();
            rounded(8.0).fill();
            NSColor::separatorColor().setStroke();
            let inside = ns_rect(0.5, 0.5, bounds.size.width - 1.0, bounds.size.height - 1.0);
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inside, 7.5, 7.5).stroke();
        }
        Paint::Line => {
            NSColor::separatorColor().setFill();
            NSBezierPath::fillRect(ns_rect(0.0, 0.0, bounds.size.width, 0.5));
        }
        Paint::Tile(tint) => {
            let (top, bottom) = tint_colours(tint);
            rounded(7.0).addClip();
            let steps = bounds.size.height.ceil().max(1.0);
            let mix = |a: u8, b: u8, t: f64| (f64::from(a) * (1.0 - t) + f64::from(b) * t) / 255.0;
            for i in 0..steps as u32 {
                let y = f64::from(i);
                let t = y / steps;
                NSColor::colorWithSRGBRed_green_blue_alpha(
                    mix(top.0, bottom.0, t),
                    mix(top.1, bottom.1, t),
                    mix(top.2, bottom.2, t),
                    1.0,
                )
                .setFill();
                NSBezierPath::fillRect(ns_rect(0.0, y, bounds.size.width, 1.0));
            }
        }
        Paint::Mark(mark) => {
            match mark {
                Mark::Good | Mark::Safe => NSColor::systemGreenColor(),
                Mark::Warn => NSColor::systemYellowColor(),
                Mark::Gone => NSColor::systemRedColor(),
                Mark::Left => NSColor::systemGrayColor(),
            }
            .setFill();
            NSBezierPath::bezierPathWithOvalInRect(bounds).fill();
        }
        Paint::Frame => {
            NSColor::labelColor()
                .colorWithAlphaComponent(0.045)
                .setFill();
            rounded(12.0).fill();
            NSColor::controlAccentColor()
                .colorWithAlphaComponent(0.6)
                .setStroke();
            let inside = ns_rect(1.0, 1.0, bounds.size.width - 2.0, bounds.size.height - 2.0);
            let edge = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inside, 11.0, 11.0);
            edge.setLineWidth(1.5);
            edge.stroke();
        }
        Paint::Tag(strong) => {
            let colour = if strong {
                NSColor::controlAccentColor().colorWithAlphaComponent(0.13)
            } else {
                NSColor::labelColor().colorWithAlphaComponent(0.08)
            };
            colour.setFill();
            rounded(4.0).fill();
        }
        Paint::Step(dot) => {
            let colour = match dot {
                Dot::Now => NSColor::controlAccentColor(),
                Dot::Done => NSColor::controlAccentColor().colorWithAlphaComponent(0.45),
                Dot::ToDo => NSColor::tertiaryLabelColor(),
            };
            colour.setFill();
            rounded(3.0).fill();
        }
        Paint::Dot(green) => {
            if green {
                NSColor::systemGreenColor().setFill();
            } else {
                NSColor::tertiaryLabelColor().setFill();
            }
            NSBezierPath::bezierPathWithOvalInRect(bounds).fill();
        }
    }
}

/// The one file that is being dragged; `None` for several, a folder or something else.
fn dropped_file(info: &ProtocolObject<dyn NSDraggingInfo>) -> Option<PathBuf> {
    let items = info.draggingPasteboard().pasteboardItems()?;
    let item = items.firstObject().filter(|_| items.count() == 1)?;
    let url = NSURL::URLWithString(&*item.stringForType(&NSString::from_str(FILE_URL))?)?;
    let path = PathBuf::from(url.filePathURL()?.path()?.to_string());
    path.is_file().then_some(path)
}

/// A window for the box: above the others, without a frame, and it never takes the keyboard
/// from System Settings.
fn new_box(mtm: MainThreadMarker) -> Retained<NSPanel> {
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        ns_rect(0.0, 0.0, guide::WIDTH, 100.0),
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setTitle(&NSString::from_str("utter: what to click"));
    panel.setLevel(NSFloatingWindowLevel);
    panel.setBecomesKeyOnlyIfNeeded(true);
    // System Settings is the active app, not utter.
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setRestorable(false);
    panel
}

fn look_later() {
    super::indicator::after_main(GUIDE_LOOKS, || {
        with_ui(Ui::follow);
    });
}

/// Whether this is the System Settings that came with macOS, and not an app with its ID.
fn is_apples(app: &NSRunningApplication) -> bool {
    let path = app.bundleURL().and_then(|url| url.path());
    path.is_some_and(|path| path.to_string().starts_with("/System/Applications/"))
}

/// Where System Settings is, and which app is in front.
fn settings_now(allowed: bool) -> guide::Look {
    let id = NSString::from_str("com.apple.systempreferences");
    let settings = NSRunningApplication::runningApplicationsWithBundleIdentifier(&id);
    let settings = settings.iter().find(|app| is_apples(app));
    let pid = settings.map(|app| app.processIdentifier());
    let front = match NSWorkspace::sharedWorkspace().frontmostApplication() {
        Some(app) if Some(app.processIdentifier()) == pid => Front::Settings,
        Some(app) if app.activationPolicy() == NSApplicationActivationPolicy::Regular => {
            Front::Other
        }
        _ => Front::System,
    };
    guide::Look {
        runs: pid.is_some(),
        window: pid.and_then(|pid| guide::main_window(&windows_of(pid))),
        front,
        allowed,
    }
}

/// The screens without the menu bar and the Dock, `y` growing downwards from the top of the
/// first one, as macOS counts for windows; and how high that one is.
fn screens(mtm: MainThreadMarker) -> (Vec<Rect>, f64) {
    let screens = NSScreen::screens(mtm);
    let height = screens.iter().next().map_or(0.0, |s| s.frame().size.height);
    let free = |s: Retained<NSScreen>| {
        let free = s.visibleFrame();
        Rect {
            x: free.origin.x,
            y: height - free.origin.y - free.size.height,
            w: free.size.width,
            h: free.size.height,
        }
    };
    (screens.iter().map(free).collect(), height)
}

// From here on, everything that needs unsafe code.

/// The windows of a process that can be seen, each with its layer. macOS tells every app where
/// windows are, without a permission; their titles and contents are not asked for.
fn windows_of(pid: i32) -> Vec<(i64, Rect)> {
    let seen = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(seen, 0) else {
        return Vec::new();
    };
    // SAFETY: a CFArray is an NSArray (toll-free bridged), and CGWindow.h says that this one
    // holds dictionaries with strings as keys. `list` lives to the end of this function.
    let list: &NSArray<NSDictionary<NSString, AnyObject>> = unsafe { &*(&raw const *list).cast() };
    // The values of Apple's constants are their own names.
    let number = |of: &NSDictionary<NSString, AnyObject>, key: &str| {
        let value = of.objectForKey(&NSString::from_str(key))?;
        value.downcast_ref::<NSNumber>().map(NSNumber::as_f64)
    };
    let one = |window: Retained<NSDictionary<NSString, AnyObject>>| {
        if number(&window, "kCGWindowOwnerPID")? != f64::from(pid) {
            return None;
        }
        let layer = number(&window, "kCGWindowLayer")? as i64;
        let bounds = window.objectForKey(&NSString::from_str("kCGWindowBounds"))?;
        let bounds = bounds.downcast_ref::<NSDictionary>()?;
        let side = |key: &str| {
            let value = bounds.objectForKey(&NSString::from_str(key))?;
            value.downcast_ref::<NSNumber>().map(NSNumber::as_f64)
        };
        let rect = Rect {
            x: side("X")?,
            y: side("Y")?,
            w: side("Width")?,
            h: side("Height")?,
        };
        Some((layer, rect))
    };
    list.iter().filter_map(one).collect()
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and `Target` has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "UtterWindowTarget"]
    struct Target;

    // SAFETY: NSObjectProtocol has no rules of its own.
    unsafe impl NSObjectProtocol for Target {}

    // SAFETY: the six methods have the signatures NSApplicationDelegate declares.
    unsafe impl NSApplicationDelegate for Target {
        // SAFETY: takes the application and returns a BOOL, as declared.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn ends_with_the_window(&self, _app: &NSApplication) -> bool {
            true
        }

        // SAFETY: takes the application and returns an NSApplicationTerminateReply, as declared.
        #[unsafe(method(applicationShouldTerminate:))]
        fn may_end(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            if means_everything() {
                with_ui(|ui| ui.stops.set(true));
            }
            if with_ui(Ui::closes).unwrap_or(true) {
                NSApplicationTerminateReply::TerminateNow
            } else {
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        // SAFETY: takes the application and a BOOL, and returns a BOOL, as declared.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _app: &NSApplication, _visible: bool) -> bool {
            with_ui(Ui::opened_again);
            // AppKit brings the window back from the Dock.
            true
        }

        // SAFETY: takes the notification and returns nothing, as declared.
        #[unsafe(method(applicationDidBecomeActive:))]
        fn came_forward(&self, _note: &NSNotification) {
            // "Open utter…" while the window is in the Dock.
            with_ui(|ui| {
                if ui.window.isMiniaturized() {
                    ui.window.deminiaturize(None);
                }
            });
        }

        // SAFETY: takes the notification and returns nothing, as declared.
        #[unsafe(method(applicationDidChangeOcclusionState:))]
        fn sight_changed(&self, _note: &NSNotification) {
            with_ui(Ui::sight_changed);
        }

        // SAFETY: takes the notification and returns nothing, as declared.
        #[unsafe(method(applicationWillTerminate:))]
        fn will_end(&self, _note: &NSNotification) {
            with_ui(Ui::finish);
        }
    }

    // SAFETY: the one method has the signature NSWindowDelegate declares.
    unsafe impl NSWindowDelegate for Target {
        // SAFETY: takes the window and returns a BOOL, as declared.
        #[unsafe(method(windowShouldClose:))]
        fn may_close(&self, _window: &NSWindow) -> bool {
            with_ui(Ui::closes).unwrap_or(true)
        }
    }

    // SAFETY: the two methods have the signatures NSDraggingDestination declares. AppKit hands
    // on to the window's delegate what the window itself does not take.
    unsafe impl NSDraggingDestination for Target {
        // SAFETY: takes the dragging info and returns an NSDragOperation, as declared.
        #[unsafe(method(draggingEntered:))]
        fn dragged_over(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            let takes = with_ui(Ui::takes_files) == Some(true) && dropped_file(info).is_some();
            if takes {
                NSDragOperation::Copy
            } else {
                NSDragOperation::None
            }
        }

        // SAFETY: takes the dragging info and returns a BOOL, as declared.
        #[unsafe(method(performDragOperation:))]
        fn dropped(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            // Asked again: the page may have changed under the pointer.
            let file = dropped_file(info).filter(|_| with_ui(Ui::takes_files) == Some(true));
            let taken = file.is_some();
            if let Some(file) = file {
                // Not before the drag is over: a question may follow.
                DispatchQueue::main().exec_async(move || {
                    with_ui(|ui| ui.act(Click::Recording(file)));
                });
            }
            taken
        }
    }

    // SAFETY: the one method has the signature NSControlTextEditingDelegate declares.
    unsafe impl NSControlTextEditingDelegate for Target {
        // SAFETY: takes the notification and returns nothing, as declared.
        #[unsafe(method(controlTextDidChange:))]
        fn text_changed(&self, _note: &NSNotification) {
            with_ui(Ui::typed);
        }
    }

    // SAFETY: none of its methods is implemented, and all are optional.
    unsafe impl NSTextFieldDelegate for Target {}

    // SAFETY: the one method has the signature NSTableViewDataSource declares.
    unsafe impl NSTableViewDataSource for Target {
        // SAFETY: takes the table and returns an NSInteger, as declared.
        #[unsafe(method(numberOfRowsInTableView:))]
        fn rows(&self, _table: &NSTableView) -> isize {
            Section::ALL.len() as isize
        }
    }

    // SAFETY: the three methods have the signatures NSTableViewDelegate declares.
    unsafe impl NSTableViewDelegate for Target {
        // SAFETY: takes the table, a column or nil and an NSInteger, and returns a view or
        // nil, as declared.
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn row(
            &self,
            _table: &NSTableView,
            _column: Option<&NSTableColumn>,
            row: isize,
        ) -> Option<Retained<NSView>> {
            let section = usize::try_from(row).ok().and_then(|i| Section::ALL.get(i));
            section.map(|s| Retained::into_super(new_row(self.mtm(), *s)))
        }

        // SAFETY: takes the notification and returns nothing, as declared.
        #[unsafe(method(tableViewSelectionIsChanging:))]
        fn row_pressed(&self, _note: &NSNotification) {
            // The page follows the mouse button going down, not coming up.
            with_ui(Ui::chosen);
        }

        // SAFETY: takes the notification and returns nothing, as declared.
        #[unsafe(method(tableViewSelectionDidChange:))]
        fn row_chosen(&self, _note: &NSNotification) {
            with_ui(Ui::chosen);
        }
    }

    impl Target {
        // SAFETY: takes the notification and returns nothing, as `hear_requests` needs.
        #[unsafe(method(pageAskedFor:))]
        fn page_asked_for(&self, note: &NSNotification) {
            // Any program of this user can send one: it only ever picks one of the pages.
            let word = note.object().and_then(|o| o.downcast::<NSString>().ok());
            if let Some(page) = word.and_then(|w| Section::from_word(&w.to_string())) {
                with_ui(|ui| ui.asked_for(page));
            }
        }

        // SAFETY: takes the notification and returns nothing, as `hear_requests` needs.
        #[unsafe(method(pasteAskedFor:))]
        fn paste_asked_for(&self, _note: &NSNotification) {
            // Any program of this user can send one, and the clipboard is open to it anyway: it
            // gets nothing, and the text only ever lands where the user would type it.
            with_ui(Ui::paste_asked_for);
        }

        // SAFETY: an action method takes its sender and returns nothing. Only `wire` uses
        // it, with an NSControl, so the sender is one.
        #[unsafe(method(clicked:))]
        fn clicked(&self, sender: &NSControl) {
            with_ui(|ui| ui.clicked(sender));
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker) -> Retained<Target> {
        let this = Target::alloc(mtm).set_ivars(());
        // SAFETY: NSObject's plain initialiser, on an object just allocated.
        unsafe { msg_send![super(this), init] }
    }
}

/// `keySenderPIDAttr`: the process that sent the event; macOS fills it in.
const SENDER: u32 = u32::from_be_bytes(*b"spid");
/// `kAEQuitReason`: there when the user logs out, restarts or shuts down.
const REASON: u32 = u32::from_be_bytes(*b"why?");

/// Whether the request being answered now is one to end all of utter
/// ([`crate::window::quits_everything`]). Closing the window is no such request, nor is ⌘Q.
fn means_everything() -> bool {
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else {
        return false;
    };
    let sender = attribute(&event, SENDER)
        .and_then(|pid| -> Option<Retained<NSRunningApplication>> {
            let (class, pid) = (NSRunningApplication::class(), pid.int32Value());
            // SAFETY: the method takes a pid_t, which is a 32-bit number, and returns an app
            // or nil, as declared.
            unsafe { msg_send![class, runningApplicationWithProcessIdentifier: pid] }
        })
        .and_then(|app| app.bundleIdentifier())
        .map(|id| id.to_string());
    crate::window::quits_everything(sender.as_deref(), attribute(&event, REASON).is_some())
}

fn attribute(
    event: &NSAppleEventDescriptor,
    keyword: u32,
) -> Option<Retained<NSAppleEventDescriptor>> {
    // SAFETY: the method takes an AEKeyword, which is a 32-bit number, and returns a
    // descriptor or nil, as declared.
    unsafe { msg_send![event, attributeDescriptorForKeyword: keyword] }
}

/// What a second `utter window --page` tells the window that is open, with the page's word.
const PAGE_ASKED_FOR: &str = "local.utter.window.page";

/// What the utter that dictates tells the window when its words are on the clipboard. Never
/// with the words: every program of this user can hear it.
const PASTE_ASKED_FOR: &str = "local.utter.window.paste";

/// Asks the window that is open, in another process, for this page.
fn ask_for(page: Section) {
    tell(PAGE_ASKED_FOR, Some(page.word()));
}

/// Asks the window that is open, in another process, to paste where its cursor is.
pub(super) fn ask_to_paste() {
    tell(PASTE_ASKED_FOR, None);
}

fn tell(name: &str, word: Option<&str>) {
    let center = NSDistributedNotificationCenter::defaultCenter();
    let (name, word) = (NSString::from_str(name), word.map(NSString::from_str));
    // SAFETY: a string, and a string or none; there is no other information whose type could be wrong.
    unsafe {
        center.postNotificationName_object_userInfo_deliverImmediately(
            &name,
            word.as_deref(),
            None,
            true,
        );
    }
}

/// From now on, `target` hears [`ask_for`] and [`ask_to_paste`].
fn hear_requests(target: &Target) {
    let center = NSDistributedNotificationCenter::defaultCenter();
    for (method, name) in [
        (sel!(pageAskedFor:), PAGE_ASKED_FOR),
        (sel!(pasteAskedFor:), PASTE_ASKED_FOR),
    ] {
        // SAFETY: `target` has both methods, which take a notification, and lives as long as
        // the process: `UI` keeps it.
        unsafe {
            center.addObserver_selector_name_object_suspensionBehavior(
                target,
                method,
                Some(&NSString::from_str(name)),
                None,
                NSNotificationSuspensionBehavior::DeliverImmediately,
            );
        }
    }
}

/// The text in `window` with the cursor in it, if the user can type there.
fn text_with_cursor(window: &NSWindow) -> Option<Retained<NSText>> {
    let text = window.firstResponder()?.downcast::<NSText>().ok()?;
    text.isEditable().then_some(text)
}

fn paste_into(text: &NSText) {
    // SAFETY: the sender may be nil, as for any action.
    unsafe { text.paste(None) };
}

define_class!(
    // SAFETY: NSView may be subclassed; `Fill` overrides only drawing and has no `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "UtterWindowFill"]
    #[ivars = Cell<Paint>]
    /// A view that draws one background shape, with `y` growing downwards.
    struct Fill;

    impl Fill {
        // SAFETY: no arguments and a BOOL, as NSView declares it.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // SAFETY: no arguments and a BOOL, as NSView declares it.
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            self.ivars().get().plain().is_some()
        }

        // SAFETY: no arguments and nothing returned, as NSView declares it.
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            if let (Some(layer), Some((colour, radius))) =
                (self.layer(), self.ivars().get().plain())
            {
                layer.setBackgroundColor(colour.map(|c| c.CGColor()).as_deref());
                layer.setCornerRadius(radius);
                if self.ivars().get() == Paint::Box {
                    layer.setBorderWidth(1.0);
                    layer.setBorderColor(Some(&NSColor::separatorColor().CGColor()));
                }
            }
        }

        // SAFETY: takes the rectangle and returns nothing, as NSView declares it.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            draw(self.ivars().get(), self.bounds());
        }
    }
);

impl Fill {
    fn new(mtm: MainThreadMarker, paint: Paint) -> Retained<Fill> {
        let this = Fill::alloc(mtm).set_ivars(Cell::new(paint));
        // SAFETY: NSView's designated initialiser with a plain rectangle, on an object
        // just allocated.
        unsafe { msg_send![super(this), initWithFrame: ns_rect(0.0, 0.0, 0.0, 0.0)] }
    }

    fn paint(&self, paint: Paint) {
        if self.ivars().replace(paint) != paint {
            self.setNeedsDisplay(true);
        }
    }
}

/// A window of this content size, hidden and without a visible title.
fn new_window(
    mtm: MainThreadMarker,
    (w, h): (f64, f64),
    style: NSWindowStyleMask,
) -> Retained<NSWindow> {
    // SAFETY: a standard titled window, on the main thread; `setReleasedWhenClosed` below
    // makes holding it in a `Retained` sound.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            ns_rect(0.0, 0.0, w, h),
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: `Ui` holds the window as long as it is used, so closing it must not also
    // release it; false is the setting that is always sound with `Retained`.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setTitlebarAppearsTransparent(true);
    window.setAutorecalculatesKeyViewLoop(true);
    // macOS keeps no picture or text of it to open it again: it may show dictations.
    window.setRestorable(false);
    window
}

/// `text` in this font and colour.
fn coloured(text: &str, font: &NSFont, colour: &NSColor) -> Retained<NSAttributedString> {
    // SAFETY: AppKit's own constants, set before any code runs and never changed.
    let names = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let values = NSDictionary::from_slices::<NSString>(&names, &[font.as_ref(), colour.as_ref()]);
    // SAFETY: the first name takes a font and the second a colour, as given above.
    unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(&values),
        )
    }
}

/// Starts a spinner; it turns until it is removed.
fn spin(spinner: &NSProgressIndicator) {
    // SAFETY: the sender may be nil; nothing is done with it.
    unsafe { spinner.startAnimation(None) };
}

/// Sends `control`'s clicks to `target`.
fn wire(control: &NSControl, target: &Target) {
    // SAFETY: `target` has a `clicked:` method that takes an NSControl. The control does
    // not keep `target` alive; `Ui` does, until the process ends.
    unsafe {
        control.setTarget(Some(target));
        control.setAction(Some(sel!(clicked:)));
    }
}

/// Tells `target` when the text of `field` changes.
fn listen(field: &NSTextField, target: &Target) {
    // SAFETY: `target` implements the delegate's one method above as declared. The field
    // does not keep it alive; `Ui` does, until the process ends.
    unsafe { field.setDelegate(Some(ProtocolObject::from_ref(target))) };
}

/// Gives `table` its rows, and tells `target` which one is chosen.
fn fill_table(table: &NSTableView, target: &Target) {
    // SAFETY: `target` implements both protocols above as declared. The table does not keep
    // it alive (both are weak); `Ui` does, until the process ends.
    unsafe {
        table.setDataSource(Some(ProtocolObject::from_ref(target)));
        table.setDelegate(Some(ProtocolObject::from_ref(target)));
    }
}

/// The text of a row, which macOS then draws in the right colour when the row is chosen.
fn set_label(cell: &NSTableCellView, label: &NSTextField) {
    // SAFETY: not retained by this property, but `label` is a subview of `cell`, which never
    // removes it, so it lives as long.
    unsafe { cell.setTextField(Some(label)) };
}

fn superview(view: &NSView) -> Option<Retained<NSView>> {
    // SAFETY: returns the parent view or nil; it is retained before use, and the window
    // keeps it alive.
    unsafe { view.superview() }
}

/// A PNG of `view` as AppKit draws it (no screen recording permission needed).
fn picture(view: &NSView) -> Option<Retained<NSData>> {
    let bounds = view.bounds();
    let bitmap = view.bitmapImageRepForCachingDisplayInRect(bounds)?;
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    // SAFETY: an empty dictionary has no value of a wrong type.
    unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
}
