//! `utter config get <key> | set <key> <value> | list [--json]`: the settings file,
//! edited one setting at a time through the same lock, safe read and rename as `utter
//! models use`. The running utter picks changes up within 2 s.

use utter_core::config::{self, Config, SETTINGS};
use utter_core::models::Entry;
use utter_core::paths::UtterHome;

use crate::cmd::{CmdError, Out};

/// The lowest `memory_limit_mb` the command sets.
const MIN_LIMIT_MB: u32 = 1024;

fn setting(key: &str) -> Result<&'static config::Setting, CmdError> {
    config::setting(key).ok_or_else(|| {
        let keys: Vec<&str> = SETTINGS.iter().map(|s| s.key).collect();
        CmdError(format!(
            "no setting called '{key}'; the settings are: {}",
            keys.join(", ")
        ))
    })
}

/// The settings now in force (defaults for what the file leaves out).
pub fn current(home: &UtterHome) -> Result<Config, CmdError> {
    let path = home.config_file();
    let text = config::read_settings_text(&path)
        .map_err(|e| CmdError(format!("{}: {e}", path.display())))?;
    config::parse_config(&text).map_err(|e| {
        CmdError(format!(
            "{}; fix {} by hand (until then utter refuses transcriptions)",
            e.detail(),
            path.display()
        ))
    })
}

/// `utter config get <key>`.
pub fn get(home: &UtterHome, key: &str, io: &mut Out<'_>) -> Result<(), CmdError> {
    let s = setting(key)?;
    match current(home)?.value_of(s.key) {
        Some(v) => writeln!(io.out, "{v}")?,
        None => writeln!(io.err, "No model chosen; see `utter models list`.")?,
    }
    Ok(())
}

/// `utter config list [--json]`.
pub fn list(home: &UtterHome, io: &mut Out<'_>, json: bool) -> Result<(), CmdError> {
    let c = current(home)?;
    let defaults = Config::default();
    if json {
        let mut map = serde_json::Map::new();
        for s in SETTINGS {
            let v = match (s.kind, c.value_of(s.key)) {
                (_, None) => serde_json::Value::Null,
                (config::Kind::Bool, Some(v)) => serde_json::json!(v == "true"),
                (config::Kind::Number, Some(v)) => {
                    serde_json::json!(v.parse::<u64>().unwrap_or_default())
                }
                (_, Some(v)) => serde_json::json!(v),
            };
            map.insert(s.key.to_owned(), v);
        }
        writeln!(io.out, "{}", serde_json::json!({ "settings": map }))?;
        return Ok(());
    }
    for s in SETTINGS {
        let v = c.value_of(s.key);
        let note = if v == defaults.value_of(s.key) {
            "  (default)"
        } else {
            ""
        };
        writeln!(
            io.out,
            "{:<20} {}{note}",
            s.key,
            v.as_deref().unwrap_or("none")
        )?;
    }
    writeln!(io.out, "\nFile: {}", home.config_file().display())?;
    Ok(())
}

