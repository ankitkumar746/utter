//! Uninstalling from the window: the script of `utter uninstall`, without its questions (the
//! window's sheet asked them), and what it says, for the window's last screen.

use std::fs::File;
use std::io::{Read, Seek};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use utter_app::window::recording::Unsaved;
use utter_app::window::removal::{Removal, Rest};

use super::*;

/// What the script did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// It says that everything is gone.
    pub clean: bool,
    /// What it said.
    pub said: String,
    /// What the tools it uses complained about.
    pub errors: String,
}

/// The script's options.
pub(super) fn options(keychain: bool) -> &'static [&'static str] {
    if keychain {
        &["--yes", "--delete-keychain"]
    } else {
        &["--yes"]
    }
}

/// The script, not started yet. It knows only the default home: for the window of another one
/// it would remove an utter that window is not about.
pub(super) fn script(home: &UtterHome, keychain: bool) -> Result<Command, CmdError> {
    crate::service::require_default_home(home)?;
    Ok(crate::uninstall_command(
        options(keychain),
        cfg!(debug_assertions),
    ))
}

/// A new file without a name, only for this process and those it starts.
fn unnamed() -> std::io::Result<File> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    let name = format!("utter-uninstall-{:016x}", u64::from_ne_bytes(bytes));
    let path = std::env::temp_dir().join(name);
    let mut options = File::options();
    options.read(true).write(true).create_new(true).mode(0o600);
    let file = options.open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

