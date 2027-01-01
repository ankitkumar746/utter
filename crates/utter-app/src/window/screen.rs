//! Where everything on a setup screen goes (see [`super::layout`], which does the pages).

use super::Mark;
use super::layout::{
    Dot, Piece, Placed, Placer, RadioButton, Rect, Ruler, SIGN, SIGN_GAP, Style, TICK_TEXT, TILE,
};
use super::setup::{Foot, Line, Part, Screen, Shown, Step};

/// The height of the bar at the bottom.
pub const FOOT: f64 = 64.0;

const ICON: f64 = 96.0;
const PART_GAP: f64 = 12.0;
const CARD_PAD: (f64, f64) = (14.0, 12.0);
const HEAD_GAP: f64 = 12.0;
const LINE_GAP: f64 = 9.0;
/// Between two points of the first screen.
const POINT_GAP: f64 = 17.0;
/// The words after a sign, a number or a bullet start this far in.
const NUMBER: f64 = 18.0;
const TRY_BOX: f64 = 104.0;
const BAR: f64 = 6.0;
const BUTTON_GAP: f64 = 8.0;
const FOOT_BUTTON: f64 = 88.0;
/// A tag's words start this far inside it.
const TAG_PAD: (f64, f64) = (6.0, 1.0);
/// Above a sheet's first line.
const SHEET_TOP: f64 = 14.0;

/// Lays the parts of `screen` out in `width` points, `pad` points from both sides.
pub fn place_screen(screen: &Screen, width: f64, pad: f64, ruler: &dyn Ruler) -> Placed {
    let mut p = Placer::new(ruler, pad);
    let room = width - 2.0 * pad;
    let mut y = 8.0;
    for (i, part) in screen.parts.iter().enumerate() {
        if i > 0 {
            y += PART_GAP;
        }
        y = match part {
            Part::Hero(title, text) => p.hero(title, text, y, room),
            Part::Title(title, text) => {
                let y = y + p.text(Style::Big, title, pad, y, room) + 6.0;
                y + p.text(Style::Lead, text, pad, y, room) + 6.0
            }
            Part::Lines(lines) => p.lines(lines, pad + 2.0, y, room - 4.0),
            Part::Card(active, lines) => {
                let at = p.pieces.len();
                let (x, inside) = (pad + CARD_PAD.0, room - 2.0 * CARD_PAD.0);
                let bottom = p.lines(lines, x, y + CARD_PAD.1, inside) + CARD_PAD.1;
                let back = if *active { Piece::Frame } else { Piece::Group };
                let rect = Rect {
                    x: pad,
                    y,
                    w: room,
                    h: bottom - y,
                };
                p.pieces.insert(at, (rect, back));
                bottom
            }
        };
    }
    Placed {
        pieces: p.pieces,
        height: y + 14.0,
    }
}

/// Lays the bar at the bottom out: [`FOOT`] points high.
pub fn place_foot(foot: &Foot, width: f64, ruler: &dyn Ruler) -> Placed {
    let mut p = Placer::new(ruler, 0.0);
    let middle = |h: f64| ((FOOT - 6.0 - h) / 2.0).round();
    let mut x = 26.0;
    if let Some(step) = foot.step {
        for other in Step::ALL {
            let (dot, w) = match other.cmp(&step) {
                std::cmp::Ordering::Less => (Dot::Done, 6.0),
                std::cmp::Ordering::Equal => (Dot::Now, 18.0),
                std::cmp::Ordering::Greater => (Dot::ToDo, 6.0),
            };
            p.put(x, middle(6.0), (w, 6.0), Piece::Dot(dot));
            x += w + 5.0;
        }
        x += 5.0;
        let text = format!("Step {} of {}", step.index() + 1, Step::ALL.len());
        let size = ruler.text(Style::Quiet, &text, f64::from(u16::MAX));
        p.put(x, middle(size.1), size, Piece::Text(Style::Quiet, text));
        x += size.0;
    }
    let sizes: Vec<_> = foot
        .buttons
        .iter()
        .map(|b| {
            let (w, h) = ruler.button(b);
            (w.max(FOOT_BUTTON), h)
        })
        .collect();
    let all: f64 = sizes.iter().map(|(w, _)| w + BUTTON_GAP).sum();
    let mut right = width - 20.0 + BUTTON_GAP - all;
    if !foot.note.is_empty() {
        let room = right - x - 32.0;
        let size = ruler.text(Style::Centre, foot.note, room);
        let note = Piece::Text(Style::Centre, foot.note.into());
        p.put(x + 16.0, middle(size.1), (room, size.1), note);
    }
    for (button, size) in foot.buttons.iter().zip(sizes) {
        let piece = Piece::Button(*button, String::new());
        p.put(right, middle(size.1), size, piece);
        right += size.0 + BUTTON_GAP;
    }
    Placed {
        pieces: p.pieces,
        height: FOOT,
    }
}

