//! Where everything on a page goes: plain arithmetic, from the top left corner, in points.
//! The sizes of texts and native controls come from a [`Ruler`].

use std::sync::Arc;

use super::setup::Tick;
use super::{
    Action, Button, Control, Item, Link, Look, Mark, NewWord, Number, Page, Press, Radio, Row,
    Sheet, Side, Sub, Switch, Tile, Title,
};
use crate::menu::Choice;
use utter_core::words::Entry;

/// A rectangle; `y` grows downwards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

/// A text's font and colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// The page's title.
    Title,
    /// A group's title.
    Heading,
    /// A row's title.
    Body,
    /// A recording's text, which can be selected.
    Spoken,
    /// A row's title in bold.
    Strong,
    /// A row's title on one line, cut at the end.
    OneLine,
    /// A sentence on a group, with marks for [`spans`].
    Point,
    /// The word after a field.
    Unit,
    /// Small and grey, with marks for [`spans`].
    Small,
    /// Small and grey, as it is.
    Quiet,
    /// Small, grey and monospaced, cut in the middle.
    Path,
    /// Lines for Terminal.
    Code,
    /// Small and red.
    Problem,
    /// The word beside a tick.
    Good,
    /// The word beside an exclamation mark.
    Warn,
    /// A sheet's question.
    Question,
    /// The first screen's title, in the middle.
    Hero,
    /// What is under it.
    HeroText,
    /// A setup step's title.
    Big,
    /// What the step is about, with marks for [`spans`].
    Lead,
    /// A sentence on a setup screen, grey, with marks for [`spans`].
    Sentence,
    /// Small and grey, in the middle.
    Centre,
    /// A word on a tag.
    Tag,
    /// The same, standing out.
    TagStrong,
}

impl Style {
    /// Every style.
    pub const ALL: [Style; 24] = [
        Style::Title,
        Style::Heading,
        Style::Body,
        Style::Spoken,
        Style::Strong,
        Style::OneLine,
        Style::Point,
        Style::Unit,
        Style::Small,
        Style::Quiet,
        Style::Path,
        Style::Code,
        Style::Problem,
        Style::Good,
        Style::Warn,
        Style::Question,
        Style::Hero,
        Style::HeroText,
        Style::Big,
        Style::Lead,
        Style::Sentence,
        Style::Centre,
        Style::Tag,
        Style::TagStrong,
    ];

    /// Its texts may mark bold words and code.
    pub fn has_marks(self) -> bool {
        matches!(
            self,
            Style::Point | Style::Small | Style::Lead | Style::Sentence
        )
    }
}

/// How a part of a text looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    /// Like the rest.
    Plain,
    /// Bold.
    Bold,
    /// Monospaced.
    Code,
}

/// The parts of `text`: `**bold**`, `` `code` `` and the rest. Marks do not nest, and one
/// that is not closed is ordinary text.
pub fn spans(text: &str) -> Vec<(Face, &str)> {
    let mut out = Vec::new();
    let mut rest = text;
    // Up to where `rest` is known to have no mark.
    let mut from = 0;
    while let Some(at) = rest[from..].find(['*', '`']).map(|i| i + from) {
        let (mark, face) = if rest[at..].starts_with("**") {
            ("**", Face::Bold)
        } else if rest[at..].starts_with('`') {
            ("`", Face::Code)
        } else {
            from = at + 1;
            continue;
        };
        let inside = at + mark.len();
        let Some(end) = rest[inside..].find(mark).map(|i| i + inside) else {
            break;
        };
        out.push((Face::Plain, &rest[..at]));
        out.push((face, &rest[inside..end]));
        rest = &rest[end + mark.len()..];
        from = 0;
    }
    out.push((Face::Plain, rest));
    out.retain(|(_, part)| !part.is_empty());
    out
}

