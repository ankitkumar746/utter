//! The golden accuracy run (`just golden`). See `docs/development.md`.
//!
//! ```text
//! golden [--compare] [--accept]      run every clip with the default model
//! golden --model <id>                the same with another model; it has no baseline
//! golden add <name> <file> [--text-file <file>]   add one of your recordings
//! golden serve                       a temporary utter for trying a client; Enter stops it
//! ```
//!
//! Public clips live in `tests/golden/public/`; your recordings in a private folder
//! (`~/Library/Application Support/utter/golden/`, or `UTTER_GOLDEN_DIR`). Nothing this
//! program prints contains the text of a private clip or what utter wrote for it.

mod audio;
mod daemon;
mod score;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

use daemon::Daemon;
use score::{Baseline, Clip, Outcome, Set, Verdict};
use utter_core::models;
use utter_core::wer::{Reference, contains_term};

/// Recordings outside these lengths are refused by `add` (utter takes at most 5 minutes).
const MIN_SECS: f64 = 0.5;
const MAX_SECS: f64 = 290.0;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("add") => add(&args[1..]),
        Some("serve") => serve(),
        _ => run(
            args.iter().any(|a| a == "--compare"),
            args.iter().any(|a| a == "--accept"),
            args.iter()
                .position(|a| a == "--model")
                .and_then(|i| args.get(i + 1))
                .map(String::as_str),
        ),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("golden: {e}");
            ExitCode::FAILURE
        }
    }
}

fn repo() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::canonicalize(&p).unwrap_or(p)
}

fn private_dir() -> PathBuf {
    std::env::var_os("UTTER_GOLDEN_DIR").map_or_else(
        || {
            PathBuf::from(std::env::var_os("HOME").expect("HOME"))
                .join("Library/Application Support/utter/golden")
        },
        PathBuf::from,
    )
}

/// The private folder must be a real folder (not a link), yours, closed to others, and
/// outside `repo`.
fn check_private(dir: &Path, repo: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!(
            "{} is not a folder (a link is refused)",
            dir.display()
        ));
    }
    if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{} must be yours and closed to others (`chmod 700`)",
            dir.display()
        ));
    }
    if let (Ok(real), Ok(repo)) = (std::fs::canonicalize(dir), std::fs::canonicalize(repo))
        && real.starts_with(&repo)
    {
        return Err("the private folder must not be inside the repo".into());
    }
    Ok(())
}

/// Reads a private file, refusing a link at its path.
fn read_private(path: &Path) -> Result<Vec<u8>, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let meta = std::fs::symlink_metadata(path).map_err(|_| format!("{name} is missing"))?;
    if !meta.is_file() {
        return Err(format!("{name} is not a plain file (a link is refused)"));
    }
    std::fs::read(path).map_err(|e| format!("{name}: {e}"))
}

/// Writes a file only you can read: a temporary file first, then renamed into place, so
/// a failure leaves the old file. A link at the path is replaced, never followed.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let written = f
        .set_permissions(std::fs::Permissions::from_mode(0o600))
        .and_then(|()| f.write_all(bytes))
        .and_then(|()| f.sync_all())
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// Writes a repo file through a temporary file and a rename.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[derive(serde::Deserialize)]
struct Manifest {
    clip: Vec<ManifestClip>,
}

#[derive(serde::Deserialize)]
struct ManifestClip {
    name: String,
    text: String,
    #[serde(default)]
    terms: Vec<String>,
}

fn clip(
    name: &str,
    set: Set,
    audio: Vec<u8>,
    text: &str,
    terms: Vec<String>,
) -> Result<Clip, String> {
    let reference = Reference::parse(text).map_err(|e| match set {
        Set::Public => format!("{name}: {e}"),
        Set::Private => format!("{name}: the reference text has unbalanced {{ }} or |"),
    })?;
    Ok(Clip {
        name: name.to_owned(),
        set,
        audio,
        reference,
        ref_hash: score::sha256_hex(text.as_bytes()),
        terms,
        expect_no_speech: false,
    })
}

