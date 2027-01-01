//! `utter models list | download | use | remove`.

use std::io::{BufRead, Write};

use utter_core::config::{load_config, set_model};
use utter_core::download::{self, Done, DownloadError, Step};
use utter_core::licences;
use utter_core::models::{self, Entry, Kind};
use utter_core::paths::UtterHome;

/// What a models command needs: the home, the model list, and where to talk.
pub struct Ctx<'a> {
    /// utter's home.
    pub home: &'a UtterHome,
    /// The model list (the built-in one, or a test list).
    pub list: &'a [Entry],
    /// Normal output.
    pub out: &'a mut dyn Write,
    /// Progress and questions.
    pub err: &'a mut dyn Write,
    /// Answers to questions.
    pub input: &'a mut dyn BufRead,
    /// Whether a person is at a terminal (input and progress both).
    pub interactive: bool,
    /// Download from this local base instead of the pinned URL (tests only; the CLI
    /// always passes `None`).
    pub base: Option<String>,
    /// This build's engine, checked against each model's tested engines.
    pub engine: &'a str,
    /// Colour or not (only `utter setup` uses it).
    pub look: crate::look::Look,
}

pub use crate::cmd::CmdError;

fn find<'a>(list: &'a [Entry], id: &str) -> Result<&'a Entry, CmdError> {
    list.iter().find(|e| e.id == id).ok_or_else(|| {
        CmdError(format!(
            "no model '{id}' in utter's list; run `utter models list`"
        ))
    })
}

fn speech<'a>(list: &'a [Entry], id: &str) -> Result<&'a Entry, CmdError> {
    let e = find(list, id)?;
    if e.kind != Kind::Speech {
        return Err(CmdError(format!("'{id}' is not a speech model")));
    }
    Ok(e)
}

/// The model chosen in `config.toml`; an error when the file cannot be read as
/// settings.
fn active(home: &UtterHome) -> Result<Option<String>, CmdError> {
    load_config(&home.config_file())
        .map(|c| c.model.map(|m| m.as_str().to_owned()))
        .map_err(|e| {
            CmdError(format!(
                "config.toml has a problem ({}); fix it first",
                e.detail()
            ))
        })
}

/// Refuses a model this build was not tested with.
fn compatible(engine: &str, e: &Entry) -> Result<(), CmdError> {
    if e.engines.contains(&engine) {
        Ok(())
    } else {
        Err(CmdError(format!(
            "'{}' needs another version of utter (it was not tested with {})",
            e.id, engine
        )))
    }
}

pub(crate) use utter_core::models::mb;

/// A listed model's state on this Mac.
struct State {
    downloaded: bool,
    verified: bool,
    active: bool,
    compatible: bool,
}

impl State {
    fn of(ctx: &Ctx<'_>, e: &Entry, active: Option<&str>) -> State {
        State {
            downloaded: ctx
                .home
                .models_dir()
                .join(e.file)
                .symlink_metadata()
                .is_ok(),
            verified: download::is_verified(ctx.home, e),
            active: active == Some(e.id),
            compatible: e.engines.contains(&ctx.engine),
        }
    }

    /// For the table, and (with `_` for spaces) for `--json`.
    fn status(&self) -> &'static str {
        match self {
            State {
                compatible: false, ..
            } => "needs another utter",
            State {
                verified: true,
                active: true,
                ..
            } => "active",
            State { verified: true, .. } => "ready",
            State {
                downloaded: true,
                active: true,
                ..
            } => "active, not verified",
            State {
                downloaded: true, ..
            } => "not verified",
            _ => "not downloaded",
        }
    }
}

