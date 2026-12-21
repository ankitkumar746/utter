//! The floating indicator (plan M7): a small capsule at the bottom centre of the screen
//! with the mouse pointer, above the Dock. It never takes focus or clicks. Main thread
//! only: [`set`] is called where the menu is refreshed; while it shows something, a chain
//! of 33 ms dispatch calls redraws it, and nothing runs while it is hidden.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBezierPath, NSColor, NSEvent, NSFont, NSImage, NSImageView,
    NSLineBreakMode, NSLineCapStyle, NSPanel, NSScreen, NSStatusWindowLevel, NSTextAlignment,
    NSTextField, NSView, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowSharingType, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CGFloat};
use objc2_core_graphics::CGColor;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CALayer, CATransaction};

use crate::indicator::{
    self, BAR_COUNT, BAR_MIN, HEIGHT, Level, Show, TEXT_X, WIDTH, WORDS_BARS_Y, WORDS_MARGIN,
    WORDS_TEXT_Y, WORDS_WIDTH, capsule_height, capsule_width, text_room,
};

const RADIUS: CGFloat = 19.0;
const WORDS_RADIUS: CGFloat = 24.0;
const MESSAGE_FONT: CGFloat = 12.0;
const WORDS_FONT: CGFloat = 13.0;
const GAP_ABOVE_DOCK: CGFloat = 15.0;
const LOGO_SIZE: CGFloat = 24.0;
const LOGO_CENTRE_X: CGFloat = 23.0;
const BARS_CENTRE_X: CGFloat = 97.0;
const BAR_WIDTH: CGFloat = 4.0;
const BAR_PITCH: CGFloat = 12.0;
const DOT_SIZE: CGFloat = 8.0;
const DOT_PITCH: CGFloat = 14.0;
const FRAME: Duration = Duration::from_millis(33);
/// Words slide at the display's usual rate.
const WORDS_FRAME: Duration = Duration::from_millis(16);
/// The faded left edge of the words.
const FADE: CGFloat = 26.0;

/// On every desktop (Space) and over full-screen apps. `CanJoinAllApplications` is what
/// Apple's DTS adds for a panel that must follow the user to every Space
/// (developer.apple.com/forums/thread/826308); without it the device check saw the
/// capsule stay on the desktop where it first appeared.
const ALL_SPACES: NSWindowCollectionBehavior = NSWindowCollectionBehavior(
    NSWindowCollectionBehavior::CanJoinAllSpaces.0
        | NSWindowCollectionBehavior::CanJoinAllApplications.0
        | NSWindowCollectionBehavior::FullScreenAuxiliary.0
        | NSWindowCollectionBehavior::Stationary.0
        | NSWindowCollectionBehavior::IgnoresCycle.0,
);

const CAPSULE: (u8, u8, u8, f64) = (28, 28, 32, 0.94);
const RIM: (u8, u8, u8, f64) = (70, 70, 80, 1.0);
const GREY: (u8, u8, u8, f64) = (150, 150, 170, 1.0);
const RED: (u8, u8, u8) = (214, 72, 72);
const PALE_RED: (u8, u8, u8) = (240, 150, 150);
const TEXT: (u8, u8, u8) = (235, 235, 240);

thread_local! {
    /// Main thread only (other threads see their own, empty, slot).
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

/// Builds the hidden capsule; `level` is the microphone's. Main thread, once.
pub fn install(mtm: MainThreadMarker, level: Level) {
    let panel = Panel::new(mtm, level);
    PANEL.with(|slot| *slot.borrow_mut() = Some(panel));
}

/// Shows `what`, with `words` for [`Show::Words`] (main thread). Does nothing before [`install`]. If the capsule is busy
/// (AppKit re-entered it while drawing), `retry` runs on the next turn to work out the
/// state again, so a stale one is never replayed.
pub fn set(what: Show, words: &str, retry: fn()) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let start = PANEL.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return None;
        };
        let p = guard.as_mut()?;
        if p.wanted != what {
            p.wanted = what;
            p.enter(what, mtm);
        }
        if what == Show::Words {
            p.say(words);
        }
        let animated = p.frame();
        Some(p.ticker.shown(animated))
    });
    match start {
        Some(true) => after_main(frame_time(what), tick),
        Some(false) => {}
        None if PANEL.with(|slot| slot.try_borrow().is_err()) => {
            DispatchQueue::main().exec_async(retry);
        }
        None => {}
    }
}

