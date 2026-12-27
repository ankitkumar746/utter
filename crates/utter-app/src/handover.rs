//! How a start of the utter program turns into exactly one running utter. launchd's
//! copy runs; every other normal start asks launchd to start that copy (`utter start`)
//! and ends, or, when utter.app was opened, goes on as utter's window. Only `utter daemon --headless`, or a development home, runs in the foreground,
//! still behind the one-copy lock.

/// What is known about this start of the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The command was `utter daemon` (no command at all when Finder opens utter.app).
    pub daemon_cmd: bool,
    /// `--launchd`: written only into utter's launchd entry.
    pub launchd_flag: bool,
    /// `--headless`.
    pub headless: bool,
    /// The home is `~/.utter` (no `UTTER_HOME` elsewhere).
    pub default_home: bool,
    /// Opened by Finder or System Settings (Launch Services): no command, parent
    /// process 1, no terminal.
    pub opened_as_app: bool,
    /// A window server is there to draw a menu on (not over SSH).
    pub window_server: bool,
}

/// What to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// launchd's copy with a menu bar icon.
    RunWithMenu,
    /// Run here without any menu, key or microphone code.
    RunHeadless,
    /// Do what `utter start` does, then end.
    AskLaunchd,
    /// utter.app was opened: show utter's window, and start utter if it does not run.
    OpenWindow,
    /// No command given: show the usage, as today.
    Usage,
}

/// The one decision, made before any menu or key code exists.
pub fn decide(f: Facts) -> Start {
    if !f.daemon_cmd {
        return if f.opened_as_app && f.default_home {
            Start::OpenWindow
        } else {
            Start::Usage
        };
    }
    if f.launchd_flag {
        return if f.default_home && !f.headless && f.window_server {
            Start::RunWithMenu
        } else {
            Start::RunHeadless
        };
    }
    if f.headless || !f.default_home {
        Start::RunHeadless
    } else {
        Start::AskLaunchd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAUNCHD: Facts = Facts {
        daemon_cmd: true,
        launchd_flag: true,
        headless: false,
        default_home: true,
        opened_as_app: false,
        window_server: true,
    };

    #[test]
    fn launchds_copy_runs_with_the_menu_when_it_can() {
        assert_eq!(decide(LAUNCHD), Start::RunWithMenu);
        for no_menu in [
            Facts {
                headless: true,
                ..LAUNCHD
            },
            Facts {
                default_home: false,
                ..LAUNCHD
            },
            Facts {
                window_server: false,
                ..LAUNCHD
            },
        ] {
            assert_eq!(decide(no_menu), Start::RunHeadless, "{no_menu:?}");
        }
    }

    #[test]
    fn a_hand_typed_daemon_asks_launchd_so_only_one_utter_runs() {
        let typed = Facts {
            launchd_flag: false,
            ..LAUNCHD
        };
        assert_eq!(decide(typed), Start::AskLaunchd);
        assert_eq!(
            decide(Facts {
                window_server: false,
                ..typed
            }),
            Start::AskLaunchd
        );
    }

    #[test]
    fn only_headless_or_a_development_home_runs_in_the_foreground() {
        let typed = Facts {
            launchd_flag: false,
            ..LAUNCHD
        };
        assert_eq!(
            decide(Facts {
                headless: true,
                ..typed
            }),
            Start::RunHeadless
        );
        assert_eq!(
            decide(Facts {
                default_home: false,
                ..typed
            }),
            Start::RunHeadless
        );
    }

    #[test]
    fn opening_the_app_opens_its_window_and_a_bare_command_shows_usage() {
        let finder = Facts {
            daemon_cmd: false,
            launchd_flag: false,
            opened_as_app: true,
            ..LAUNCHD
        };
        assert_eq!(decide(finder), Start::OpenWindow);
        assert_eq!(
            decide(Facts {
                opened_as_app: false,
                ..finder
            }),
            Start::Usage
        );
        assert_eq!(
            decide(Facts {
                default_home: false,
                ..finder
            }),
            Start::Usage
        );
    }
}