/// Something to draw.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    /// A group's rounded background.
    Group,
    /// The box behind lines for Terminal.
    CodeBox,
    /// The hairline between two rows.
    Line,
    /// utter's icon.
    Icon,
    /// A symbol on a coloured tile.
    Tile(Tile),
    /// A round sign.
    Mark(Mark),
    /// A text.
    Text(Style, String),
    /// A push button, with the row's title for VoiceOver.
    Button(Button, String),
    /// A switch, with the row's title for VoiceOver.
    Switch {
        /// What it switches.
        switch: Switch,
        /// Whether it is on.
        on: bool,
        /// Whether it can be used.
        enabled: bool,
        /// The row's title.
        label: String,
    },
    /// A number field, and whether it can be used.
    Field(Number, bool),
    /// The stepper beside it.
    Stepper(Number, bool),
    /// A pop-up menu.
    PopUp {
        /// The setting.
        key: &'static str,
        /// Its choices.
        choices: Vec<Choice>,
        /// Whether it can be used.
        enabled: bool,
        /// The row's title, for VoiceOver.
        label: String,
    },
    /// A radio button. It covers its row's texts, so a click on them chooses it too.
    Radio(RadioButton),
    /// A box to tick, not ticked at first.
    Check(&'static str),
    /// Something is going on.
    Spinner,
    /// The background of the card to look at now.
    Frame,
    /// A tag's background; `true` stands out.
    Tag(bool),
    /// One of setup's steps, in the bar at the bottom.
    Dot(Dot),
    /// How much is done, in percent.
    Bar(u8),
    /// A box to tick that says what it does at once, its words, and whether it is ticked.
    Tick(Tick, &'static str, bool),
    /// The box for the first dictation.
    TryBox,
    /// The field for one side of a pair, and what is in it.
    WordField(Side, String),
}

/// How far a step of setup is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dot {
    /// Behind the user.
    Done,
    /// On screen.
    Now,
    /// Still to come.
    ToDo,
}

/// A radio button on its row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioButton {
    /// What it chooses.
    pub radio: Radio,
    /// Whether it can be used.
    pub enabled: bool,
    /// The row's title, for VoiceOver.
    pub label: String,
}

/// Sizes (width, height) that only AppKit knows.
pub trait Ruler {
    /// `text` wrapped to `room` points.
    fn text(&self, style: Style, text: &str, room: f64) -> (f64, f64);
    /// A push button.
    fn button(&self, button: &Button) -> (f64, f64);
    /// A pop-up menu that shows `title`.
    fn popup(&self, title: &str) -> (f64, f64);
    /// A box to tick.
    fn check(&self, title: &str) -> (f64, f64);
    /// A switch.
    fn switch(&self) -> (f64, f64);
    /// A stepper.
    fn stepper(&self) -> (f64, f64);
}

/// The pieces of a page or a sheet, and its height.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    /// What goes where, back to front.
    pub pieces: Vec<(Rect, Piece)>,
    /// The height of it all.
    pub height: f64,
}

/// Where the page's title is: above the part that scrolls.
pub const TITLE: (f64, f64) = (LEFT, 17.0);
/// Where the part that scrolls begins, below the title.
pub const HEAD: f64 = 52.0;

const TOP: f64 = 7.0;
const LEFT: f64 = 24.0;
const RIGHT: f64 = 26.0;
const BOTTOM: f64 = 28.0;
const BEFORE_HEADING: f64 = 18.0;
const AFTER_HEADING: f64 = 6.0;
/// Headings and notes start this far inside the group's edge.
const INSET: f64 = 12.0;
const BEFORE_NOTE: f64 = 7.0;
const ROW_MIN: f64 = 44.0;
const ROW_PAD: f64 = 9.0;
const ROW_LEFT: f64 = 14.0;
const ROW_RIGHT: f64 = 12.0;
const ROW_GAP: f64 = 12.0;
pub(super) const TILE: f64 = 26.0;
/// A round sign, a radio button, a spinner.
pub(super) const SIGN: f64 = 16.0;
pub(super) const SIGN_GAP: f64 = 6.0;
const CONTROL_GAP: f64 = 8.0;
const POINT_PAD: f64 = 6.0;
const POINTS_PAD: f64 = 7.0;
const POINT_GAP: f64 = 10.0;
const CODE_PAD: (f64, f64) = (12.0, 8.0);
const APP_ICON: f64 = 72.0;
/// The arrow between the two sides of a pair.
const ARROW: f64 = 16.0;
const WORD_FIELD: f64 = 24.0;
/// The bar's height, and the space above and below it.
const BAR: (f64, f64) = (20.0, 6.0);
/// The space between two paragraphs of a recording's text.
const PARAGRAPH_GAP: f64 = 9.0;
const WORD_MIN: f64 = 36.0;
const WORD_PAD: f64 = 6.0;