/// `utter models list [--json]`.
pub fn list(ctx: &mut Ctx<'_>, json: bool) -> Result<(), CmdError> {
    // A broken settings file must not hide the list; nothing shows as active then.
    let active = active(ctx.home).ok().flatten();
    if json {
        let items: Vec<_> = ctx
            .list
            .iter()
            .map(|e| {
                let state = State::of(ctx, e, active.as_deref());
                serde_json::json!({
                    "id": e.id,
                    "name": e.name,
                    "kind": match e.kind { Kind::Speech => "speech", Kind::SilenceDetector => "silence_detector" },
                    "status": state.status().replace([' ', ','], "_").replace("__", "_"),
                    "downloaded": state.downloaded,
                    "verified": state.verified,
                    "active": state.active,
                    "compatible": state.compatible,
                    "size_bytes": e.size,
                    "memory_mb": (e.memory_mb > 0).then_some(e.memory_mb),
                    "licence": e.licence,
                    "licence_url": e.licence_url,
                    "languages": e.languages,
                    "hints": e.hints,
                    "live": e.live,
                    "accuracy_measured": e.kind == Kind::SilenceDetector || e.words_wrong_per_mille.is_some(),
                    "words_wrong_percent": e.words_wrong_per_mille.map(|p| f64::from(p) / 10.0),
                })
            })
            .collect();
        writeln!(ctx.out, "{}", serde_json::json!({ "models": items }))?;
        return Ok(());
    }
    writeln!(
        ctx.out,
        "{:<38} {:>8} {:>8}  {:<20} {:<26} NOTES",
        "MODEL", "SIZE", "MEMORY", "STATUS", "LICENCE"
    )?;
    for e in ctx.list {
        let mut notes = Vec::new();
        match e.kind {
            Kind::Speech => {
                notes.push(e.name.to_owned());
                notes.push(format!("languages {}", e.languages.join(",")));
                match e.words_wrong_per_mille {
                    Some(p) => notes.push(format!(
                        "{}.{}% of words wrong on the test clips",
                        p / 10,
                        p % 10
                    )),
                    None => notes.push("accuracy not measured yet".to_owned()),
                }
            }
            Kind::SilenceDetector => {
                let of: Vec<_> = (ctx.list.iter())
                    .filter(|m| m.silence == Some(e.id))
                    .map(|m| m.name)
                    .collect();
                notes.push(format!("silence trimming; comes with {}", of.join(", ")));
            }
        }
        let memory = if e.memory_mb > 0 {
            format!("{} MB", e.memory_mb)
        } else {
            "-".to_owned()
        };
        writeln!(
            ctx.out,
            "{:<38} {:>5} MB {:>8}  {:<20} {:<26} {}",
            e.id,
            mb(e.size),
            memory,
            State::of(ctx, e, active.as_deref()).status(),
            e.licence,
            notes.join("; ")
        )?;
    }
    Ok(())
}

/// What downloading the model `id` gets: the model, then the silence detector that works with
/// it.
pub fn files<'a>(list: &'a [Entry], engine: &str, id: &str) -> Result<Vec<&'a Entry>, CmdError> {
    let entry = find(list, id)?;
    compatible(engine, entry)?;
    let mut files = vec![entry];
    files.extend(models::silence_for(list, entry));
    Ok(files)
}

/// Those of `files` whose licence the user has not accepted yet.
pub fn pending<'a>(home: &UtterHome, files: &[&'a Entry]) -> Vec<&'a Entry> {
    let accepted = licences::load(&licences::path(home));
    files
        .iter()
        .filter(|e| !accepted.has(e.id))
        .copied()
        .collect()
}

/// Records that the user accepted the licences of `files`.
pub fn accept(home: &UtterHome, files: &[&Entry]) -> Result<(), CmdError> {
    let path = licences::path(home);
    let mut accepted = licences::load(&path);
    if files.iter().all(|e| accepted.has(e.id)) {
        return Ok(());
    }
    for e in files {
        accepted.add(e.id);
    }
    licences::save(&path, &accepted)?;
    Ok(())
}

/// Downloads one file (see [`Ctx::base`]) for as long as `go_on` says so.
pub fn fetch(
    home: &UtterHome,
    base: Option<&str>,
    e: &Entry,
    go_on: impl FnMut(Step) -> bool,
) -> Result<Done, DownloadError> {
    let url = match base {
        Some(base) => e.url().replacen("https://huggingface.co", base, 1),
        None => e.url(),
    };
    download::fetch_while(home, e, &url, go_on)
}

