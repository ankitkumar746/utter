//! How `utter setup` looks in a terminal: headings, ticks and side notes. Colour only
//! underlines what the words already say, so it reads the same without.

use std::io::{self, Write};

/// Whether to use colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    colour: bool,
}

const BOLD: &str = "1";
const GREEN: &str = "32";
const RED: &str = "31";
const GREY: &str = "90";

impl Look {
    /// No colour.
    pub const PLAIN: Look = Look { colour: false };

    /// Colour for a terminal that has it, unless `NO_COLOR` is set.
    pub fn new(is_terminal: bool) -> Look {
        let var = |name| std::env::var_os(name);
        Look {
            colour: var("TERM").is_some_and(|t| t != "dumb")
                && crate::summary::colour_wanted(is_terminal, var("NO_COLOR").as_deref()),
        }
    }

    fn paint(self, text: &str, code: &str) -> String {
        if self.colour {
            format!("\u{1b}[{code}m{text}\u{1b}[0m")
        } else {
            text.to_owned()
        }
    }
    /// A heading or a name.
    pub fn bold(self, text: &str) -> String {
        self.paint(text, BOLD)
    }
    /// A side note.
    pub fn grey(self, text: &str) -> String {
        self.paint(text, GREY)
    }
    /// `✓ text`, for what worked.
    pub fn good(self, text: &str) -> String {
        format!("{} {text}", self.paint("✓", GREEN))
    }
    /// `✗ text`, for what did not.
    pub fn bad(self, text: &str) -> String {
        format!("{} {text}", self.paint("✗", RED))
    }
}

/// Puts `pad` before each line written to `to`.
pub struct Indented<'a> {
    to: &'a mut dyn Write,
    pad: &'static str,
    new_line: bool,
}

impl<'a> Indented<'a> {
    /// Starts at the beginning of a line.
    pub fn new(to: &'a mut dyn Write, pad: &'static str) -> Indented<'a> {
        Indented {
            to,
            pad,
            new_line: true,
        }
    }
}

impl Write for Indented<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for line in buf.split_inclusive(|b| *b == b'\n') {
            if self.new_line && line != b"\n" {
                self.to.write_all(self.pad.as_bytes())?;
            }
            self.to.write_all(line)?;
            self.new_line = line.ends_with(b"\n");
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_are_the_same_without_colour() {
        let colour = Look { colour: true };
        assert_eq!(colour.good("Allowed"), "\u{1b}[32m✓\u{1b}[0m Allowed");
        assert_eq!(Look::PLAIN.good("Allowed"), "✓ Allowed");
        assert_eq!(Look::PLAIN.bad("Refused"), "✗ Refused");
        assert_eq!(Look::PLAIN.bold("READY"), "READY");
        assert_eq!(Look::PLAIN.grey("later"), "later");
        assert_eq!(Look::new(false), Look::PLAIN);
    }

    #[test]
    fn every_line_is_indented_however_it_is_written() {
        let mut out = Vec::new();
        {
            let mut w = Indented::new(&mut out, "  ");
            write!(w, "a").expect("write");
            write!(w, "b\n\nc\n").expect("write");
            writeln!(w, "d").expect("write");
        }
        assert_eq!(String::from_utf8(out).expect("utf8"), "  ab\n\n  c\n  d\n");
    }
}