/// Whether screenshots, recordings and screen sharing may show the capsule (setting
/// `indicator_in_screen_capture`; off by default, user 2026-12-12).
pub fn set_capturable(on: bool) {
    PANEL.with(|slot| {
        if let Ok(guard) = slot.try_borrow()
            && let Some(p) = guard.as_ref()
        {
            p.panel.setSharingType(if on {
                NSWindowSharingType::ReadOnly
            } else {
                NSWindowSharingType::None
            });
        }
    });
}

/// Runs `f` on the main queue after `delay`. Use this, not `after` itself, whose closure
/// has no `'static` bound: this one requires it.
pub(crate) fn after_main(delay: Duration, f: impl FnOnce() + Send + 'static) {
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, f);
}

fn frame_time(what: Show) -> Duration {
    if what == Show::Words {
        WORDS_FRAME
    } else {
        FRAME
    }
}

/// One frame; re-arms itself while something is shown.
fn tick() {
    let again = PANEL.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return Some(FRAME);
        };
        let p = guard.as_mut()?;
        let animated = p.frame();
        p.ticker.ticked(animated).then(|| frame_time(p.wanted))
    });
    if let Some(wait) = again {
        after_main(wait, tick);
    }
}

struct Panel {
    level: Level,
    panel: Retained<NSPanel>,
    root: Retained<CALayer>,
    canvas: Retained<NSView>,
    logo: Retained<NSImageView>,
    logo_white: Retained<NSImage>,
    logo_red: Retained<NSImage>,
    label: Retained<NSTextField>,
    /// The live words: a line that slides inside a clipped room, with a faded left edge.
    room: Retained<NSView>,
    words: Retained<NSTextField>,
    /// Measures text in the words' font (never shown).
    ruler: Retained<NSTextField>,
    shown_words: String,
    words_x: CGFloat,
    words_target: CGFloat,
    last_frame: Instant,
    bars: Vec<Retained<CALayer>>,
    dots: Vec<Retained<CALayer>>,
    bar_colours: Vec<CFRetained<CGColor>>,
    bar_grey: CFRetained<CGColor>,
    wanted: Show,
    since: Instant,
    ticker: indicator::Ticker,
    smoothed: f32,
    still: bool,
}

