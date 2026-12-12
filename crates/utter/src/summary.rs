//! The two lines `utter status` opens with: is utter running, and does it start at
//! login. Coloured only for a terminal, and never only colour: the word says it too.

use std::ffi::OsStr;

/// Whether utter runs, as `utter status` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// Answering; the launchd process id when launchd runs it.
    Running(Option<u32>),
    /// Starting or loading its model.
    Starting,
    /// Shutting down.
    Stopping,
    /// Not running (quit, stopped, or never started).
    NotRunning,
    /// Running, but cannot transcribe; the reason.
    Error(String),
}

/// Reads health's `state` and `detail` (contract v1), with launchd's process id.
pub fn run_from_health(state: &str, detail: Option<&str>, pid: Option<u32>) -> Run {
    match (state, detail) {
        ("ready", _) => Run::Running(pid),
        ("starting" | "loading", _) => Run::Starting,
        // Starting and stopping show as `error` in health, with these details.
        ("error", Some("utter is starting")) => Run::Starting,
        ("error", Some("utter is stopping")) => Run::Stopping,
        ("error", detail) => Run::Error(crate::cmd::printable(detail.unwrap_or("unknown"))),
        (other, _) => Run::Error(format!("unknown state {}", crate::cmd::printable(other))),
    }
}

/// Colour for a terminal only, and never when `NO_COLOR` is set to anything non-empty
/// (no-color.org).
pub fn colour_wanted(is_terminal: bool, no_color: Option<&OsStr>) -> bool {
    is_terminal && no_color.is_none_or(OsStr::is_empty)
}

const GREEN: &str = "32";
const GREY: &str = "90";
const YELLOW: &str = "33";
const RED: &str = "31";

/// `● word`, in `colour` when colour is on.
fn dot(word: &str, colour: &str, on: bool) -> String {
    if on {
        format!("\u{1b}[{colour}m● {word}\u{1b}[0m")
    } else {
        format!("● {word}")
    }
}

/// The summary lines, each ending in a newline. `login` is `None` when utter's home is
/// not the default one, where start at login does not apply.
pub fn lines(run: &Run, login: Option<bool>, colour: bool) -> String {
    let first = match run {
        Run::Running(Some(pid)) => format!("{} (pid {pid})", dot("running", GREEN, colour)),
        Run::Running(None) => dot("running", GREEN, colour),
        Run::Starting => dot("starting…", YELLOW, colour),
        Run::Stopping => dot("stopping…", YELLOW, colour),
        Run::NotRunning => dot("not running", GREY, colour),
        Run::Error(why) => format!("{} — {why}", dot("error", RED, colour)),
    };
    let mut text = format!("utter      {first}\n");
    if let Some(on) = login {
        let word = if on {
            dot("enabled", GREEN, colour)
        } else {
            dot("disabled", GREY, colour)
        };
        text.push_str(&format!("at login   {word}\n"));
    }
    if *run == Run::NotRunning {
        let hint = match login {
            Some(true) => "start: utter start",
            Some(false) => "start: utter start · login start: utter enable",
            None => "start: utter daemon",
        };
        text.push_str(&format!("           {hint}\n"));
    }
    text
}