/// `utter models download <id> [--yes]`: the model and the silence detector. The model
/// must be named; without one, the error shows the default's full command.
pub fn download(ctx: &mut Ctx<'_>, id: Option<&str>, yes: bool) -> Result<(), CmdError> {
    let Some(id) = id else {
        let default = ctx
            .list
            .iter()
            .find(|e| e.kind == Kind::Speech)
            .map_or("<model>", |e| e.id);
        return Err(CmdError(format!(
            "name the model to download; for the default model:\n  utter models download {default}\n(all models: utter models list)"
        )));
    };
    let files = files(ctx.list, ctx.engine, id)?;
    let entry = files[0];
    ctx.home.ensure()?;
    accept_licences(ctx, &files, yes)?;
    for e in files {
        let done = fetch_one(ctx, e, e.id);
        if ctx.interactive {
            writeln!(ctx.err)?;
        }
        let done = done?;
        let what = match done {
            Done::AlreadyVerified => "already downloaded and verified",
            Done::Adopted => "found on disk, checksum matches; recorded (nothing downloaded)",
            Done::Downloaded => "downloaded and verified",
        };
        writeln!(ctx.out, "{}: {what}", e.id)?;
    }
    if entry.kind == Kind::Speech && active(ctx.home).ok().flatten().as_deref() != Some(entry.id) {
        writeln!(ctx.out, "To use it: utter models use {}", entry.id)?;
    }
    Ok(())
}

fn accept_licences(ctx: &mut Ctx<'_>, files: &[&Entry], yes: bool) -> Result<(), CmdError> {
    let pending = pending(ctx.home, files);
    if pending.is_empty() {
        return Ok(());
    }
    writeln!(
        ctx.err,
        "utter does not redistribute models; each comes under its own licence:"
    )?;
    for e in &pending {
        writeln!(ctx.err, "  {}: {} ({})", e.id, e.licence, e.licence_url)?;
    }
    if !yes {
        if !ctx.interactive {
            return Err(CmdError(
                "accept the licences above by running again with --yes".into(),
            ));
        }
        write!(ctx.err, "Accept and download? [y/N] ")?;
        ctx.err.flush()?;
        let mut answer = String::new();
        ctx.input.read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
            return Err(CmdError("not accepted; nothing downloaded".into()));
        }
    }
    accept(ctx.home, files)
}

/// Downloads one file. At a terminal it shows how far it is, as `label`, on one line that it
/// does not end.
pub fn fetch_one(ctx: &mut Ctx<'_>, e: &Entry, label: &str) -> Result<Done, CmdError> {
    let total = mb(e.size);
    let interactive = ctx.interactive;
    let err = &mut *ctx.err;
    let mut last = u64::MAX;
    let result = fetch(ctx.home, ctx.base.as_deref(), e, |step| {
        if !interactive {
            return true;
        }
        let (what, n) = match step {
            Step::Checking(n) => ("checking", n),
            Step::Receiving(n) => ("downloading", n),
            Step::Verifying(n) => ("verifying", n),
        };
        let now = mb(n);
        if now != last {
            last = now;
            let _ = write!(err, "\r{label}: {what} {now} of {total} MB   ");
            let _ = err.flush();
        }
        true
    });
    Ok(result?)
}

/// `utter models use <id>`.
pub fn use_model(ctx: &mut Ctx<'_>, id: &str) -> Result<(), CmdError> {
    activate(ctx, id)?;
    writeln!(
        ctx.out,
        "Active model: {id}. A running utter switches within a few seconds (after the \
         transcription in progress, if any). A model that is new to it is checked first: \
         dictation is off until then, usually for less than half a minute."
    )?;
    Ok(())
}

/// Whether `e` can be used: its checked file is here, and so is the silence detector's if the
/// model does not load without it.
pub(crate) fn is_ready(home: &UtterHome, list: &[Entry], e: &Entry) -> bool {
    let silence =
        || models::silence_for(list, e).is_some_and(|silence| download::is_verified(home, silence));
    download::is_verified(home, e) && (!e.needs_silence || silence())
}

/// Makes a downloaded model the active one.
pub fn activate(ctx: &Ctx<'_>, id: &str) -> Result<(), CmdError> {
    let e = speech(ctx.list, id)?;
    compatible(ctx.engine, e)?;
    // Nothing removes or replaces the file between this check and the switch.
    let _hold = download::hold(ctx.home)?;
    if !is_ready(ctx.home, ctx.list, e) {
        return Err(CmdError(format!(
            "'{id}' is not downloaded (or changed since); run `utter models download {id}`"
        )));
    }
    set_model(&ctx.home.config_file(), &e.model_id())?;
    Ok(())
}