/// Public WAV files that are not committed, and committed ones the manifest does not
/// name: either means the public set on disk is not the one in git.
fn untracked_public(manifest: &[String], on_disk: &[String], tracked: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    for name in manifest {
        if !tracked.contains(name) {
            problems.push(format!("{name}.wav is not committed"));
        }
    }
    for name in on_disk {
        if !manifest.contains(name) {
            problems.push(format!("{name}.wav is not in clips.toml"));
        }
    }
    problems
}

fn wav_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_suffix(".wav")
                .map(str::to_owned)
        })
        .collect();
    names.sort();
    names
}

fn public_clips() -> Result<Vec<Clip>, String> {
    let dir = repo().join("tests/golden/public");
    let text = std::fs::read_to_string(dir.join("clips.toml")).map_err(|e| e.to_string())?;
    let manifest: Manifest = toml::from_str(&text).map_err(|e| format!("clips.toml: {e}"))?;
    let listed: Vec<String> = manifest.clip.iter().map(|c| c.name.clone()).collect();
    let git = Command::new("git")
        .arg("-C")
        .arg(repo())
        .args(["ls-files", "tests/golden/public"])
        .output()
        .map_err(|e| format!("git: {e}"))?;
    let tracked: Vec<String> = String::from_utf8_lossy(&git.stdout)
        .lines()
        .filter_map(|l| {
            l.rsplit('/')
                .next()?
                .strip_suffix(".wav")
                .map(str::to_owned)
        })
        .collect();
    let problems = untracked_public(&listed, &wav_names(&dir), &tracked);
    if !problems.is_empty() {
        return Err(format!(
            "the public clips differ from git: {}",
            problems.join("; ")
        ));
    }
    let mut out = Vec::new();
    for m in &manifest.clip {
        let audio = std::fs::read(dir.join(format!("{}.wav", m.name)))
            .map_err(|e| format!("{}.wav: {e}", m.name))?;
        out.push(clip(&m.name, Set::Public, audio, &m.text, m.terms.clone())?);
    }
    let noisy_source = manifest.clip.first().ok_or("clips.toml is empty")?;
    let speech = utter_core::wav::parse_wav(&out[0].audio)
        .map_err(|e| format!("{}: {e}", noisy_source.name))?
        .samples;
    let mut silence = clip("gen-silence", Set::Public, audio::silence(), "", Vec::new())?;
    silence.expect_no_speech = true;
    out.push(silence);
    out.push(clip(
        "gen-white-noise",
        Set::Public,
        audio::white_noise(),
        "",
        Vec::new(),
    )?);
    out.push(clip(
        "gen-pink-noise",
        Set::Public,
        audio::pink_noise(),
        "",
        Vec::new(),
    )?);
    out.push(clip(
        "gen-speech-in-noise",
        Set::Public,
        audio::with_noise(&speech, 10.0),
        &noisy_source.text,
        Vec::new(),
    )?);
    Ok(out)
}

/// Your recordings: `<name>.wav` with its reference in `<name>.txt`; terms come from the
/// script.
fn private_clips(dir: &Path) -> Result<Vec<Clip>, String> {
    let script = std::fs::read_to_string(repo().join("tests/golden/script.md"))
        .map_err(|e| e.to_string())?;
    let script = score::parse_script(&script);
    let all = wav_names(dir);
    let (names, odd): (Vec<String>, Vec<String>) =
        all.into_iter().partition(|n| score::valid_name(n));
    if !odd.is_empty() {
        println!(
            "Skipped {} WAV file(s) in the private folder whose names are not clip names.",
            odd.len()
        );
    }
    let mut out = Vec::new();
    for name in names {
        let audio = read_private(&dir.join(format!("{name}.wav")))?;
        let text = read_private(&dir.join(format!("{name}.txt")))
            .map_err(|_| format!("{name}.txt is missing; run `just golden-add` again"))?;
        let text = String::from_utf8(text).map_err(|_| format!("{name}.txt is not UTF-8"))?;
        let terms = script
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.terms.clone())
            .unwrap_or_default();
        out.push(clip(&name, Set::Private, audio, text.trim(), terms)?);
    }
    Ok(out)
}

