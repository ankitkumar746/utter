//! What every command shares: its error, and where it writes.

use std::io::Write;

/// A failed command: the message for people, which says what to do next.
#[derive(Debug)]
pub struct CmdError(pub String);

/// The message of a failed write to a closed pipe.
pub const BROKEN_PIPE: &str = "broken pipe";

/// The message of a failure the command has already explained in its output (exit 1,
/// nothing more printed).
pub const SAID_ALREADY: &str = "(already said)";

impl<E: std::fmt::Display + 'static> From<E> for CmdError {
    fn from(e: E) -> Self {
        let any: &dyn std::any::Any = &e;
        match any.downcast_ref::<std::io::Error>() {
            Some(io) if io.kind() == std::io::ErrorKind::BrokenPipe => {
                CmdError(BROKEN_PIPE.to_owned())
            }
            _ => CmdError(e.to_string()),
        }
    }
}

/// Where a command writes: normal output, and messages for people.
pub struct Out<'a> {
    /// Normal output (data, `--json`).
    pub out: &'a mut dyn Write,
    /// Notes and warnings.
    pub err: &'a mut dyn Write,
}

/// Text safe to print to a terminal: tabs and newlines become spaces; control
/// characters (terminal escapes) and Unicode direction overrides, which could disguise
/// what is shown, are dropped.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn printable_drops_escapes_and_direction_marks() {
        assert_eq!(
            super::printable("a\u{1b}[31mb\u{202e}c\u{9b}d\te\u{7f}"),
            "a[31mbcd e"
        );
    }
}