/// `utter config set <key> <value>`.
pub fn set(
    home: &UtterHome,
    list: &[Entry],
    key: &str,
    value: &str,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    let s = setting(key)?;
    if s.kind == config::Kind::Model {
        return Err(CmdError(format!(
            "the model is chosen with `utter models use {value}`, which checks the model is downloaded and verified"
        )));
    }
    let text = config::value_text(s, value).map_err(CmdError)?;
    // The limit ends the worker at once, even mid-job. On top of the model, a long
    // recording needs about 450 MB: the worker's own peak (about 250 MB) plus the graphics
    // memory of a 30-second piece and live words (about 160 MB), measured 2026-12-21.
    // The floor keeps room above that.
    if s.key == "memory_limit_mb" && text.parse::<u32>().is_ok_and(|mb| mb < MIN_LIMIT_MB) {
        return Err(CmdError(format!(
            "memory_limit_mb must be at least {MIN_LIMIT_MB} here: utter ends the worker above it, even in the middle of a recording, and a long recording needs about 450 MB on top of the model. To go lower anyway, edit {} by hand",
            home.config_file().display()
        )));
    }
    home.ensure()?;
    let path = home.config_file();
    let before = current(home).ok();
    config::set_setting(&path, s.key, &text).map_err(|e| match e {
        config::SetError::Invalid(problem) => CmdError(format!(
            "{} has a problem already: {}; fix it by hand first",
            path.display(),
            problem.detail()
        )),
        other => CmdError(other.to_string()),
    })?;
    writeln!(
        io.out,
        "{} = {}. The running utter applies it within 2 seconds.",
        s.key,
        value.trim()
    )?;
    if s.key == "keep_recordings"
        && let (Some(before), Ok(new)) = (&before, text.parse::<u8>())
        && new < before.keep_recordings
    {
        writeln!(
            io.err,
            "Note: utter now deletes kept recordings beyond the newest {new}."
        )?;
    }
    if s.key == "dictation_live" && text == "\"paste\"" {
        writeln!(io.err, "Note: {}", config::DictationLive::PASTE_WARNING)?;
    }
    if s.key == "idle_unload_minutes" && text == "0" {
        let model = current(home)
            .ok()
            .and_then(|c| c.model)
            .and_then(|id| list.iter().find(|e| e.id == id.as_str()));
        let memory = match model {
            Some(e) => format!("about {} MB for {}", e.memory_mb, e.id),
            None => "the model's memory".to_owned(),
        };
        writeln!(
            io.err,
            "Note: with 0 the model is never unloaded, so it keeps {memory} until utter stops. On an 8 GB Mac a few minutes is usually better."
        )?;
    }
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

    fn run(
        f: impl FnOnce(&mut Out<'_>) -> Result<(), CmdError>,
    ) -> (String, String, Result<(), CmdError>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = f(&mut Out {
            out: &mut out,
            err: &mut err,
        });
        (
            String::from_utf8(out).expect("utf8"),
            String::from_utf8(err).expect("utf8"),
            r,
        )
    }

    #[test]
    fn pasting_live_words_warns_about_accuracy() {
        let (_d, home) = home();
        let (out, err, r) = run(|io| set(&home, &[], "dictation_live", "paste", io));
        r.expect("set");
        assert!(out.contains("dictation_live = paste"), "{out}");
        assert!(err.contains("1.8% of words"), "{err}");
        let (_, err, _) = run(|io| set(&home, &[], "dictation_live", "preview", io));
        assert_eq!(err, "");
    }

    #[test]
    fn set_then_get_and_list() {
        let (_d, home) = home();
        std::fs::write(home.config_file(), "# mine\nkeep_recordings = 5\n").expect("write");
        let (out, _, r) = run(|io| set(&home, &[], "trim_silence", "false", io));
        r.expect("set");
        assert!(out.contains("trim_silence = false"), "{out}");
        let (out, _, _) = run(|io| get(&home, "trim_silence", io));
        assert_eq!(out, "false\n");
        let text = std::fs::read_to_string(home.config_file()).expect("read");
        assert!(
            text.contains("# mine") && text.contains("keep_recordings = 5"),
            "{text}"
        );
        let (out, _, _) = run(|io| list(&home, io, false));
        assert!(out.contains("keep_recordings      5\n"), "{out}");
        assert!(out.contains("idle_unload_minutes  5  (default)"), "{out}");
        assert!(
            out.contains("model                none  (default)"),
            "{out}"
        );
        let (out, _, _) = run(|io| list(&home, io, true));
        let v: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["settings"]["trim_silence"], false);
        assert_eq!(v["settings"]["keep_recordings"], 5);
        assert_eq!(v["settings"]["log_level"], "info");
        assert!(v["settings"]["model"].is_null());
    }

    #[test]
    fn bad_keys_and_values_are_explained() {
        let (_d, home) = home();
        let (_, _, r) = run(|io| set(&home, &[], "keep", "1", io));
        assert!(r.is_err_and(|e| e.0.contains("the settings are: model, idle_unload_minutes")));
        let (_, _, r) = run(|io| set(&home, &[], "keep_recordings", "11", io));
        assert!(r.is_err_and(|e| e.0.contains("0 to 10")));
        let (_, _, r) = run(|io| set(&home, &[], "trim_silence", "yes", io));
        assert!(r.is_err_and(|e| e.0.contains("true or false")));
        let (_, _, r) = run(|io| set(&home, &[], "model", "x", io));
        assert!(r.is_err_and(|e| e.0.contains("utter models use x")));
        assert!(!home.config_file().exists(), "nothing written");
    }

    #[test]
    fn a_memory_limit_that_could_end_jobs_is_refused() {
        let (_d, home) = home();
        let (_, _, r) = run(|io| set(&home, &[], "memory_limit_mb", "150", io));
        assert!(r.is_err_and(|e| e.0.contains("at least 1024")));
        assert!(!home.config_file().exists());
        run(|io| set(&home, &[], "memory_limit_mb", "1024", io))
            .2
            .expect("floor itself");
    }

    #[test]
    fn a_new_value_that_breaks_a_rule_names_the_rule_not_the_file() {
        let (_d, home) = home();
        let (_, _, r) = run(|io| set(&home, &[], "memory_target_mb", "2000", io));
        let e = r.expect_err("pair rule");
        assert!(
            e.0.contains("memory_limit_mb") && !e.0.contains("by hand"),
            "{}",
            e.0
        );
    }

    #[test]
    fn lowering_keep_recordings_says_older_ones_go() {
        let (_d, home) = home();
        let (_, err, r) = run(|io| set(&home, &[], "keep_recordings", "1", io));
        r.expect("set");
        assert!(err.contains("deletes"), "{err}");
        let (_, err, _) = run(|io| set(&home, &[], "keep_recordings", "5", io));
        assert!(err.is_empty(), "{err}");
    }

    #[test]
    fn a_broken_file_is_not_rewritten() {
        let (_d, home) = home();
        std::fs::write(home.config_file(), "keep_recordings = \n").expect("write");
        let (_, _, r) = run(|io| set(&home, &[], "trim_silence", "false", io));
        assert!(r.is_err_and(|e| e.0.contains("by hand first")));
        assert_eq!(
            std::fs::read_to_string(home.config_file()).expect("read"),
            "keep_recordings = \n"
        );
    }

    #[test]
    fn idle_zero_warns_with_the_models_memory_however_written() {
        let (_d, home) = home();
        let list = utter_core::models::LIST;
        let id = list.iter().find(|e| e.memory_mb > 0).expect("a model").id;
        std::fs::write(home.config_file(), format!("model = \"{id}\"\n")).expect("write");
        let (_, err, r) = run(|io| set(&home, list, "idle_unload_minutes", "00", io));
        r.expect("set");
        assert!(err.contains("never unloaded") && err.contains(id), "{err}");
    }
}
