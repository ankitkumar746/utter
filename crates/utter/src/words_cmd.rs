//! `utter words [add | remove | try]`: the user's own word list, `~/.utter/words.toml`.
//! The running utter picks changes up within 2 s.

use utter_core::paths::UtterHome;
use utter_core::words::{self, Entry, Words, WordsError};

use crate::cmd::{CmdError, Out, printable};

/// A mistake in the file, as people read it.
pub fn file_problem(home: &UtterHome, e: &WordsError) -> String {
    format!("{}: {e}", home.words_file().display())
}

fn load(home: &UtterHome) -> Result<Words, CmdError> {
    words::load(&home.words_file()).map_err(|e| CmdError(file_problem(home, &e)))
}

/// `utter words`.
pub fn list(home: &UtterHome, io: &mut Out<'_>) -> Result<(), CmdError> {
    let words = load(home)?;
    if words.entries().is_empty() {
        writeln!(
            io.out,
            "Your word list is empty. Add what utter gets wrong and what it should type, such as\n  utter words add \"cube control\" kubectl"
        )?;
        return Ok(());
    }
    let shown: Vec<(String, String)> = words
        .entries()
        .iter()
        .map(|e| (printable(&e.heard), printable(&e.typed)))
        .collect();
    let width = shown.iter().map(|(h, _)| h.chars().count()).max();
    for (heard, typed) in &shown {
        writeln!(io.out, "{heard:<0$}  →  {typed}", width.unwrap_or(0))?;
    }
    writeln!(io.out, "\nFile: {}", home.words_file().display())?;
    Ok(())
}

/// `utter words add <heard> <typed>`.
pub fn add(home: &UtterHome, heard: &str, typed: &str, io: &mut Out<'_>) -> Result<(), CmdError> {
    // What is wrong with the pair itself, before the file is looked at.
    let one =
        Words::new([(heard.to_owned(), typed.to_owned())]).map_err(|p| CmdError(p.to_string()))?;
    home.ensure()?;
    let replaced = words::add(&home.words_file(), heard, typed)
        .map_err(|e| CmdError(file_problem(home, &e)))?;
    for Entry { heard, typed } in one.entries() {
        writeln!(
            io.out,
            "{}Every “{}” now becomes “{}”. The running utter uses it within 2 seconds.",
            if replaced { "Replaced. " } else { "" },
            printable(heard),
            printable(typed)
        )?;
    }
    Ok(())
}

/// `utter words remove <heard>`.
pub fn remove(home: &UtterHome, heard: &str, io: &mut Out<'_>) -> Result<(), CmdError> {
    let shown = printable(heard.trim());
    // Nothing to lock or write where there is no list.
    let there = load(home)?.find(heard).is_some()
        && words::remove(&home.words_file(), heard)
            .map_err(|e| CmdError(file_problem(home, &e)))?;
    if !there {
        return Err(CmdError(format!(
            "“{shown}” is not on your word list; `utter words` shows it"
        )));
    }
    writeln!(io.out, "Removed “{shown}”.")?;
    Ok(())
}

/// `utter words try <text>`.
pub fn try_out(home: &UtterHome, text: &str, io: &mut Out<'_>) -> Result<(), CmdError> {
    writeln!(io.out, "{}", printable(&load(home)?.apply(text)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        home.ensure().expect("home");
        (dir, home)
    }

    fn run(f: impl FnOnce(&mut Out<'_>) -> Result<(), CmdError>) -> Result<String, String> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        f(&mut Out {
            out: &mut out,
            err: &mut err,
        })
        .map_err(|CmdError(why)| why)?;
        Ok(String::from_utf8(out).expect("utf8"))
    }

    #[test]
    fn add_list_try_and_remove() {
        let (_d, home) = home();
        assert!(
            run(|io| list(&home, io))
                .expect("empty")
                .contains("is empty")
        );
        assert!(
            run(|io| remove(&home, "x", io)).is_err_and(|e| e.contains("not on your word list"))
        );
        assert!(!home.words_file().exists(), "nothing written");
        let said = run(|io| add(&home, "cube control", "kubectl", io)).expect("added");
        assert!(
            said.starts_with("Every “cube control” now becomes “kubectl”."),
            "{said}"
        );
        run(|io| add(&home, "engine x", "Nginx", io)).expect("added");
        let said = run(|io| add(&home, "Engine-X", "nginx", io)).expect("replaced");
        assert!(said.starts_with("Replaced. Every “Engine-X”"), "{said}");
        let shown = run(|io| list(&home, io)).expect("list");
        assert!(
            shown.starts_with("cube control  →  kubectl\nEngine-X      →  nginx\n\nFile: "),
            "{shown}"
        );
        assert_eq!(
            run(|io| try_out(&home, "Open cube control.", io)).expect("try"),
            "Open kubectl.\n"
        );
        assert_eq!(
            run(|io| remove(&home, "cube control", io)).expect("removed"),
            "Removed “cube control”.\n"
        );
        assert_eq!(
            run(|io| try_out(&home, "cube control", io)).expect("try"),
            "cube control\n"
        );
    }

    #[test]
    fn mistakes_are_explained() {
        let (_d, home) = home();
        assert_eq!(
            run(|io| add(&home, "...", "x", io)).expect_err("no letter"),
            "what utter hears needs at least one letter or digit"
        );
        assert!(!home.words_file().exists());
        std::fs::write(home.words_file(), "a = \"b\"\nbroken").expect("write");
        for r in [
            run(|io| list(&home, io)),
            run(|io| add(&home, "c", "d", io)),
            run(|io| remove(&home, "a", io)),
            run(|io| try_out(&home, "a", io)),
        ] {
            let why = r.expect_err("a mistake in the file");
            assert!(
                why.contains("words.toml: line 2: each line must look like"),
                "{why}"
            );
        }
    }
}