fn utter_program() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let p = exe
        .parent()
        .and_then(Path::parent)
        .map(|d| d.join("utter"))
        .ok_or("cannot find the utter program")?;
    if p.exists() {
        Ok(p)
    } else {
        Err(format!("{} is not built; run `just golden`", p.display()))
    }
}

/// Runs every clip through one daemon. A clip utter refuses is marked as not run and the
/// run goes on; the run stops if your own utter loads a model meanwhile.
fn run_clips(d: &Daemon, clips: &[&Clip], label: &str) -> Result<Vec<Outcome>, String> {
    let mut out = Vec::new();
    for (i, c) in clips.iter().enumerate() {
        if daemon::real_utter_holds_a_model() {
            return Err(format!(
                "stopped after {i} of {} clips ({label}): your utter loaded its model, and two \
                 may not fit in memory; run `utter cancel`, then try again",
                clips.len()
            ));
        }
        eprint!("\r{label}: {}/{} ", i + 1, clips.len());
        let audio_hash = score::sha256_hex(&c.audio);
        let reply = d.transcribe(&c.audio, &c.terms);
        let o = match reply {
            Ok(reply) => {
                let s = c.reference.score(&reply.text);
                Outcome {
                    name: c.name.clone(),
                    set: c.set,
                    words: s.words,
                    errors: s.errors,
                    terms: c.terms.len(),
                    terms_hit: c
                        .terms
                        .iter()
                        .filter(|t| contains_term(&reply.text, t))
                        .count(),
                    ms: reply.ms,
                    audio_ms: reply.audio_ms,
                    speech_ms: reply.speech_ms,
                    peak_mb: d.last_peak_mb(),
                    hints_used: reply.hints_used,
                    failed: None,
                    ref_hash: c.ref_hash.clone(),
                    audio_hash,
                    text: reply.text,
                }
            }
            Err(e) => Outcome {
                name: c.name.clone(),
                set: c.set,
                words: c.reference.len(),
                errors: 0,
                terms: c.terms.len(),
                terms_hit: 0,
                ms: 0,
                audio_ms: 0,
                speech_ms: None,
                peak_mb: None,
                hints_used: false,
                failed: Some(e),
                ref_hash: c.ref_hash.clone(),
                audio_hash,
                text: String::new(),
            },
        };
        out.push(o);
    }
    eprint!("\r{:40}\r", "");
    if d.kept_files() != 0 {
        return Err("utter kept recordings in the temporary home; nothing may be kept".into());
    }
    Ok(out)
}

