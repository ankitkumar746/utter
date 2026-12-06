//! What every command shares: its error, and where it writes.

use std::io::Write;

/// A failed command: the message for people, which says what to do next.
#[derive(Debug)]
pub struct CmdError(pub String);

impl<E: std::fmt::Display> From<E> for CmdError {
    fn from(e: E) -> Self {
        CmdError(e.to_string())
    }
}

/// Where a command writes: normal output, and messages for people.
pub struct Out<'a> {
    /// Normal output (data, `--json`).
    pub out: &'a mut dyn Write,
    /// Notes and warnings.
    pub err: &'a mut dyn Write,
}