/// A field wide enough for its largest number.
fn field(max: u32) -> (f64, f64) {
    let width = match max {
        0..=99 => 38.0,
        100..=999 => 44.0,
        _ => 58.0,
    };
    (width, 22.0)
}

/// Lays `page` out in `width` points.
pub fn place(page: &Page, width: f64, ruler: &dyn Ruler) -> Placed {
    let mut p = Placer::new(ruler, LEFT);
    let room = width - LEFT - RIGHT;
    let mut y = TOP;
    for (i, item) in page.items.iter().enumerate() {
        match item {
            Item::Group { title, rows } => {
                if i > 0 {
                    y += BEFORE_HEADING;
                }
                if let Some(title) = title {
                    let room = room - 2.0 * INSET;
                    y += p.text(Style::Heading, title, LEFT + INSET, y, room) + AFTER_HEADING;
                }
                y = p.group(rows, y, room);
            }
            Item::Points(points) => {
                if i > 0 {
                    y += BEFORE_HEADING;
                }
                y = p.points(points, y, room);
            }
            Item::Words(pairs) => {
                if i > 0 {
                    y += BEFORE_HEADING;
                }
                y = p.words(pairs, y, room);
            }
            Item::NewWord(new) => {
                if i > 0 {
                    y += BEFORE_HEADING;
                }
                y = p.new_word(new, y, room);
            }
            Item::Text(paragraphs) => {
                if i > 0 {
                    y += BEFORE_HEADING;
                }
                y += p.text(Style::Heading, "Text", LEFT + INSET, y, room - 2.0 * INSET);
                y = p.paragraphs(paragraphs, y + AFTER_HEADING, room);
            }
            Item::App => y = p.app(y, room),
            Item::Note {
                text,
                problem,
                button,
            } => {
                if i > 0 {
                    y += BEFORE_NOTE;
                }
                let style = if *problem {
                    Style::Problem
                } else {
                    Style::Small
                };
                y += p.note(style, text, button.as_ref(), y, room);
            }
        }
    }
    Placed {
        pieces: p.pieces,
        height: y + BOTTOM,
    }
}

const SHEET_PAD: f64 = 22.0;
const SHEET_ICON: f64 = 58.0;
const SHEET_BADGE: f64 = 24.0;
/// The words of the box to tick start this far from its left edge.
pub(super) const TICK_TEXT: f64 = 22.0;
const ANSWER_WIDTH: f64 = 96.0;

/// Lays the uninstall sheet out in `width` points.
pub fn place_sheet(sheet: &Sheet, width: f64, ruler: &dyn Ruler) -> Placed {
    let mut p = Placer::new(ruler, SHEET_PAD);
    let room = width - 2.0 * SHEET_PAD;
    let mut y = SHEET_PAD;
    p.put(SHEET_PAD, y, (SHEET_ICON, SHEET_ICON), Piece::Icon);
    let corner = SHEET_ICON - SHEET_BADGE;
    p.put(
        SHEET_PAD + corner + 5.0,
        y + corner + 3.0,
        (SHEET_BADGE, SHEET_BADGE),
        Piece::Mark(Mark::Warn),
    );
    let x = SHEET_PAD + SHEET_ICON + 15.0;
    let beside = width - SHEET_PAD - x;
    let mut below = y + 5.0;
    below += p.text(Style::Question, sheet.title, x, below, beside) + 4.0;
    below += p.text(Style::Small, sheet.text, x, below, beside);
    y = (y + SHEET_ICON + 3.0).max(below) + 14.0;
    y = p.points(&sheet.points, y, room) + 14.0;

    let (title, text) = sheet.tick;
    let size = ruler.check(title);
    p.put(SHEET_PAD + 4.0, y, size, Piece::Check(title));
    y += size.1 + 1.0;
    let x = SHEET_PAD + 4.0 + TICK_TEXT;
    y += p.text(Style::Small, text, x, y, width - SHEET_PAD - x) + 12.0;
    y += p.text(Style::Small, &sheet.stays, SHEET_PAD + 4.0, y, room - 8.0) + 18.0;

    let sizes = sheet.buttons.map(|b| {
        let (w, h) = ruler.button(&b);
        (w.max(ANSWER_WIDTH), h)
    });
    let mut x = width - SHEET_PAD - sizes[0].0 - sizes[1].0 - CONTROL_GAP;
    for (button, size) in sheet.buttons.iter().zip(sizes) {
        p.put(x, y, size, Piece::Button(*button, String::new()));
        x += size.0 + CONTROL_GAP;
    }
    Placed {
        pieces: p.pieces,
        height: y + sizes[0].1.max(sizes[1].1) + 18.0,
    }
}