fn load_baseline(path: &Path) -> Result<Baseline, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| {
            format!(
                "{}: {e} (fix it, or move it away to start a new baseline)",
                path.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Baseline::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Paths and the loaded baselines, read before the run so a broken file stops it early.
struct Baselines {
    public_path: PathBuf,
    private_path: PathBuf,
    public: Baseline,
    private: Baseline,
}

fn run(compare: bool, accept: bool, model: Option<&str>) -> Result<bool, String> {
    if model.is_some() && (compare || accept) {
        return Err("--model goes without --compare and --accept".into());
    }
    let started = Instant::now();
    let _only_run = daemon::run_lock(Path::new("/tmp"))?;
    daemon::sweep_stale(Path::new("/tmp"));
    if daemon::real_utter_holds_a_model() {
        return Err("your utter has its model loaded, and two may not fit in memory; run `utter cancel` (it unloads it), then try again".into());
    }
    let utter = utter_program()?;
    let mut clips = public_clips()?;
    let pdir = private_dir();
    let has_private = pdir.exists();
    if has_private {
        check_private(&pdir, &repo())?;
        clips.extend(private_clips(&pdir)?);
    } else {
        println!("No private recordings ({} does not exist).", pdir.display());
    }
    let base = Baselines {
        public_path: repo().join("tests/golden/baseline.json"),
        private_path: pdir.join("baseline.json"),
        public: load_baseline(&repo().join("tests/golden/baseline.json"))?,
        private: if has_private {
            load_baseline(&pdir.join("baseline.json"))?
        } else {
            Baseline::default()
        },
    };
    let model = model.unwrap_or(models::default_model().id);
    let all: Vec<&Clip> = clips.iter().collect();

    let d = Daemon::start(&utter, model, false)?;
    let outcomes = run_clips(&d, &all, model)?;
    let graphics = d.graphics_mb();
    drop(d);

    let (failed, better) = report(&clips, &outcomes, &base, model);
    if let Some(mb) = graphics {
        println!("Graphics memory in use besides: {mb} MB");
    }
    write_results(&outcomes, &pdir, model)?;
    if better > 0 {
        println!("\n{better} clip(s) improved: `just golden-accept` makes them the new baseline.");
    }

    if accept {
        if let Some(o) = outcomes.iter().find(|o| o.failed.is_some()) {
            return Err(format!(
                "{} did not run, so nothing was accepted; fix that first",
                o.name
            ));
        }
        write_baselines(&outcomes, &base, &pdir, model)?;
        println!("\nBaselines written.");
    }
    if compare {
        compare_runs(&utter, &clips, &outcomes, model)?;
    }

    let secs = started.elapsed().as_secs();
    if failed > 0 && !accept {
        println!("\n{failed} check(s) failed. Took {secs} s.");
        Ok(false)
    } else {
        println!("\nDone. Took {secs} s.");
        Ok(true)
    }
}

/// Prints each set's table and totals. Returns (failed checks, improved clips).
fn report(clips: &[Clip], outcomes: &[Outcome], base: &Baselines, model: &str) -> (usize, usize) {
    let (mut failed, mut better) = (0, 0);
    for set in [Set::Public, Set::Private] {
        let rows: Vec<(&Clip, &Outcome)> = clips
            .iter()
            .zip(outcomes)
            .filter(|(c, _)| c.set == set)
            .collect();
        let b = if set == Set::Public {
            &base.public
        } else {
            &base.private
        };
        // A baseline made with another model counts as none.
        let same_model = b.model == model;
        if !rows.is_empty() {
            println!(
                "\n{} clips, model {model}",
                if set == Set::Public { "Public" } else { "Your" }
            );
            println!("{}", score::header());
            for (c, o) in &rows {
                let entry = b.clips.get(&o.name).filter(|_| same_model);
                let v = score::judge(c, o, entry);
                failed += usize::from(v.fails());
                better += usize::from(v == Verdict::Better);
                println!("{}", score::row(o, entry, &v));
                if let Some(why) = &o.failed {
                    println!("    not run: {why}");
                }
            }
            let os: Vec<&Outcome> = rows.iter().map(|(_, o)| *o).collect();
            println!("{}", score::totals(&os));
            if same_model && let Some((before, now, words)) = score::drift(&os, b) {
                println!(
                    "FAIL the set got worse overall: {before} -> {now} wrong of {words} words (more than 1 point)"
                );
                failed += 1;
            }
        }
        // A baseline clip that no longer runs is a hole.
        if same_model {
            for name in b.clips.keys() {
                if !rows.iter().any(|(_, o)| &o.name == name) {
                    println!("FAIL {name}: in the baseline but not run (removed? accept again)");
                    failed += 1;
                }
            }
        }
    }
    (failed, better)
}

fn write_results(outcomes: &[Outcome], pdir: &Path, model: &str) -> Result<(), String> {
    let public: Vec<&Outcome> = outcomes.iter().filter(|o| o.set == Set::Public).collect();
    let dir = repo().join("target/golden");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{model}.json"));
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&public).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let private: Vec<&Outcome> = outcomes.iter().filter(|o| o.set == Set::Private).collect();
    if !private.is_empty() {
        check_private(pdir, &repo())?;
        write_private(
            &pdir.join(format!("results-{model}.json")),
            &serde_json::to_vec_pretty(&private).map_err(|e| e.to_string())?,
        )?;
    }
    println!(
        "\nWhat utter wrote: {} (public){}.",
        path.display(),
        if private.is_empty() {
            ""
        } else {
            "; yours is in the private folder"
        }
    );
    Ok(())
}

fn write_baselines(
    outcomes: &[Outcome],
    base: &Baselines,
    pdir: &Path,
    model: &str,
) -> Result<(), String> {
    let build = utter_core::BUILD_ID.to_owned();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for (set, old, path) in [
        (Set::Public, &base.public, &base.public_path),
        (Set::Private, &base.private, &base.private_path),
    ] {
        let clips: BTreeMap<String, Outcome> = outcomes
            .iter()
            .filter(|o| o.set == set)
            .map(|o| (o.name.clone(), o.without_text()))
            .collect();
        if clips.is_empty() {
            continue;
        }
        println!(
            "\nBaseline changes ({}):",
            if set == Set::Public {
                "public"
            } else {
                "yours"
            }
        );
        for (name, o) in &clips {
            match old.clips.get(name).filter(|_| old.model == model) {
                Some(b) if b.errors == o.errors && b.ref_hash == o.ref_hash => {}
                Some(b) => println!("  {name}: {} -> {} wrong", b.errors, o.errors),
                None => println!("  {name}: new, {} wrong of {}", o.errors, o.words),
            }
        }
        let new = Baseline {
            model: model.to_owned(),
            utter_build: build.clone(),
            clips,
        };
        let json = serde_json::to_vec_pretty(&new).map_err(|e| e.to_string())?;
        if set == Set::Private {
            check_private(pdir, &repo())?;
            if let Ok(previous) = std::fs::read(path) {
                write_private(&pdir.join(format!("baseline-{stamp}.json")), &previous)?;
            }
            write_private(path, &json)?;
        } else {
            // The public baseline's history is in git.
            write_atomic(path, &json)?;
        }
    }
    Ok(())
}

/// The smaller model, and hints on, against the default run.
fn compare_runs(
    utter: &Path,
    clips: &[Clip],
    default: &[Outcome],
    model: &str,
) -> Result<(), String> {
    let all: Vec<&Clip> = clips.iter().collect();
    let mut rows: Vec<(String, Vec<Outcome>)> =
        vec![(format!("{model}, hints off"), default.to_vec())];
    let small = "parakeet-unified-en-0.6b-Q4_K_M";
    let small_file = daemon::real_home()
        .join("models")
        .join(models::find(small).map_or("", |e| e.file));
    if small_file.exists() {
        let d = Daemon::start(utter, small, false)?;
        rows.push((format!("{small}, hints off"), run_clips(&d, &all, small)?));
    } else {
        println!(
            "\n{small} is not downloaded, so it is not compared (`utter models download {small}`)."
        );
    }
    let with_terms: Vec<&Clip> = clips.iter().filter(|c| !c.terms.is_empty()).collect();
    if with_terms.is_empty() {
        println!("No clip lists terms, so hints are not compared.");
    } else {
        let d = Daemon::start(utter, model, true)?;
        let on = run_clips(&d, &with_terms, "hints on")?;
        // A clip with no speech in it has nothing to apply hints to.
        if let Some(o) = on
            .iter()
            .find(|o| o.failed.is_none() && !o.hints_used && o.speech_ms != Some(0))
        {
            println!(
                "Note: {}: hints were on but utter did not use them.",
                o.name
            );
        }
        rows.push((format!("{model}, hints on"), on));
    }
    println!("\nComparison (the hints row covers only clips with terms):");
    let terms_names: Vec<&str> = with_terms.iter().map(|c| c.name.as_str()).collect();
    for (label, os) in &rows {
        for set in [Set::Public, Set::Private] {
            let picked: Vec<&Outcome> = os.iter().filter(|o| o.set == set).collect();
            if !picked.is_empty() {
                let set_name = if set == Set::Public {
                    "public"
                } else {
                    "yours"
                };
                println!("  {label:<48} {set_name:<7} {}", score::totals(&picked));
            }
        }
        if !label.ends_with("hints on") {
            let picked: Vec<&Outcome> = os
                .iter()
                .filter(|o| terms_names.contains(&o.name.as_str()))
                .collect();
            if !picked.is_empty() {
                println!("  {label:<48} {:<7} {}", "terms", score::totals(&picked));
            }
        }
    }
    Ok(())
}

/// `golden serve`: a utter of its own in a temporary home, with the client `golden`, until
/// Enter (or end of input). For trying a client against the real engine.
fn serve() -> Result<bool, String> {
    let _only_run = daemon::run_lock(Path::new("/tmp"))?;
    daemon::sweep_stale(Path::new("/tmp"));
    if daemon::real_utter_holds_a_model() {
        return Err("your utter has its model loaded; run `utter cancel` first".into());
    }
    let d = Daemon::start(&utter_program()?, models::default_model().id, false)?;
    println!("UTTER_HOME={}", d.home.root().display());
    println!("Client name: golden. Press Enter to stop.");
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    Ok(true)
}

/// `golden add <name> <file> [--text-file <file>]`: converts a recording into the
/// private folder with its reference text.
fn add(args: &[String]) -> Result<bool, String> {
    let usage = "usage: just golden-add <name> <recording> [--text-file <file>]";
    let (name, file) = match args {
        [n, f, ..] => (n.as_str(), Path::new(f)),
        _ => return Err(usage.into()),
    };
    let text_file = args
        .iter()
        .position(|a| a == "--text-file")
        .map(|i| args.get(i + 1).map(PathBuf::from).ok_or(usage))
        .transpose()?;
    if !score::valid_name(name) {
        return Err("a clip name is lower-case letters, digits and -, up to 40 characters".into());
    }
    // An absolute path never starts with `-`, so afconvert cannot take it as an option.
    let file = std::fs::canonicalize(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let script = std::fs::read_to_string(repo().join("tests/golden/script.md"))
        .map_err(|e| e.to_string())?;
    let in_script = score::parse_script(&script)
        .into_iter()
        .find(|c| c.name == name);
    let text = match (&text_file, &in_script) {
        (Some(f), _) => std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?,
        (None, Some(c)) => c.text.clone(),
        (None, None) => {
            return Err(format!(
                "{name} is not in tests/golden/script.md; give its text with --text-file <file>"
            ));
        }
    };
    Reference::parse(&text).map_err(|_| "the text has unbalanced { } or |".to_owned())?;

    let dir = private_dir();
    if !dir.exists() {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    check_private(&dir, &repo())?;

    let tmp = tempfile::Builder::new()
        .prefix("utter-golden-add-")
        .tempdir_in(&dir)
        .map_err(|e| e.to_string())?;
    let converted = tmp.path().join("c.wav");
    let status = Command::new("/usr/bin/afconvert")
        .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
        .arg(&file)
        .arg(&converted)
        .status()
        .map_err(|e| format!("afconvert: {e}"))?;
    if !status.success() {
        return Err(format!("macOS could not read {} as audio", file.display()));
    }
    let bytes = std::fs::read(&converted).map_err(|e| e.to_string())?;
    let samples = utter_core::wav::parse_wav(&bytes)
        .map_err(|e| format!("the converted audio is not usable: {e}"))?
        .samples;
    let secs = samples.len() as f64 / audio::RATE as f64;
    if !(MIN_SECS..=MAX_SECS).contains(&secs) {
        return Err(format!(
            "the recording is {secs:.1} s; a clip must be {MIN_SECS} s to {MAX_SECS} s long"
        ));
    }
    let (peak, rms) = audio::levels(&samples);
    write_private(&dir.join(format!("{name}.wav")), &audio::wav(&samples))?;
    let txt = dir.join(format!("{name}.txt"));
    let kept_text = txt.exists() && text_file.is_none();
    if kept_text {
        println!("Kept your {name}.txt; delete it and add again to take the script's text.");
    } else {
        write_private(&txt, format!("{}\n", text.trim()).as_bytes())?;
    }

    println!("Saved {name}: {secs:.1} s, peak {peak:.0} dB, average {rms:.0} dB.");
    if peak < -30.0 && name != "silence" {
        println!("Note: this is very quiet; check the microphone, unless that was the point.");
    }
    if samples
        .iter()
        .filter(|s| s.unsigned_abs() >= 32_700)
        .count()
        > audio::RATE / 100
    {
        println!("Note: parts are clipped (too loud); move back from the microphone.");
    }
    if text_file.is_none() && !kept_text {
        println!(
            "Its text is the script's; if you said something different, edit {name}.txt in {}.",
            dir.display()
        );
    }
    println!("You can delete the original recording now.");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_private_folder_must_be_closed_real_and_outside_the_repo() {
        let repo_dir = tempfile::tempdir().expect("repo");
        let outside = tempfile::tempdir().expect("outside");
        let ok = outside.path().join("golden");
        std::fs::create_dir(&ok).expect("mkdir");
        std::fs::set_permissions(&ok, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        check_private(&ok, repo_dir.path()).expect("a private folder");

        std::fs::set_permissions(&ok, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(
            check_private(&ok, repo_dir.path()).is_err(),
            "open to others"
        );
        std::fs::set_permissions(&ok, std::fs::Permissions::from_mode(0o700)).expect("chmod");

        let link = outside.path().join("link");
        std::os::unix::fs::symlink(&ok, &link).expect("link");
        assert!(check_private(&link, repo_dir.path()).is_err(), "a link");

        let inside = repo_dir.path().join("golden");
        std::fs::create_dir(&inside).expect("mkdir");
        std::fs::set_permissions(&inside, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        assert!(
            check_private(&inside, repo_dir.path()).is_err(),
            "inside the repo"
        );
    }

    #[test]
    fn private_files_are_0600_replaced_whole_and_never_followed() {
        let dir = tempfile::tempdir().expect("dir");
        let target = dir.path().join("elsewhere.txt");
        std::fs::write(&target, "keep me").expect("write");
        let path = dir.path().join("clip.txt");
        std::os::unix::fs::symlink(&target, &path).expect("link");
        write_private(&path, b"new").expect("write");
        assert_eq!(std::fs::read_to_string(&target).expect("read"), "keep me");
        let meta = std::fs::symlink_metadata(&path).expect("meta");
        assert!(meta.is_file(), "the link was replaced by a file");
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).expect("read"), b"new");
        assert!(read_private(&path).is_ok());
        let link = dir.path().join("other.txt");
        std::os::unix::fs::symlink(&target, &link).expect("link");
        assert!(
            read_private(&link).is_err(),
            "reading through a link is refused"
        );
    }

    #[test]
    fn the_model_list_shows_the_baselines_accuracy() {
        let base = load_baseline(&repo().join("tests/golden/baseline.json")).expect("baseline");
        let (errors, words) = base
            .clips
            .values()
            .fold((0, 0), |(e, w), o| (e + o.errors, w + o.words));
        let per_mille = ((errors * 1000) as f64 / words as f64).round() as u16;
        let listed = models::find(&base.model)
            .expect("listed")
            .words_wrong_per_mille;
        assert_eq!(
            listed,
            Some(per_mille),
            "update words_wrong_per_mille for {} in utter-core's models list",
            base.model
        );
    }

    #[test]
    fn public_clips_must_match_git() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(untracked_public(&s(&["a", "b"]), &s(&["a", "b"]), &s(&["a", "b"])).is_empty());
        let p = untracked_public(&s(&["a", "b"]), &s(&["a", "b", "c"]), &s(&["a"]));
        assert_eq!(p, ["b.wav is not committed", "c.wav is not in clips.toml"]);
    }
}