/// Runs `script` to its end. It goes on when this process ends first: the script deletes the
/// app that this process is from, and must not stop half way. So it writes to files (nobody
/// reads a pipe any more then, which would end it) and is in a group of its own.
pub(super) fn run_apart(mut script: Command) -> std::io::Result<Removed> {
    let (mut said, mut errors) = (unnamed()?, unnamed()?);
    let status = script
        // The folder it was started in may be one that goes.
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(said.try_clone()?)
        .stderr(errors.try_clone()?)
        .status()?;
    let read = |file: &mut File| {
        let mut bytes = Vec::new();
        file.rewind()?;
        file.read_to_end(&mut bytes)?;
        std::io::Result::Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok(Removed {
        clean: status.success(),
        // It ran: not being able to read what it said must not look as if it had not.
        said: read(&mut said).unwrap_or_default(),
        errors: read(&mut errors).unwrap_or_default(),
    })
}

/// The script's last line, about the source folder; the window names that folder itself.
const LAST: &str = "Not removed: the folder";

/// What is still there, from what the script said. A line it does not know is shown.
fn rest(removed: &Removed) -> Rest {
    let mut rest = Rest::default();
    // What goes is listed first, then an empty line.
    let said = removed.said.split_once("\n\n").map_or("", |(_, said)| said);
    let mut in_kept = false;
    for line in said.lines().filter(|l| !l.trim().is_empty()) {
        let starts = |words: &[&str]| words.iter().any(|w| line.starts_with(w));
        if starts(&[
            "Removed ",
            "Deleted ",
            "Stopped ",
            "Reset ",
            "utter is removed",
            LAST,
        ]) {
            continue;
        }
        let more = starts(&[" ", "Remove it with"]);
        if !more {
            in_kept = removed.clean || starts(&["Left ", "Kept ", "~/.utter is a link"]);
        }
        let list = if in_kept {
            &mut rest.kept
        } else {
            &mut rest.failed
        };
        let text = readable(line);
        match list.last_mut() {
            Some(last) if more => {
                last.push('\n');
                last.push_str(&text);
            }
            _ => list.push(text),
        }
    }
    if !removed.clean && !removed.said.contains(LAST) {
        let why = removed.errors.lines().rfind(|l| !l.trim().is_empty());
        let why = why.map_or_else(String::new, |why| format!(" ({})", readable(why)));
        rest.failed
            .push(format!("Uninstalling stopped before it was finished{why}."));
    } else if !removed.clean && rest.failed.is_empty() {
        rest.failed
            .push("Something could not be removed, and utter does not know what.".into());
    }
    rest
}

impl<O: Outside> RealDaemon<O> {
    /// Removes utter, after the window's sheet asked.
    pub(super) fn uninstall(&mut self, keychain: bool) -> Result<(), String> {
        {
            let mut now = lock(&self.now);
            if now.service.is_some() {
                return Err("utter is still busy with the last change. Try again soon.".into());
            }
            if now.getting.is_some() {
                // It would go on writing in the folder that is being deleted.
                return Err("A model is being downloaded. Cancel that first.".into());
            }
            // Its text would be gone with the page.
            match now.recording.as_ref().and_then(|(_, r)| r.unsaved()) {
                None => {}
                Some(Unsaved::Running | Unsaved::Stopped) => {
                    return Err("A recording is not finished. Finish or cancel it first.".into());
                }
                Some(Unsaved::Done) => {
                    return Err("A recording’s text is not saved. Save or copy it first.".into());
                }
            }
            now.removal = Some(Removal::Running);
        }
        self.leave_recording();
        let thread = self.spawn(move |home, outside, now| {
            let done = outside.uninstall(home, keychain);
            let mut now = lock(now);
            match done {
                Ok(removed) => now.removal = Some(Removal::Done(rest(&removed))),
                Err(e) => {
                    now.removal = None;
                    now.fail(format!("Nothing was removed. {}", sentence(&e.0)));
                }
            }
        });
        match thread {
            Ok(thread) => {
                self.keep(thread);
                Ok(())
            }
            Err(e) => {
                lock(&self.now).removal = None;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Stub, daemon, log, wait_until};
    use super::*;

    /// What the script says before it begins.
    const BEFORE: &str = "This removes utter from this Mac:\n  - the permissions you gave utter \
                          in macOS\nIt cannot be undone.\n\n";
    const AFTER: &str = "Not removed: the folder you cloned utter into (about 0.6 GB once \
                         built), and the build tools from Homebrew.\n";

    fn removed(clean: bool, said: &str) -> Removed {
        Removed {
            clean,
            said: format!("{BEFORE}{said}"),
            errors: String::new(),
        }
    }

    #[test]
    fn what_is_left_is_told_and_what_is_gone_is_not() {
        let r = removed(
            true,
            &format!(
                "Stopped utter and removed its login service.\nReset the permissions you gave \
                 utter.\nRemoved /Applications/utter.app.\nLeft /x/.cargo/bin/utter alone: it is \
                 not a link to utter.app (an older `cargo install`?).\nRemove it with: cargo \
                 uninstall utter\nDeleted ~/.utter (models).\nKept utter's signing keychain. To \
                 delete it: security delete-keychain \"/k\"\nutter is removed.\n{AFTER}"
            ),
        );
        let rest = rest(&r);
        assert_eq!(rest.failed, [""; 0]);
        assert_eq!(
            rest.kept,
            [
                "Left /x/.cargo/bin/utter alone: it is not a link to utter.app (an older “cargo \
                 install”?).\nRemove it with: cargo uninstall utter",
                "Kept utter's signing keychain. To delete it: security delete-keychain \"/k\"",
            ]
        );
    }

    #[test]
    fn what_could_not_be_removed_is_told_apart() {
        let r = removed(
            false,
            &format!(
                "Could not remove /Applications/utter.app; drag it to the Trash.\nKept utter's \
                 signing keychain. To delete it: x\n\nOne thing is left: macOS did not reset \
                 utter's permissions. Do it by hand:\n  1. Open System Settings.\n     Then \
                 more.\n{AFTER}"
            ),
        );
        let rest = rest(&r);
        assert_eq!(
            rest.failed,
            [
                "Could not remove /Applications/utter.app; drag it to the Trash.",
                "One thing is left: macOS did not reset utter's permissions. Do it by hand:\n1. \
                 Open System Settings.\nThen more.",
            ]
        );
        assert_eq!(rest.kept.len(), 1);
    }

    /// Never "removed" when the script did not say so.
    #[test]
    fn a_script_that_stopped_early_is_a_failure() {
        let mut r = removed(false, "Removed /Applications/utter.app.\n");
        r.errors = "rm: a\nrm: no \u{1b}[31mspace\n\n".into();
        assert_eq!(
            rest(&r).failed,
            ["Uninstalling stopped before it was finished (rm: no [31mspace)."]
        );
        r.said = String::new();
        r.errors = String::new();
        assert_eq!(
            rest(&r).failed,
            ["Uninstalling stopped before it was finished."]
        );
        assert_eq!(rest(&removed(false, AFTER)).failed.len(), 1);
    }

    #[test]
    fn the_script_runs_to_its_end_without_a_terminal() {
        let mut script = Command::new("/bin/bash");
        script.args(["-c", "read -r a; pwd; echo \"[$a]\"; echo oh >&2; exit 1"]);
        let removed = run_apart(script).expect("ran");
        assert_eq!(
            removed,
            Removed {
                clean: false,
                said: "/\n[]\n".into(),
                errors: "oh\n".into(),
            }
        );
        assert!(run_apart(Command::new("/nothing/here")).is_err());
    }

    /// The window's process may end first, whatever ends it: a signal to its group must not
    /// reach the script, nor a write to a pipe nobody reads.
    #[test]
    fn the_script_does_not_depend_on_the_window() {
        let mut script = Command::new("/bin/bash");
        let ask = "[[ $(ps -o pgid= -p $$) -eq $$ ]] && echo own group\n\
                   for f in 1 2; do [[ -f /dev/fd/$f ]] && echo file; done";
        script.args(["-c", ask]);
        let removed = run_apart(script).expect("ran");
        assert_eq!(removed.said, "own group\nfile\nfile\n", "{removed:?}");
    }

    #[test]
    fn uninstalling_runs_once_and_nothing_after_it() {
        for keychain in [false, true] {
            let (_dir, mut d) = daemon(Stub {
                removed: Some(removed(true, AFTER)),
                ..Stub::default()
            });
            d.act(Action::Uninstall { keychain }).expect("started");
            assert!(d.act(Action::Start).is_err(), "it would come back");
            assert!(d.act(Action::Uninstall { keychain }).is_err(), "once");
            let state = wait_until(&d, |s| s.removal != Some(Removal::Running));
            assert_eq!(state.removal, Some(Removal::Done(Rest::default())));
            assert!(d.act(Action::Start).is_err());
            assert_eq!(log(&d), [format!("uninstall {:?}", options(keychain))]);
            assert_eq!(d.failure(), None);
        }
        assert_eq!(options(false), ["--yes"]);
        assert_eq!(options(true), ["--yes", "--delete-keychain"]);
    }

    #[test]
    fn uninstalling_that_did_not_start_goes_back_to_the_settings() {
        let (_dir, mut d) = daemon(Stub::default());
        d.act(Action::Uninstall { keychain: true })
            .expect("started");
        wait_until(&d, |s| s.removal.is_none());
        let failure = d.failure().expect("told");
        assert!(failure.starts_with("Nothing was removed. "), "{failure}");
        assert!(d.home.root().exists());
    }

    /// Only made here, never started: it would remove this Mac's own utter.
    #[test]
    fn only_the_window_of_the_default_home_can_uninstall() {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        let e = script(&home, true).expect_err("refused");
        assert!(e.0.contains("UTTER_HOME"), "{}", e.0);
    }

    #[test]
    fn uninstalling_waits_for_other_work() {
        let (_dir, mut d) = daemon(Stub::default());
        let uninstall = Action::Uninstall { keychain: false };
        lock(&d.now).getting = Some(("m-small", Disk::Getting(1)));
        assert!(d.act(uninstall).is_err(), "a download writes there");
        lock(&d.now).getting = None;
        lock(&d.now).service = Some(Under {
            change: None,
            login: None,
        });
        assert!(d.act(uninstall).is_err(), "busy");
        assert!(log(&d).is_empty() && d.state().removal.is_none());
    }
}