impl Panel {
    fn new(mtm: MainThreadMarker, level: Level) -> Self {
        let rect = size_rect(WIDTH, HEIGHT);
        // Borderless + non-activating: showing it never activates utter, and a borderless
        // window refuses key and main status.
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            rect,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(true);
        // A panel hides when its app is not active; utter never is.
        panel.setHidesOnDeactivate(false);
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(ALL_SPACES);
        panel.setIgnoresMouseEvents(true);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        // Hidden from captures until the setting says otherwise.
        panel.setSharingType(NSWindowSharingType::None);

        let content = NSView::initWithFrame(NSView::alloc(mtm), rect);
        let root = CALayer::new();
        root.setFrame(rect);
        root.setBackgroundColor(Some(&rgba(CAPSULE)));
        root.setCornerRadius(RADIUS);
        root.setBorderWidth(1.0);
        root.setBorderColor(Some(&rgba(RIM)));

        let white = CGColor::new_srgb(1.0, 1.0, 1.0, 1.0);
        let mut bars = Vec::with_capacity(BAR_COUNT);
        let mut bar_colours = Vec::with_capacity(BAR_COUNT);
        for i in 0..BAR_COUNT {
            let (r, g, b) = indicator::bar_colour(i);
            bar_colours.push(rgba((r, g, b, 1.0)));
            let bar = CALayer::new();
            bar.setCornerRadius(BAR_WIDTH / 2.0);
            bar.setPosition(NSPoint::new(bar_x(i, BARS_CENTRE_X), HEIGHT / 2.0));
            bar.setBounds(size_rect(BAR_WIDTH, CGFloat::from(BAR_MIN)));
            bar.setHidden(true);
            root.addSublayer(&bar);
            bars.push(bar);
        }
        let mut dots = Vec::with_capacity(3);
        for i in 0..3 {
            let dot = CALayer::new();
            dot.setBackgroundColor(Some(&white));
            dot.setCornerRadius(DOT_SIZE / 2.0);
            dot.setBounds(size_rect(DOT_SIZE, DOT_SIZE));
            dot.setPosition(NSPoint::new(
                BARS_CENTRE_X + (i as CGFloat - 1.0) * DOT_PITCH,
                HEIGHT / 2.0,
            ));
            dot.setHidden(true);
            root.addSublayer(&dot);
            dots.push(dot);
        }
        // Layer-hosting view: the layer first, then wantsLayer.
        let canvas = NSView::initWithFrame(NSView::alloc(mtm), rect);
        canvas.setLayer(Some(&root));
        canvas.setWantsLayer(true);
        content.addSubview(&canvas);

        let logo_white = logo_image((255, 255, 255));
        let logo_red = logo_image(RED);
        let logo = NSImageView::imageViewWithImage(&logo_white, mtm);
        logo.setFrame(NSRect::new(
            NSPoint::new(LOGO_CENTRE_X - LOGO_SIZE / 2.0, (HEIGHT - LOGO_SIZE) / 2.0),
            NSSize::new(LOGO_SIZE, LOGO_SIZE),
        ));
        content.addSubview(&logo);

        let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        label.setHidden(true);
        content.addSubview(&label);

        let room = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(
                NSPoint::new(WORDS_MARGIN, WORDS_TEXT_Y - 11.0),
                NSSize::new(WORDS_WIDTH - 2.0 * WORDS_MARGIN, 22.0),
            ),
        );
        room.setWantsLayer(true);
        if let Some(layer) = room.layer() {
            layer.setMasksToBounds(true);
        }
        room.setHidden(true);
        let words_font = NSFont::systemFontOfSize_weight(WORDS_FONT, 0.23);
        let line = || {
            let t = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            t.setFont(Some(&words_font));
            t.setLineBreakMode(NSLineBreakMode::ByClipping);
            t.setTextColor(Some(&ns_rgb(TEXT)));
            t
        };
        let words = line();
        room.addSubview(&words);
        let fade = NSImageView::imageViewWithImage(&fade_image(22.0), mtm);
        fade.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(FADE, 22.0)));
        room.addSubview(&fade);
        content.addSubview(&room);

        panel.setContentView(Some(&content));
        Panel {
            room,
            words,
            ruler: line(),
            shown_words: String::new(),
            words_x: 0.0,
            words_target: 0.0,
            last_frame: Instant::now(),
            level,
            panel,
            root,
            canvas,
            logo,
            logo_white,
            logo_red,
            label,
            bars,
            dots,
            bar_colours,
            bar_grey: rgba(GREY),
            wanted: Show::Hidden,
            since: Instant::now(),
            ticker: indicator::Ticker::default(),
            smoothed: 0.0,
            still: false,
        }
    }

    /// Draws one frame; whether anything is shown (so whether another frame is needed).
    fn frame(&mut self) -> bool {
        let now = Instant::now();
        let t = if self.still {
            0.0
        } else {
            self.since.elapsed().as_secs_f32()
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let animated = match self.wanted {
            Show::Hidden | Show::Message { .. } => false,
            Show::Loading => {
                for (i, bar) in self.bars.iter().enumerate() {
                    let h = if self.still {
                        6.0
                    } else {
                        indicator::loading_height(i, t)
                    };
                    bar.setBounds(size_rect(BAR_WIDTH, CGFloat::from(h)));
                }
                !self.still
            }
            Show::Listening | Show::Words => {
                if self.wanted == Show::Words {
                    let dt = self.last_frame.elapsed().as_secs_f64();
                    self.words_x = indicator::slide(self.words_x, self.words_target, dt);
                    self.place_words();
                }
                self.smoothed = indicator::smooth(self.smoothed, self.level.get());
                for (i, bar) in self.bars.iter().enumerate() {
                    let h = indicator::listening_height(i, t, self.smoothed);
                    bar.setBounds(size_rect(BAR_WIDTH, CGFloat::from(h)));
                }
                true
            }
            Show::Transcribing => {
                for (i, dot) in self.dots.iter().enumerate() {
                    dot.setOpacity(if self.still {
                        1.0
                    } else {
                        indicator::dot_opacity(i, t)
                    });
                }
                !self.still
            }
        };
        CATransaction::commit();
        self.last_frame = now;
        animated
    }

    fn enter(&mut self, next: Show, mtm: MainThreadMarker) {
        let was_hidden = !self.panel.isVisible();
        // The bars keep moving with the voice when the words come.
        if next != Show::Words {
            self.since = Instant::now();
            self.smoothed = 0.0;
        }
        // Words of an earlier state do not stay behind.
        self.label.setStringValue(&NSString::from_str(""));
        self.words.setStringValue(&NSString::from_str(""));
        self.shown_words.clear();
        self.room.setHidden(next != Show::Words);
        if next == Show::Hidden {
            self.panel.orderOut(None);
            return;
        }
        self.still = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();

        let words = next == Show::Words;
        let bars_on = words || matches!(next, Show::Loading | Show::Listening);
        let (bars_x, bars_y) = if words {
            (WORDS_WIDTH / 2.0, WORDS_BARS_Y)
        } else {
            (BARS_CENTRE_X, HEIGHT / 2.0)
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.root
            .setCornerRadius(if words { WORDS_RADIUS } else { RADIUS });
        // Opaque under the words, so their faded edge is the capsule's own colour.
        let (r, g, b, a) = CAPSULE;
        self.root
            .setBackgroundColor(Some(&rgba((r, g, b, if words { 1.0 } else { a }))));
        for (i, (bar, colour)) in self.bars.iter().zip(&self.bar_colours).enumerate() {
            bar.setPosition(NSPoint::new(bar_x(i, bars_x), bars_y));
            bar.setHidden(!bars_on);
            if next == Show::Loading {
                bar.setBackgroundColor(Some(&self.bar_grey));
                bar.setOpacity(0.55);
            } else {
                bar.setBackgroundColor(Some(colour));
                bar.setOpacity(1.0);
            }
            bar.setBounds(size_rect(BAR_WIDTH, CGFloat::from(BAR_MIN)));
        }
        for dot in &self.dots {
            dot.setHidden(next != Show::Transcribing);
            dot.setOpacity(1.0);
        }
        CATransaction::commit();

        let (text, failed) = match next {
            Show::Message { text, failed } => (Some(text), failed),
            // With Reduce motion the bump would not move: say it (user, 2026-12-12).
            Show::Loading if self.still => (Some(indicator::LOADING_TEXT), false),
            _ => (None, false),
        };
        if text.is_some() {
            for bar in &self.bars {
                bar.setHidden(true);
            }
        }
        self.logo.setHidden(words);
        self.logo.setImage(Some(if failed {
            &self.logo_red
        } else {
            &self.logo_white
        }));
        let width = match text {
            Some(text) => {
                self.style_label(MESSAGE_FONT, NSLineBreakMode::ByTruncatingTail);
                self.label.setAlignment(NSTextAlignment::Left);
                self.label.setStringValue(&NSString::from_str(text));
                self.label
                    .setTextColor(Some(&ns_rgb(if failed { PALE_RED } else { TEXT })));
                self.label.sizeToFit();
                let size = self.label.frame().size;
                let width = capsule_width(Some(size.width));
                self.label.setFrame(NSRect::new(
                    NSPoint::new(TEXT_X, ((HEIGHT - size.height) / 2.0).round()),
                    NSSize::new(size.width.min(text_room(width)), size.height),
                ));
                self.label.setHidden(false);
                width
            }
            None if words => {
                self.label.setHidden(true);
                WORDS_WIDTH
            }
            None => {
                self.label.setHidden(true);
                WIDTH
            }
        };
        self.resize_and_place(size_rect(width, capsule_height(next)), was_hidden, mtm);
        if was_hidden {
            if !self.panel.isOnActiveSpace() {
                // Still tied to another desktop: bring it to this one, then let it join
                // every desktop again.
                self.panel.setCollectionBehavior(
                    NSWindowCollectionBehavior::MoveToActiveSpace
                        | NSWindowCollectionBehavior::FullScreenAuxiliary
                        | NSWindowCollectionBehavior::Stationary
                        | NSWindowCollectionBehavior::IgnoresCycle,
                );
                self.panel.orderFrontRegardless();
                self.panel.setCollectionBehavior(ALL_SPACES);
            }
            // Shows it without activating utter or making it key.
            self.panel.orderFrontRegardless();
        }
    }

    fn style_label(&self, size: CGFloat, cut: NSLineBreakMode) {
        // 0.23 is NSFontWeightMedium (reading the extern static would need `unsafe`).
        self.label
            .setFont(Some(&NSFont::systemFontOfSize_weight(size, 0.23)));
        self.label.setLineBreakMode(cut);
    }

    /// New live words. The words already on screen stay where they are, and the line
    /// slides (in [`Panel::frame`]) to show the new ones.
    fn say(&mut self, text: &str) {
        if text == self.shown_words {
            return;
        }
        let kept = indicator::kept_from(&self.shown_words, text)
            .map(|i| self.width_of(&self.shown_words[i..]));
        let old_width = self.words.frame().size.width;
        self.words.setStringValue(&NSString::from_str(text));
        self.words.sizeToFit();
        let room = self.room.frame().size.width;
        self.words_target = indicator::words_x(self.words.frame().size.width, room);
        self.words_x = match kept {
            // The words still shown start where they were.
            Some(kept) => self.words_x + (old_width - kept),
            None => self.words_target,
        };
        if self.still {
            self.words_x = self.words_target;
        }
        self.shown_words = text.to_owned();
        self.place_words();
    }

    fn place_words(&self) {
        let height = self.words.frame().size.height;
        let room = self.room.frame().size.height;
        self.words
            .setFrameOrigin(NSPoint::new(self.words_x, ((room - height) / 2.0).round()));
    }

    fn width_of(&self, text: &str) -> CGFloat {
        self.ruler.setStringValue(&NSString::from_str(text));
        self.ruler.sizeToFit();
        self.ruler.frame().size.width
    }

    /// Sets the size and the place in one step (no frame drawn in between): bottom
    /// centre, 15 pt above the Dock, on the screen with the mouse pointer when it
    /// appears, then on the same screen (it does not follow the pointer).
    fn resize_and_place(&self, rect: NSRect, appearing: bool, mtm: MainThreadMarker) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.root.setFrame(rect);
        CATransaction::commit();
        self.canvas.setFrame(rect);
        let screen = if appearing { None } else { self.panel.screen() };
        let screen = screen.or_else(|| {
            let mouse = NSEvent::mouseLocation();
            let screens = NSScreen::screens(mtm).to_vec();
            screens
                .iter()
                .find(|s| contains(s.frame(), mouse))
                .cloned()
                .or_else(|| NSScreen::mainScreen(mtm))
                .or_else(|| screens.first().cloned())
        });
        let origin = match screen {
            // visibleFrame leaves out the Dock and the menu bar.
            Some(screen) => {
                let area = screen.visibleFrame();
                NSPoint::new(
                    indicator::centred_x(area.origin.x, area.size.width, rect.size.width),
                    (area.origin.y + GAP_ABOVE_DOCK).round(),
                )
            }
            None => self.panel.frame().origin,
        };
        self.panel
            .setFrame_display(NSRect::new(origin, rect.size), false);
    }
}