/// Puts pieces down, one after the other.
pub(super) struct Placer<'a> {
    pub(super) pieces: Vec<(Rect, Piece)>,
    pub(super) ruler: &'a dyn Ruler,
    /// The left edge of groups.
    pub(super) left: f64,
}

impl<'a> Placer<'a> {
    pub(super) fn new(ruler: &'a dyn Ruler, left: f64) -> Placer<'a> {
        Placer {
            pieces: Vec::new(),
            ruler,
            left,
        }
    }

    pub(super) fn put(&mut self, x: f64, y: f64, (w, h): (f64, f64), piece: Piece) {
        self.pieces.push((Rect { x, y, w, h }, piece));
    }

    /// Puts a text down; its height.
    pub(super) fn text(&mut self, style: Style, text: &str, x: f64, y: f64, room: f64) -> f64 {
        let (_, h) = self.ruler.text(style, text, room);
        self.put(x, y, (room, h), Piece::Text(style, text.to_owned()));
        h
    }

    /// Puts small text down, with a button at its right; the height of both.
    fn note(
        &mut self,
        style: Style,
        text: &str,
        button: Option<&Button>,
        y: f64,
        width: f64,
    ) -> f64 {
        let (x, mut room) = (self.left + INSET, width - 2.0 * INSET);
        let Some(button) = button else {
            return self.text(style, text, x, y, room);
        };
        let size = self.ruler.button(button);
        room -= size.0 + ROW_GAP;
        let text_height = self.ruler.text(style, text, room).1;
        let height = text_height.max(size.1);
        let middle = |h: f64| y + ((height - h) / 2.0).round();
        self.text(style, text, x, middle(text_height), room);
        let piece = Piece::Button(*button, String::new());
        self.put(x + room + ROW_GAP, middle(size.1), size, piece);
        height
    }

    /// Puts sentences with their signs down; the y below them.
    fn points(&mut self, points: &[(Mark, String)], top: f64, width: f64) -> f64 {
        let background = self.pieces.len();
        let mut y = top + POINTS_PAD;
        let x = self.left + ROW_LEFT;
        for (mark, text) in points {
            y += POINT_PAD;
            self.put(x, y, (SIGN, SIGN), Piece::Mark(*mark));
            let text_x = x + SIGN + POINT_GAP;
            let room = self.left + width - ROW_RIGHT - text_x;
            let height = self.text(Style::Point, text, text_x, y, room);
            y += height.max(SIGN) + POINT_PAD;
        }
        self.background(background, top, width, y + POINTS_PAD)
    }

    /// Puts a group's background behind the pieces from `index` on; the y below it.
    fn background(&mut self, index: usize, top: f64, width: f64, bottom: f64) -> f64 {
        let rect = Rect {
            x: self.left,
            y: top,
            w: width,
            h: bottom - top,
        };
        self.pieces.insert(index, (rect, Piece::Group));
        bottom
    }

    /// Puts utter's icon, name and version down; the y below them.
    fn app(&mut self, top: f64, width: f64) -> f64 {
        let x = self.left + 4.0 + APP_ICON + 16.0;
        let room = self.left + width - x;
        let version = format!(
            "Version {} · built from source on this Mac",
            env!("CARGO_PKG_VERSION")
        );
        let lines = [
            (Style::Title, "utter", 1.0),
            (Style::Small, &version, 5.0),
            (
                Style::Small,
                "Speech-to-text that never leaves your Mac.",
                1.0,
            ),
        ];
        let licence = "Free software under the";
        let link = Button {
            label: "GNU AGPL, version 3",
            press: Press::Act(Action::Open(Link::Licence)),
            look: Look::Link,
            enabled: true,
        };
        let (licence_width, last) = self.ruler.text(Style::Small, licence, room);
        let heights = lines.map(|(style, text, gap)| self.ruler.text(style, text, room).1 + gap);
        let height = heights.iter().sum::<f64>() + last;
        let icon_y = top + ((height - APP_ICON) / 2.0).round().max(0.0);
        let icon = (APP_ICON, APP_ICON);
        self.put(self.left + 4.0, icon_y, icon, Piece::Icon);
        let mut y = top + ((APP_ICON - height) / 2.0).round().max(0.0);
        for ((style, text, _), h) in lines.into_iter().zip(heights) {
            self.text(style, text, x, y, room);
            y += h;
        }
        self.text(Style::Small, licence, x, y, licence_width);
        let size = self.ruler.button(&link);
        let link_y = y + ((last - size.1) / 2.0).round();
        self.put(
            x + licence_width + 1.0,
            link_y,
            size,
            Piece::Button(link, String::new()),
        );
        top + height.max(APP_ICON) + 2.0
    }

    /// Where the parts of a pair are in a group of this `width`: the same in every row, and
    /// for the fields below them.
    fn columns(&self, width: f64) -> Columns {
        let button = |label, look| {
            self.ruler
                .button(&Button::new(label, Press::AddWord, look))
                .0
        };
        let buttons = button("Remove", Look::Small).max(button("Replace", Look::Plain));
        let typed = self.left + ROW_LEFT;
        let right = self.left + width - ROW_RIGHT;
        let gaps = 2.0 * CONTROL_GAP + ROW_GAP;
        let side = ((right - typed - ARROW - gaps - buttons) / 2.0).floor();
        let arrow = typed + side + CONTROL_GAP;
        Columns {
            typed,
            arrow,
            heard: arrow + ARROW + CONTROL_GAP,
            side,
            right,
        }
    }

    /// Puts the word list down; the y below it.
    fn words(&mut self, pairs: &[Entry], top: f64, width: f64) -> f64 {
        let background = self.pieces.len();
        let at = self.columns(width);
        let remove = Button::new("Remove", Press::RemoveWord, Look::Small);
        let size = self.ruler.button(&remove);
        let mut y = top;
        for (i, pair) in pairs.iter().enumerate() {
            // Another way in which utter hears the word above.
            let again = i > 0 && pairs[i - 1].typed == pair.typed;
            if i > 0 && !again {
                self.put(at.typed, y, (at.right - at.typed, 1.0), Piece::Line);
            }
            let tall = |text: &str| self.ruler.text(Style::Body, text, at.side).1;
            let right_word = if again { "" } else { &pair.typed };
            let (heard, typed) = (tall(&pair.heard), tall(right_word));
            let height = (heard.max(typed).max(size.1) + 2.0 * WORD_PAD).max(WORD_MIN);
            let middle = |h: f64| y + ((height - h) / 2.0).round();
            if !again {
                self.text(Style::Body, right_word, at.typed, middle(typed), at.side);
            }
            self.arrow(at.arrow, y, height);
            self.text(Style::Body, &pair.heard, at.heard, middle(heard), at.side);
            let button = Piece::Button(remove, pair.heard.clone());
            self.put(at.right - size.0, middle(size.1), size, button);
            y += height;
        }
        self.background(background, top, width, y)
    }

    /// Puts the arrow between the two sides of a pair down, in the middle of `height`.
    fn arrow(&mut self, x: f64, y: f64, height: f64) {
        let h = self.ruler.text(Style::Unit, "←", ARROW).1;
        let y = y + ((height - h) / 2.0).round();
        self.text(Style::Unit, "←", x, y, ARROW);
    }

    /// Puts the two fields for a pair down, with their button and what it would do; the y
    /// below them.
    fn new_word(&mut self, new: &NewWord, top: f64, width: f64) -> f64 {
        let background = self.pieces.len();
        let at = self.columns(width);
        let size = self.ruler.button(&new.button);
        let height = size.1.max(WORD_FIELD);
        let y = top + ROW_PAD;
        let middle = |h: f64| y + ((height - h) / 2.0).round();
        let field = (at.side, WORD_FIELD);
        let NewWord { pair, .. } = new;
        let typed = Piece::WordField(Side::Typed, pair.typed.clone());
        self.put(at.typed, middle(WORD_FIELD), field, typed);
        self.arrow(at.arrow, y, height);
        let heard = Piece::WordField(Side::Heard, pair.heard.clone());
        self.put(at.heard, middle(WORD_FIELD), field, heard);
        let button = Piece::Button(new.button, String::new());
        self.put(at.right - size.0, middle(size.1), size, button);
        let y = y + height + CONTROL_GAP;
        // It has the user's own words, so a style without marks.
        let style = if new.problem {
            Style::Problem
        } else {
            Style::Quiet
        };
        let y = y + self.text(style, &new.hint, at.typed, y, at.right - at.typed);
        self.background(background, top, width, y + ROW_PAD)
    }

    /// Puts a recording's text down, each paragraph as a text of its own: one text of many
    /// pages would be one huge picture for macOS to keep. The y below it.
    fn paragraphs(&mut self, paragraphs: &[Arc<str>], top: f64, width: f64) -> f64 {
        let background = self.pieces.len();
        let room = width - ROW_LEFT - ROW_RIGHT;
        let mut y = top + ROW_PAD;
        for (i, text) in paragraphs.iter().enumerate() {
            if i > 0 {
                y += PARAGRAPH_GAP;
            }
            y += self.text(Style::Spoken, text, self.left + ROW_LEFT, y, room);
        }
        self.background(background, top, width, y + ROW_PAD)
    }

    /// Puts a group down; the y below it.
    fn group(&mut self, rows: &[Row], top: f64, width: f64) -> f64 {
        let background = self.pieces.len();
        let mut y = top;
        for (i, row) in rows.iter().enumerate() {
            if i > 0 {
                let line = width - ROW_LEFT - ROW_RIGHT;
                self.put(self.left + ROW_LEFT, y, (line, 1.0), Piece::Line);
            }
            y += self.row(row, y, width);
        }
        self.background(background, top, width, y)
    }

    /// Puts a row down; its height.
    fn row(&mut self, row: &Row, y: f64, width: f64) -> f64 {
        if let Control::Bar(percent) = row.control {
            let size = (width - ROW_LEFT - ROW_RIGHT, BAR.0);
            self.put(self.left + ROW_LEFT, y + BAR.1, size, Piece::Bar(percent));
            return BAR.0 + 2.0 * BAR.1;
        }
        let controls = self.controls(row);
        let widths = controls.iter().map(|((w, _), gap, _)| w + gap);
        let controls_width = widths.sum::<f64>();
        let edge = self.left + ROW_LEFT;
        let mut x = edge;
        let right = self.left + width - ROW_RIGHT - controls_width;
        if row.tile.is_some() {
            x += TILE + ROW_GAP;
        }
        if row.radio.is_some() {
            x += SIGN + ROW_GAP;
        }
        let gap = if controls.is_empty() { 0.0 } else { ROW_GAP };
        let room = right - gap - x;
        let tallest = controls.iter().map(|((_, h), ..)| *h).fold(0.0, f64::max);

        if let Some(Sub::Code(lines)) = &row.sub {
            let text = self
                .ruler
                .text(Style::Code, lines, room - 2.0 * CODE_PAD.0)
                .1;
            let box_height = text + 2.0 * CODE_PAD.1;
            let height = box_height.max(tallest) + 2.0 * ROW_PAD;
            let top = y + ((height - box_height) / 2.0).round();
            self.put(x, top, (room, box_height), Piece::CodeBox);
            let inside = room - 2.0 * CODE_PAD.0;
            self.text(Style::Code, lines, x + CODE_PAD.0, top + CODE_PAD.1, inside);
            self.put_controls(controls, right, y, height);
            return height;
        }

        let title = match row.look {
            Title::Plain => Style::Body,
            Title::Bold => Style::Strong,
            Title::OneLine => Style::OneLine,
        };
        let mut texts = vec![(title, row.title.as_str())];
        match &row.sub {
            Some(Sub::Text(t)) => texts.push((Style::Small, t)),
            Some(Sub::Plain(t)) => texts.push((Style::Quiet, t)),
            Some(Sub::Path(p)) => texts.push((Style::Path, p)),
            Some(Sub::Code(_)) | None => {}
        }
        if let Some(problem) = &row.problem {
            texts.push((Style::Problem, problem));
        }
        let heights: Vec<f64> = texts
            .iter()
            .map(|(style, t)| self.ruler.text(*style, t, room).1)
            .collect();
        let text_height = heights.iter().sum::<f64>() + (heights.len() - 1) as f64;
        let height = (text_height.max(tallest) + 2.0 * ROW_PAD).max(ROW_MIN);
        let middle = |h: f64| y + ((height - h) / 2.0).round();

        if let Some(tile) = row.tile {
            self.put(edge, middle(TILE), (TILE, TILE), Piece::Tile(tile));
        }
        let text_y = middle(text_height);
        let mut line_y = text_y;
        for ((style, t), h) in texts.iter().zip(&heights) {
            self.text(*style, t, x, line_y, room);
            line_y += h + 1.0;
        }
        if let Some(radio) = &row.radio {
            let button = Piece::Radio(RadioButton {
                radio: radio.clone(),
                enabled: row.enabled,
                label: row.title.clone(),
            });
            let size = (x + room - edge, text_height);
            // The button itself is in the middle, or beside a bold title.
            let (size, y) = match row.look {
                Title::Bold => ((size.0, heights[0]), text_y),
                _ => (size, text_y),
            };
            self.put(edge, y, size, button);
        }
        self.put_controls(controls, right, y, height);
        height
    }

    /// Puts a row's controls down, from `x` on, in the middle of the row.
    fn put_controls(&mut self, controls: Vec<Sized>, mut x: f64, y: f64, height: f64) {
        for ((w, h), gap, piece) in controls {
            self.put(x, y + ((height - h) / 2.0).round(), (w, h), piece);
            x += w + gap;
        }
    }

    /// The row's controls, left to right.
    fn controls(&self, row: &Row) -> Vec<Sized> {
        let words = |style, text: &str| {
            let size = self.ruler.text(style, text, f64::from(u16::MAX));
            (size, 0.0, Piece::Text(style, text.to_owned()))
        };
        let sign = (SIGN, SIGN);
        match &row.control {
            Control::Nothing | Control::Bar(_) => Vec::new(),
            Control::Buttons(buttons) => buttons
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let last = i + 1 == buttons.len();
                    let gap = if last { 0.0 } else { CONTROL_GAP };
                    let piece = Piece::Button(*b, row.title.clone());
                    (self.ruler.button(b), gap, piece)
                })
                .collect(),
            Control::Switch { switch, on } => vec![(
                self.ruler.switch(),
                0.0,
                Piece::Switch {
                    switch: *switch,
                    on: *on,
                    enabled: row.enabled,
                    label: row.title.clone(),
                },
            )],
            Control::Number(n) => vec![
                (
                    field(n.max),
                    CONTROL_GAP,
                    Piece::Field(n.clone(), row.enabled),
                ),
                (
                    self.ruler.stepper(),
                    CONTROL_GAP,
                    Piece::Stepper(n.clone(), row.enabled),
                ),
                words(Style::Unit, n.unit),
            ],
            Control::PopUp { key, choices } => {
                let now = choices.iter().find(|c| c.checked);
                let title = now.map_or("", |c| c.label.as_str());
                vec![(
                    self.ruler.popup(title),
                    0.0,
                    Piece::PopUp {
                        key,
                        choices: choices.clone(),
                        enabled: row.enabled,
                        label: row.title.clone(),
                    },
                )]
            }
            Control::Badge(mark, text) => {
                let style = match mark {
                    Mark::Good | Mark::Safe => Style::Good,
                    Mark::Warn | Mark::Gone | Mark::Left => Style::Warn,
                };
                vec![(sign, SIGN_GAP, Piece::Mark(*mark)), words(style, text)]
            }
            Control::Spinner => vec![(sign, 0.0, Piece::Spinner)],
        }
    }
}

/// Where the parts of a pair on the word list are.
struct Columns {
    /// The left edge of what utter types.
    typed: f64,
    arrow: f64,
    /// The left edge of what it hears.
    heard: f64,
    /// The width of each side.
    side: f64,
    /// Where the row ends.
    right: f64,
}

/// A control's size, the space after it, and the control.
type Sized = ((f64, f64), f64, Piece);
