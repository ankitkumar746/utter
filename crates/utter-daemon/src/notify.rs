//! macOS notifications when utter enters the `error` state (spec 17e, U4): on every
//! entry, except "no model chosen" (a fresh install), at most once per reason per 10
//! minutes, and only with the `notifications` setting on. Sent with `/usr/bin/osascript`
//! by absolute path, a cleared environment and the text as an argument (never inside
//! the script), with a 5 s limit (I7, m5).

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often one reason may notify.
pub const QUIET_FOR: Duration = Duration::from_secs(10 * 60);
/// The longest osascript may run.
const OSASCRIPT_LIMIT: Duration = Duration::from_secs(5);

/// How notifications are shown.
#[derive(Clone)]
pub enum Notifier {
    /// macOS notifications through osascript.
    Osascript,
    /// None (tests, and anything without a desktop).
    Off,
    /// A function given the text (tests).
    Custom(Arc<dyn Fn(&str) + Send + Sync>),
}

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Notifier::Osascript => "Osascript",
            Notifier::Off => "Off",
            Notifier::Custom(_) => "Custom",
        })
    }
}

impl Notifier {
    /// Shows `text`. Blocking (up to 5 s for osascript); call off the async runtime.
    /// `spawn_lock` is held while the process starts (descriptor rule, 17b).
    pub fn show(&self, text: &str, spawn_lock: Option<&Mutex<()>>) {
        match self {
            Notifier::Off => {}
            Notifier::Custom(f) => f(text),
            Notifier::Osascript => osascript(text, spawn_lock),
        }
    }
}

fn osascript(text: &str, spawn_lock: Option<&Mutex<()>>) {
    let child = {
        let _no_spawn =
            spawn_lock.map(|l| l.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        Command::new("/usr/bin/osascript")
            .env_clear()
            .args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 1 of argv) with title \"utter\"",
                "-e",
                "end run",
                text,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    let Ok(mut child) = child else { return };
    let until = Instant::now() + OSASCRIPT_LIMIT;
    while Instant::now() < until {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Decides when to notify, from the states utter goes through.
#[derive(Debug)]
pub struct Gate {
    /// The error reason now, if in `error`.
    current: Option<String>,
    /// When each reason last notified.
    sent: HashMap<String, Instant>,
    quiet_for: Duration,
}

impl Gate {
    /// A gate allowing one notification per reason per `quiet_for`.
    pub fn new(quiet_for: Duration) -> Gate {
        Gate {
            current: None,
            sent: HashMap::new(),
            quiet_for,
        }
    }

    /// Takes the current state (`error` with its detail, or anything else) and returns
    /// the text to show, if this is a new entry into `error` that should notify.
    pub fn observe(
        &mut self,
        state: &str,
        detail: Option<&str>,
        enabled: bool,
        now: Instant,
    ) -> Option<String> {
        let reason = (state == "error").then(|| detail.unwrap_or("unknown problem").to_owned());
        let entered = reason.is_some() && reason != self.current;
        self.current = reason;
        let reason = self.current.as_deref()?;
        if !entered || !enabled || reason == crate::health::ErrorReason::NoModel.detail() {
            return None;
        }
        if self
            .sent
            .get(reason)
            .is_some_and(|at| now.duration_since(*at) < self.quiet_for)
        {
            return None;
        }
        self.sent.insert(reason.to_owned(), now);
        Some(format!(
            "utter has a problem: {reason}. See `utter status`."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifies_on_entering_error_once_per_reason_per_window() {
        let mut g = Gate::new(Duration::from_secs(600));
        let t = Instant::now();
        assert_eq!(g.observe("ready", None, true, t), None);
        let text = g
            .observe("error", Some("the model failed to load"), true, t)
            .expect("entry");
        assert!(text.contains("the model failed to load") && text.contains("utter status"));
        assert_eq!(
            g.observe("error", Some("the model failed to load"), true, t),
            None,
            "still in it"
        );
        assert_eq!(g.observe("ready", None, true, t), None);
        let later = t + Duration::from_secs(60);
        assert_eq!(
            g.observe("error", Some("the model failed to load"), true, later),
            None,
            "10 min"
        );
        assert!(
            g.observe("error", Some("config.toml line 2: bad"), true, later)
                .is_some(),
            "another reason"
        );
        let much_later = t + Duration::from_secs(601);
        g.observe("ready", None, true, much_later);
        assert!(
            g.observe("error", Some("the model failed to load"), true, much_later)
                .is_some()
        );
    }

    #[test]
    fn no_model_and_the_setting_off_stay_quiet() {
        let mut g = Gate::new(Duration::from_secs(600));
        let t = Instant::now();
        assert_eq!(
            g.observe(
                "error",
                Some(crate::health::ErrorReason::NoModel.detail()),
                true,
                t
            ),
            None
        );
        g.observe("ready", None, true, t);
        assert_eq!(g.observe("error", Some("crashed"), false, t), None);
    }
}