fn rgba(c: (u8, u8, u8, f64)) -> CFRetained<CGColor> {
    CGColor::new_srgb(
        f64::from(c.0) / 255.0,
        f64::from(c.1) / 255.0,
        f64::from(c.2) / 255.0,
        c.3,
    )
}

fn ns_rgb(c: (u8, u8, u8)) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(c.0) / 255.0,
        f64::from(c.1) / 255.0,
        f64::from(c.2) / 255.0,
        1.0,
    )
}

fn size_rect(w: CGFloat, h: CGFloat) -> NSRect {
    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h))
}

fn contains(r: NSRect, p: NSPoint) -> bool {
    p.x >= r.origin.x
        && p.x < r.origin.x + r.size.width
        && p.y >= r.origin.y
        && p.y < r.origin.y + r.size.height
}

fn bar_x(i: usize, centre: CGFloat) -> CGFloat {
    centre + (i as CGFloat - (BAR_COUNT as CGFloat - 1.0) / 2.0) * BAR_PITCH
}

/// The capsule's colour fading out to the right, over the start of the words.
fn fade_image(height: CGFloat) -> Retained<NSImage> {
    let draw = RcBlock::new(move |_rect: NSRect| -> Bool {
        const STEPS: u8 = 26;
        for i in 0..STEPS {
            let t = f64::from(i) / f64::from(STEPS);
            let (r, g, b, _) = CAPSULE;
            NSColor::colorWithSRGBRed_green_blue_alpha(
                f64::from(r) / 255.0,
                f64::from(g) / 255.0,
                f64::from(b) / 255.0,
                (1.0 - t).powi(2),
            )
            .setFill();
            let step = FADE / CGFloat::from(STEPS);
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(CGFloat::from(i) * step, 0.0),
                NSSize::new(step + 0.5, height),
            ));
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(FADE, height), false, &draw)
}

