//! How the running utter opens its window: as an app of its own.

use std::path::Path;
use std::process::Command;

use super::Section;

/// Opens the window of the utter at `exe`, on `page` if one is asked for (a window that is
/// open already turns to it).
///
/// utter.app is opened through macOS (`open -n`), not started as utter's child: the window
/// may restart utter, and launchd ends a service's children with it.
pub fn command(exe: &Path, page: Option<Section>) -> Command {
    let mut command = window(exe);
    if let Some(page) = page {
        command.args(["--page", page.word()]);
    }
    command
}

/// Runs `open` to its end; `Err` tells the user that no window came.
pub fn finished(open: &mut Command) -> Result<(), String> {
    let why = match open.status() {
        Ok(status) if status.success() => return Ok(()),
        Ok(status) => status.to_string(),
        Err(e) => e.to_string(),
    };
    Err(format!(
        "utter could not open its window ({why}). Is utter.app still in your Applications folder?"
    ))
}

fn window(exe: &Path) -> Command {
    let app = exe.ancestors().nth(3).filter(|app| {
        app.extension().is_some_and(|e| e == "app") && exe.starts_with(app.join("Contents/MacOS"))
    });
    let Some(app) = app else {
        // A development build has no app to open.
        let mut command = Command::new(exe);
        command.arg("window");
        return command;
    };
    let mut command = Command::new("/usr/bin/open");
    command
        .args(["-n", "-a"])
        .arg(app)
        .args(["--args", "window"]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(exe: &str, page: Option<Section>) -> Vec<String> {
        let command = command(Path::new(exe), page);
        [command.get_program()]
            .into_iter()
            .chain(command.get_args())
            .map(|w| w.to_str().expect("utf8").to_owned())
            .collect()
    }

    #[test]
    fn the_app_is_opened_by_macos_as_a_second_copy() {
        assert_eq!(
            words("/A b/utter.app/Contents/MacOS/utter", None),
            [
                "/usr/bin/open",
                "-n",
                "-a",
                "/A b/utter.app",
                "--args",
                "window"
            ]
        );
    }

    #[test]
    fn a_development_build_is_started_directly() {
        for exe in ["/src/target/release/utter", "/x.app/utter", "/utter"] {
            assert_eq!(words(exe, None), [exe, "window"]);
        }
    }

    #[test]
    fn a_window_that_did_not_open_is_noticed() {
        assert_eq!(finished(&mut Command::new("/usr/bin/true")), Ok(()));
        for program in ["/usr/bin/false", "/no/such/program"] {
            let said = finished(&mut Command::new(program)).expect_err(program);
            assert!(
                said.starts_with("utter could not open its window"),
                "{said}"
            );
        }
    }

    #[test]
    fn a_page_can_be_asked_for() {
        let about = Some(Section::About);
        let app = words("/utter.app/Contents/MacOS/utter", about);
        assert_eq!(app[4..], ["--args", "window", "--page", "about"]);
        assert_eq!(words("/utter", about)[1..], ["window", "--page", "about"]);
    }

    #[test]
    fn a_page_is_found_again_by_its_word() {
        for section in Section::ALL {
            assert_eq!(Section::from_word(section.word()), Some(section));
        }
        for other in ["", "About", "setup", "about "] {
            assert_eq!(Section::from_word(other), None);
        }
    }
}