/// `utter models remove <id>`.
pub fn remove(ctx: &mut Ctx<'_>, id: &str) -> Result<(), CmdError> {
    let e = find(ctx.list, id)?;
    if active(ctx.home)?.as_deref() == Some(e.id) {
        return Err(CmdError(format!(
            "'{id}' is the active model; switch first with `utter models use <other>`"
        )));
    }
    let chosen = active(ctx.home)?.and_then(|id| ctx.list.iter().find(|m| m.id == id));
    let its_user = chosen.filter(|m| m.silence == Some(e.id));
    if let Some(chosen) = its_user.filter(|m| m.needs_silence) {
        return Err(CmdError(format!(
            "'{}', the active model, needs '{id}'; switch first with `utter models use <other>`",
            chosen.id
        )));
    }
    if !download::remove(ctx.home, e)? {
        writeln!(ctx.out, "{id}: was not downloaded")?;
        return Ok(());
    }
    writeln!(ctx.out, "{id}: removed")?;
    if its_user.is_some() {
        writeln!(
            ctx.out,
            "Recordings are no longer trimmed until it is downloaded again."
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use utter_core::models::{Entry, Kind};

    pub(crate) const SPEECH: &[u8] = b"a pretend speech model";
    pub(crate) const VAD: &[u8] = b"a pretend silence detector";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    pub(crate) fn sha(bytes: &[u8]) -> &'static str {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("b");
        std::fs::write(&p, bytes).expect("write");
        let r = utter_core::verified::hash_file(&p, |_| {}).expect("hash");
        Box::leak(r.sha256.into_boxed_str())
    }

    pub(crate) fn test_list() -> Vec<Entry> {
        let base = Entry {
            id: "m-small",
            kind: Kind::Speech,
            name: "Small",
            about: "The small one.",
            file: "m-small.gguf",
            repo: "r/m",
            commit: COMMIT,
            path: "speech",
            size: SPEECH.len() as u64,
            sha256: sha(SPEECH),
            licence: "Model Licence",
            licence_url: "https://example.com/l",
            languages: &["en"],
            hints: false,
            live: false,
            silence: Some("vad"),
            needs_silence: false,
            on_cpu: false,
            in_setup: true,
            memory_mb: 9,
            graphics_mb: 0,
            engines: &["e"],
            words_wrong_per_mille: None,
        };
        vec![
            base,
            Entry {
                id: "m-other",
                name: "Other",
                about: "The other one.",
                in_setup: false,
                file: "m-other.gguf",
                words_wrong_per_mille: Some(14),
                ..base
            },
            Entry {
                id: "vad",
                kind: Kind::SilenceDetector,
                silence: None,
                file: "vad.bin",
                path: "vad",
                size: VAD.len() as u64,
                sha256: sha(VAD),
                licence: "MIT",
                ..base
            },
        ]
    }

    pub(crate) fn server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body: &[u8] = if req.contains("/vad ") { VAD } else { SPEECH };
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(body);
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    struct Run {
        out: String,
        err: String,
        result: Result<(), CmdError>,
    }

    fn run(
        home: &UtterHome,
        list: &[Entry],
        answer: &str,
        interactive: bool,
        base: &str,
        f: impl FnOnce(&mut Ctx<'_>) -> Result<(), CmdError>,
    ) -> Run {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut input = std::io::Cursor::new(answer.as_bytes().to_vec());
        let result = {
            let mut ctx = Ctx {
                home,
                list,
                out: &mut out,
                err: &mut err,
                input: &mut input,
                interactive,
                base: Some(base.to_owned()),
                engine: "e",
                look: crate::look::Look::PLAIN,
            };
            f(&mut ctx)
        };
        Run {
            out: String::from_utf8(out).expect("utf8"),
            err: String::from_utf8(err).expect("utf8"),
            result,
        }
    }

    fn home() -> (tempfile::TempDir, UtterHome) {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        (dir, home)
    }

    #[test]
    fn download_asks_for_the_licences_once_then_use_and_list() {
        let base = server();
        let (_d, home) = home();
        let list = test_list();
        let r = run(&home, &list, "n\n", true, &base, |c| {
            download(c, Some("m-small"), false)
        });
        assert!(r.result.is_err(), "declined");
        assert!(
            r.err.contains("Model Licence (https://example.com/l)"),
            "{}",
            r.err
        );
        assert!(
            r.err.contains("vad: MIT"),
            "the silence detector in the same prompt"
        );
        assert!(!home.models_dir().join("m-small.gguf").exists());

        let r = run(&home, &list, "", false, &base, |c| {
            download(c, Some("m-small"), false)
        });
        assert!(
            r.result.as_ref().is_err_and(|e| e.0.contains("--yes")),
            "no terminal: needs --yes"
        );

        let r = run(&home, &list, "y\n", true, &base, |c| {
            download(c, Some("m-small"), false)
        });
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert!(
            r.out.contains("m-small: downloaded and verified"),
            "{}",
            r.out
        );
        assert!(r.out.contains("vad: downloaded and verified"), "{}", r.out);
        assert!(r.out.contains("utter models use m-small"));

        let r = run(&home, &list, "", false, &base, |c| {
            download(c, Some("m-small"), false)
        });
        assert!(r.result.is_ok(), "accepted once: no question now");
        assert!(
            r.out.contains("already downloaded and verified"),
            "{}",
            r.out
        );

        let r = run(&home, &list, "", false, &base, |c| use_model(c, "m-small"));
        assert!(r.result.is_ok(), "{:?}", r.result);
        let config = utter_core::config::load_config(&home.config_file()).expect("config");
        assert_eq!(
            config.model.map(|m| m.as_str().to_owned()).as_deref(),
            Some("m-small")
        );

        let r = run(&home, &list, "", false, &base, list_cmd);
        assert!(
            r.out
                .lines()
                .any(|l| l.starts_with("m-small") && l.contains("active")),
            "{}",
            r.out
        );
        assert!(
            r.out
                .lines()
                .any(|l| l.starts_with("m-other") && l.contains("not downloaded"))
        );
        assert!(r.out.contains("accuracy not measured yet"));
        assert!(
            r.out
                .lines()
                .any(|l| l.starts_with("m-other")
                    && l.contains("1.4% of words wrong on the test clips")),
            "{}",
            r.out
        );

        let r = run(&home, &list, "", false, &base, |c| super::list(c, true));
        let v: serde_json::Value = serde_json::from_str(&r.out).expect("json");
        let first = &v["models"][0];
        let mut keys: Vec<&str> = first
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "accuracy_measured",
                "active",
                "compatible",
                "downloaded",
                "hints",
                "id",
                "kind",
                "languages",
                "licence",
                "licence_url",
                "live",
                "memory_mb",
                "name",
                "size_bytes",
                "status",
                "verified",
                "words_wrong_percent"
            ]
        );
        assert_eq!(first["status"], "active");
        assert_eq!(first["words_wrong_percent"], serde_json::Value::Null);
        assert_eq!(v["models"][1]["words_wrong_percent"], 1.4);
        assert_eq!(v["models"][1]["accuracy_measured"], true);
        // The silence detector has no word accuracy; it was checked when listed (unchanged
        // from before the share of words wrong was added).
        assert_eq!(v["models"][2]["accuracy_measured"], true);
        assert_eq!(
            v["models"][2]["words_wrong_percent"],
            serde_json::Value::Null
        );
        assert_eq!(first["verified"], true);
        assert_eq!(v["models"][1]["status"], "not_downloaded");
    }

    fn list_cmd(c: &mut Ctx<'_>) -> Result<(), CmdError> {
        super::list(c, false)
    }

    #[test]
    fn use_needs_a_verified_speech_model() {
        let base = server();
        let (_d, home) = home();
        home.ensure().expect("home");
        let list = test_list();
        std::fs::write(home.models_dir().join("m-small.gguf"), b"not it").expect("place");
        let r = run(&home, &list, "", false, &base, |c| use_model(c, "m-small"));
        assert!(
            r.result
                .is_err_and(|e| e.0.contains("utter models download m-small"))
        );
        let r = run(&home, &list, "", false, &base, |c| use_model(c, "vad"));
        assert!(r.result.is_err_and(|e| e.0.contains("not a speech model")));
        let r = run(&home, &list, "", false, &base, |c| use_model(c, "nope"));
        assert!(r.result.is_err_and(|e| e.0.contains("utter models list")));
    }

    #[test]
    fn the_active_model_cannot_be_removed() {
        let base = server();
        let (_d, home) = home();
        let list = test_list();
        let r = run(&home, &list, "", false, &base, |c| {
            download(c, Some("m-small"), true)
        });
        assert!(r.result.is_ok(), "{:?}", r.result);
        run(&home, &list, "", false, &base, |c| use_model(c, "m-small"))
            .result
            .expect("use");
        let r = run(&home, &list, "", false, &base, |c| remove(c, "m-small"));
        assert!(r.result.is_err_and(|e| e.0.contains("active model")));
        let r = run(&home, &list, "", false, &base, |c| remove(c, "vad"));
        assert!(r.result.is_ok());
        assert!(r.out.contains("no longer trimmed"));
        assert!(!home.models_dir().join("vad.bin").exists());
    }

    /// The test list with models that do not load without their silence detector.
    pub(crate) fn needy_list() -> Vec<Entry> {
        let mut list = test_list();
        for e in list.iter_mut().filter(|e| e.kind == Kind::Speech) {
            e.needs_silence = true;
        }
        list
    }

    #[test]
    fn a_model_that_needs_its_silence_detector_is_never_active_without_it() {
        let base = server();
        let (_d, home) = home();
        let list = needy_list();
        run(&home, &list, "", false, &base, |c| {
            download(c, Some("m-small"), true)
        })
        .result
        .expect("download");
        let r = run(&home, &list, "", false, &base, |c| remove(c, "vad"));
        assert!(r.result.is_ok(), "no model is active");
        let r = run(&home, &list, "", false, &base, |c| use_model(c, "m-small"));
        assert!(
            r.result
                .is_err_and(|e| e.0.contains("utter models download m-small"))
        );
        run(&home, &list, "", false, &base, |c| {
            download(c, Some("m-small"), true)
        })
        .result
        .expect("download again");
        run(&home, &list, "", false, &base, |c| use_model(c, "m-small"))
            .result
            .expect("use");
        let r = run(&home, &list, "", false, &base, |c| remove(c, "vad"));
        assert!(r.result.is_err_and(|e| e.0.contains("needs 'vad'")));
        assert!(home.models_dir().join("vad.bin").exists());
    }

    #[test]
    fn remove_refuses_while_the_settings_cannot_be_read() {
        let base = server();
        let (_d, home) = home();
        let list = test_list();
        run(&home, &list, "", false, &base, |c| {
            download(c, Some("m-small"), true)
        })
        .result
        .expect("download");
        run(&home, &list, "", false, &base, |c| use_model(c, "m-small"))
            .result
            .expect("use");
        let config = home.config_file();
        let text = std::fs::read_to_string(&config).expect("config");
        std::fs::write(&config, format!("{text}not a setting\n")).expect("break");
        let r = run(&home, &list, "", false, &base, |c| remove(c, "m-small"));
        assert!(r.result.is_err_and(|e| e.0.contains("config.toml")));
        assert!(home.models_dir().join("m-small.gguf").exists());
    }

    #[test]
    fn a_model_for_another_engine_is_shown_and_refused() {
        let base = server();
        let (_d, home) = home();
        let mut list = test_list();
        list[1].engines = &["a later engine"];
        let r = run(&home, &list, "", false, &base, |c| {
            download(c, Some("m-other"), true)
        });
        assert!(
            r.result
                .is_err_and(|e| e.0.contains("another version of utter"))
        );
        let r = run(&home, &list, "", false, &base, |c| use_model(c, "m-other"));
        assert!(
            r.result
                .is_err_and(|e| e.0.contains("another version of utter"))
        );
        let r = run(&home, &list, "", false, &base, list_cmd);
        assert!(
            r.out
                .lines()
                .any(|l| l.starts_with("m-other") && l.contains("needs another utter")),
            "{}",
            r.out
        );
    }

    #[test]
    fn download_needs_a_model_name_and_shows_the_default() {
        let base = server();
        let (_d, home) = home();
        let list = test_list();
        let r = run(&home, &list, "", false, &base, |c| download(c, None, true));
        assert!(
            r.result
                .is_err_and(|e| e.0.contains("utter models download m-small")),
            "the error names the default with its full command"
        );
        assert!(!home.models_dir().join("m-small.gguf").exists());
    }

    #[test]
    fn removing_a_model_never_downloaded_says_so() {
        let base = server();
        let (_d, home) = home();
        home.ensure().expect("home");
        let list = test_list();
        let r = run(&home, &list, "", false, &base, |c| remove(c, "m-other"));
        assert!(r.result.is_ok(), "{:?}", r.result);
        assert!(r.out.contains("was not downloaded"), "{}", r.out);
    }
}