/// The logo as a resolution-independent image: AppKit calls the block whenever it needs
/// pixels (1x, 2x), and the block draws the glyph with `NSBezierPath`.
/// Glyph on a 100-unit grid, y up: a lowercase "u" (stems at x = 22 and 78, bowl radius 28
/// around (50, 42), stroke 12, round caps) holding three bars.
fn logo_image(colour: (u8, u8, u8)) -> Retained<NSImage> {
    let draw = RcBlock::new(move |_rect: NSRect| -> Bool {
        let u = LOGO_SIZE / 100.0;
        let at = |x: CGFloat, y: CGFloat| NSPoint::new(x * u, y * u);
        let ink = ns_rgb(colour);
        ink.setStroke();
        ink.setFill();

        let stroke = NSBezierPath::bezierPath();
        stroke.setLineWidth(12.0 * u);
        stroke.setLineCapStyle(NSLineCapStyle::Round);
        stroke.moveToPoint(at(22.0, 86.0));
        stroke.lineToPoint(at(22.0, 42.0));
        // Counter-clockwise from 180 to 360 degrees: the lower half circle.
        stroke.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle(
            at(50.0, 42.0),
            28.0 * u,
            180.0,
            360.0,
        );
        stroke.moveToPoint(at(78.0, 86.0));
        stroke.lineToPoint(at(78.0, 14.0));
        stroke.stroke();

        for (x, h) in [(36.0, 16.0), (50.0, 30.0), (64.0, 20.0)] {
            let bar = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                NSRect::new(at(x - 4.0, 54.0 - h / 2.0), NSSize::new(8.0 * u, h * u)),
                4.0 * u,
                4.0 * u,
            );
            bar.fill();
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(LOGO_SIZE, LOGO_SIZE), false, &draw)
}