/// `dictation  on — Microphone ✓ · …`: dictation's setting and the running utter's
/// grants (`None` when they cannot be trusted).
pub fn dictation_line(on: bool, p: Option<&utter_app::permissions::Permissions>) -> String {
    use utter_app::permissions::Grant;
    if !on {
        return "dictation  off\n".into();
    }
    let Some(p) = p else {
        return "dictation  on — permissions unknown (utter doctor)\n".into();
    };
    let mark = |g: Grant| match g {
        Grant::Allowed => "✓",
        Grant::Denied | Grant::Restricted => "✗",
        Grant::NotAsked | Grant::Unknown => "?",
    };
    format!(
        "dictation  on — Microphone {} · Input Monitoring {} · Accessibility {}\n",
        mark(p.microphone),
        mark(p.input_monitoring),
        mark(p.post_events)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const GREEN: &str = "\u{1b}[32m";
    const GREY: &str = "\u{1b}[90m";
    const YELLOW: &str = "\u{1b}[33m";
    const RED: &str = "\u{1b}[31m";

    #[test]
    fn health_states_map_to_what_people_see() {
        assert_eq!(
            run_from_health("ready", None, Some(7)),
            Run::Running(Some(7))
        );
        assert_eq!(run_from_health("ready", None, None), Run::Running(None));
        assert_eq!(run_from_health("starting", None, Some(7)), Run::Starting);
        assert_eq!(run_from_health("loading", None, Some(7)), Run::Starting);
        assert_eq!(
            run_from_health("error", Some("utter is starting"), None),
            Run::Starting
        );
        assert_eq!(
            run_from_health("error", Some("utter is stopping"), None),
            Run::Stopping
        );
        assert_eq!(
            run_from_health("error", Some("settings: bad \u{1b}[31mvalue"), None),
            Run::Error("settings: bad [31mvalue".into()),
            "printed safely"
        );
        assert_eq!(
            run_from_health("weird", None, None),
            Run::Error("unknown state weird".into())
        );
    }

    #[test]
    fn colour_only_for_a_terminal_without_no_color() {
        assert!(colour_wanted(true, None));
        assert!(!colour_wanted(false, None));
        assert!(!colour_wanted(true, Some(OsStr::new("1"))));
        assert!(
            colour_wanted(true, Some(OsStr::new(""))),
            "empty NO_COLOR is unset"
        );
    }

    #[test]
    fn running_and_enabled_are_green() {
        let text = lines(&Run::Running(Some(85807)), Some(true), true);
        assert_eq!(
            text,
            format!(
                "utter      {GREEN}● running\u{1b}[0m (pid 85807)\nat login   {GREEN}● enabled\u{1b}[0m\n"
            )
        );
    }

    #[test]
    fn without_colour_the_words_say_it_all() {
        let text = lines(&Run::Running(None), Some(false), false);
        assert_eq!(text, "utter      ● running\nat login   ● disabled\n");
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn stopped_is_grey_with_how_to_start() {
        let text = lines(&Run::NotRunning, Some(false), true);
        assert!(text.contains(&format!("{GREY}● not running")), "{text:?}");
        assert!(text.contains(&format!("{GREY}● disabled")), "{text:?}");
        assert!(
            text.ends_with("           start: utter start · login start: utter enable\n"),
            "{text:?}"
        );
        let enabled = lines(&Run::NotRunning, Some(true), false);
        assert!(
            enabled.ends_with("           start: utter start\n"),
            "{enabled:?}"
        );
    }

    #[test]
    fn starting_and_stopping_are_yellow_and_errors_red() {
        assert!(lines(&Run::Starting, Some(true), true).contains(&format!("{YELLOW}● starting…")));
        assert!(lines(&Run::Stopping, Some(true), true).contains(&format!("{YELLOW}● stopping…")));
        let error = lines(&Run::Error("settings".into()), Some(true), true);
        assert!(
            error.starts_with(&format!("utter      {RED}● error\u{1b}[0m — settings\n")),
            "{error:?}"
        );
    }

    #[test]
    fn a_home_without_login_start_shows_only_the_first_line() {
        let text = lines(&Run::NotRunning, None, false);
        assert_eq!(
            text,
            "utter      ● not running\n           start: utter daemon\n"
        );
    }

    #[test]
    fn the_dictation_line_shows_each_permission() {
        use utter_app::permissions::{Grant::*, Permissions};
        let p = Permissions {
            pid: 1,
            build: "b".into(),
            microphone: Allowed,
            input_monitoring: NotAsked,
            post_events: Denied,
        };
        assert_eq!(
            dictation_line(true, Some(&p)),
            "dictation  on — Microphone ✓ · Input Monitoring ? · Accessibility ✗\n"
        );
        assert_eq!(
            dictation_line(true, None),
            "dictation  on — permissions unknown (utter doctor)\n"
        );
        assert_eq!(dictation_line(false, Some(&p)), "dictation  off\n");
    }
}