impl Placer<'_> {
    fn hero(&mut self, title: &str, text: &str, top: f64, width: f64) -> f64 {
        let x = self.left + ((width - ICON) / 2.0).round();
        self.put(x, top, (ICON, ICON), Piece::Icon);
        let mut y = top + ICON + 8.0;
        y += self.text(Style::Hero, title, self.left, y, width) + 5.0;
        y + self.text(Style::HeroText, text, self.left, y, width) + 12.0
    }

    /// Puts lines down from `x`, in `width` points; the y below them. What follows a head
    /// starts where the head's words do.
    fn lines(&mut self, lines: &[Line], x: f64, top: f64, width: f64) -> f64 {
        let (mut x, mut width, mut y) = (x, width, top);
        let mut indented = false;
        for (i, line) in lines.iter().enumerate() {
            let head = matches!(line, Line::Head { .. });
            if indented && head {
                x -= TILE + HEAD_GAP;
                width += TILE + HEAD_GAP;
                indented = false;
            }
            if i > 0 {
                y += match line {
                    Line::Head { .. } => POINT_GAP,
                    Line::Buttons(_) => LINE_GAP + 2.0,
                    Line::Link(..) | Line::Fine(_) => 4.0,
                    _ => LINE_GAP,
                };
            }
            // Below a box to tick, small text starts where the box's words do.
            let ticked = i > 0 && matches!(lines[i - 1], Line::Tick { .. });
            let by = if ticked && matches!(line, Line::Fine(_)) {
                TICK_TEXT
            } else {
                0.0
            };
            y += self.line(line, x + by, y, width - by);
            if head {
                x += TILE + HEAD_GAP;
                width -= TILE + HEAD_GAP;
                indented = true;
            }
        }
        y
    }

    /// Puts one line down; its height.
    fn line(&mut self, line: &Line, x: f64, y: f64, width: f64) -> f64 {
        match line {
            Line::Head { .. } => self.head(line, x, y, width),
            Line::Text(text) => self.text(Style::Sentence, text, x, y, width),
            Line::Fine(text) => self.text(Style::Small, text, x, y, width),
            Line::Problem(text) => self.text(Style::Problem, text, x, y, width),
            Line::Sign(mark, text) => {
                self.signed(Piece::Mark(*mark), Style::Sentence, text, x, y, width)
            }
            Line::Plain(mark, text) => {
                self.signed(Piece::Mark(*mark), Style::Quiet, text, x, y, width)
            }
            Line::Wait(text) => self.signed(Piece::Spinner, Style::Sentence, text, x, y, width),
            Line::Numbered(items) => {
                let numbered = items.iter().enumerate();
                let numbered = numbered.map(|(i, text)| (format!("{}.", i + 1), *text));
                self.list(numbered, x, y, width)
            }
            Line::Hints(items) => {
                let hints = items.iter().map(|text| ("•".to_owned(), *text));
                self.list(hints, x, y, width)
            }
            Line::Buttons(buttons) => {
                let (mut x, mut height) = (x, 0.0_f64);
                for b in buttons {
                    let size = self.ruler.button(b);
                    self.put(x, y, size, Piece::Button(*b, String::new()));
                    x += size.0 + BUTTON_GAP;
                    height = height.max(size.1);
                }
                height
            }
            Line::Link(text, button) => {
                let x = x + TICK_TEXT;
                let (w, h) = self.ruler.text(Style::Small, text, width);
                let size = self.ruler.button(button);
                let height = h.max(size.1);
                let middle = |h: f64| y + ((height - h) / 2.0).round();
                self.put(
                    x,
                    middle(h),
                    (w, h),
                    Piece::Text(Style::Small, (*text).to_owned()),
                );
                let link = Piece::Button(*button, (*text).to_owned());
                self.put(x + w + 4.0, middle(size.1), size, link);
                height
            }
            Line::Pair(title, text) => {
                let (w, h) = self.ruler.text(Style::Strong, title, width);
                self.put(
                    x,
                    y,
                    (w, h),
                    Piece::Text(Style::Strong, (*title).to_owned()),
                );
                let size = self.ruler.text(Style::Quiet, text, width - w - HEAD_GAP);
                let at = x + width - size.0;
                self.put(at, y, size, Piece::Text(Style::Quiet, text.clone()));
                h.max(size.1)
            }
            Line::Bar(percent) => {
                self.put(x, y, (width, BAR), Piece::Bar(*percent));
                BAR
            }
            Line::Tick { tick, title, on } => {
                let size = self.ruler.check(title);
                self.put(x, y, size, Piece::Tick(*tick, title, *on));
                size.1
            }
            Line::Model {
                radio,
                title,
                tag,
                text,
            } => {
                let (inside, room) = (x + TICK_TEXT, width - TICK_TEXT);
                let size = self.ruler.text(Style::Strong, title, room);
                self.put(inside, y, size, {
                    Piece::Text(Style::Strong, (*title).to_owned())
                });
                if let Some(word) = tag {
                    self.tag(word, true, inside + size.0 + 7.0, y, size.1, room);
                }
                let button = RadioButton {
                    radio: radio.clone(),
                    enabled: true,
                    label: (*title).to_owned(),
                };
                self.put(x, y, (width, size.1), Piece::Radio(button));
                let top = size.1 + 2.0;
                top + self.text(Style::Small, text, inside, y + top, room)
            }
            Line::TryBox => {
                self.put(x, y, (width, TRY_BOX), Piece::TryBox);
                TRY_BOX
            }
        }
    }

    /// Puts a text down with a sign before it; the height of both.
    fn signed(&mut self, sign: Piece, style: Style, text: &str, x: f64, y: f64, width: f64) -> f64 {
        self.put(x, y, (SIGN, SIGN), sign);
        let inside = SIGN + BUTTON_GAP;
        let height = self.text(style, text, x + inside, y, width - inside);
        height.max(SIGN)
    }

    /// Puts texts down, each with a number or a bullet; the height of all.
    fn list<'t>(
        &mut self,
        items: impl Iterator<Item = (String, &'t str)>,
        x: f64,
        top: f64,
        width: f64,
    ) -> f64 {
        let mut y = top;
        for (i, (sign, text)) in items.enumerate() {
            if i > 0 {
                y += 4.0;
            }
            self.text(Style::Sentence, &sign, x, y, NUMBER - 2.0);
            y += self.text(Style::Sentence, text, x + NUMBER, y, width - NUMBER);
        }
        y - top
    }

    fn head(&mut self, line: &Line, x: f64, y: f64, width: f64) -> f64 {
        let Line::Head {
            tile,
            title,
            tag,
            text,
            state,
        } = line
        else {
            return 0.0;
        };
        let text_x = x + TILE + HEAD_GAP;
        let state = self.state(state);
        let state_width = state.iter().map(|((w, _), gap, _)| w + gap).sum::<f64>();
        let gap = if state.is_empty() { 0.0 } else { HEAD_GAP };
        let room = x + width - state_width - gap - text_x;
        let (title_width, title_height) = self.ruler.text(Style::Strong, title, room);
        let text_height = self.ruler.text(Style::Sentence, text, room).1;
        let height = (title_height + 2.0 + text_height).max(TILE);
        let middle = |h: f64| y + ((height - h) / 2.0).round();

        self.put(text_x, y, (title_width, title_height), {
            Piece::Text(Style::Strong, title.clone())
        });
        if let Some((word, strong)) = tag {
            self.tag(
                word,
                *strong,
                text_x + title_width + 7.0,
                y,
                title_height,
                room,
            );
        }
        self.text(Style::Sentence, text, text_x, y + title_height + 2.0, room);
        // Beside one or two lines in the middle, beside more at the top.
        let tile_y = if height > 48.0 { y + 2.0 } else { middle(TILE) };
        self.put(x, tile_y, (TILE, TILE), Piece::Tile(*tile));
        let mut at = x + width - state_width;
        for ((w, h), gap, piece) in state {
            self.put(at, middle(h), (w, h), piece);
            at += w + gap;
        }
        height
    }

    /// Puts a word on a background of its own down, beside a title of `height` points.
    fn tag(&mut self, word: &str, strong: bool, x: f64, y: f64, height: f64, room: f64) {
        let style = if strong { Style::TagStrong } else { Style::Tag };
        let (w, h) = self.ruler.text(style, word, room);
        let y = y + ((height - h) / 2.0).round();
        let size = (w + 2.0 * TAG_PAD.0, h + 2.0 * TAG_PAD.1);
        self.put(x, y - TAG_PAD.1, size, Piece::Tag(strong));
        let words = Piece::Text(style, word.to_owned());
        self.put(x + TAG_PAD.0, y, (w, h), words);
    }

    /// What is at the right of a head, left to right, with the space after each.
    fn state(&self, state: &Shown) -> Vec<((f64, f64), f64, Piece)> {
        let word = |style, text: &str| {
            let size = self.ruler.text(style, text, f64::from(u16::MAX));
            (size, 0.0, Piece::Text(style, text.to_owned()))
        };
        let sign = (SIGN, SIGN);
        match state {
            Shown::Nothing => Vec::new(),
            Shown::Word(text) => vec![word(Style::Warn, text)],
            Shown::Busy(text) => vec![(sign, SIGN_GAP, Piece::Spinner), word(Style::Warn, text)],
            Shown::Sign(mark, text) => {
                let style = if *mark == Mark::Good {
                    Style::Good
                } else {
                    Style::Warn
                };
                vec![(sign, SIGN_GAP, Piece::Mark(*mark)), word(style, text)]
            }
        }
    }
}

/// Lays `screen` out for a sheet, with its buttons below it.
pub fn place_as_sheet(screen: &Screen, width: f64, ruler: &dyn Ruler) -> Placed {
    let mut all = place_screen(screen, width, 22.0, ruler);
    for (rect, _) in &mut all.pieces {
        rect.y += SHEET_TOP;
    }
    all.height += SHEET_TOP;
    let foot = place_foot(&screen.foot, width, ruler);
    for (rect, piece) in foot.pieces {
        let y = rect.y + all.height;
        all.pieces.push((Rect { y, ..rect }, piece));
    }
    all.height += foot.height;
    all
}
