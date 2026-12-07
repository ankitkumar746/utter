//! The golden accuracy run (`just golden`). See `docs/development.md`.
//!
//! ```text
//! golden [--compare] [--accept]      run every clip with the default model
//! golden add <name> <file> [--text-file <file>]   add one of your recordings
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("add") => add(&args[1..]),
        _ => run(
            args.iter().any(|a| a == "--compare"),
            args.iter().any(|a| a == "--accept"),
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
/// outside the repo.
fn check_private(dir: &Path) -> Result<(), String> {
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
    let (real, repo) = (std::fs::canonicalize(dir), std::fs::canonicalize(repo()));
    if let (Ok(real), Ok(repo)) = (real, repo)
        && real.starts_with(&repo)
    {
        return Err("the private folder must not be inside the repo".into());
    }
    Ok(())
}

/// Writes a file only you can read, refusing to follow a link at its path.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .and_then(|()| f.write_all(bytes))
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

fn public_clips() -> Result<Vec<Clip>, String> {
    let dir = repo().join("tests/golden/public");
    let text = std::fs::read_to_string(dir.join("clips.toml")).map_err(|e| e.to_string())?;
    let manifest: Manifest = toml::from_str(&text).map_err(|e| format!("clips.toml: {e}"))?;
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
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_suffix(".wav")
                .map(str::to_owned)
        })
        .filter(|n| score::valid_name(n))
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let audio = std::fs::read(dir.join(format!("{name}.wav")))
            .map_err(|e| format!("{name}.wav: {e}"))?;
        let text = std::fs::read_to_string(dir.join(format!("{name}.txt"))).map_err(|_| {
            format!("{name}.txt is missing; add it, or run `just golden-add` again")
        })?;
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

/// Runs every clip through one daemon. Stops (returning what ran) if your own utter
/// loads a model meanwhile.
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
        let reply = d
            .transcribe(&c.audio, &c.terms)
            .map_err(|e| format!("{}: {e}", c.name))?;
        let s = c.reference.score(&reply.text);
        out.push(Outcome {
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
            ref_hash: c.ref_hash.clone(),
            audio_hash: score::sha256_hex(&c.audio),
            text: reply.text,
        });
    }
    eprint!("\r{:40}\r", "");
    if d.kept_files() != 0 {
        return Err("utter kept recordings in the temporary home; nothing may be kept".into());
    }
    Ok(out)
}

fn load_baseline(path: &Path) -> Result<Baseline, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Baseline::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn run(compare: bool, accept: bool) -> Result<bool, String> {
    let started = Instant::now();
    daemon::sweep_stale();
    if daemon::real_utter_holds_a_model() {
        return Err("your utter has its model loaded, and two may not fit in memory; run `utter cancel` (it unloads it), then try again".into());
    }
    let utter = utter_program()?;
    let mut clips = public_clips()?;
    let pdir = private_dir();
    if pdir.exists() {
        check_private(&pdir)?;
        clips.extend(private_clips(&pdir)?);
    } else {
        println!("No private recordings ({} does not exist).", pdir.display());
    }
    let model = models::default_model().id;
    let all: Vec<&Clip> = clips.iter().collect();

    let d = Daemon::start(&utter, model, false)?;
    let outcomes = run_clips(&d, &all, model)?;
    drop(d);

    let public_base_path = repo().join("tests/golden/baseline.json");
    let private_base_path = pdir.join("baseline.json");
    let public_base = load_baseline(&public_base_path)?;
    let private_base = if pdir.exists() {
        load_baseline(&private_base_path)?
    } else {
        Baseline::default()
    };

    let mut failed = 0;
    let mut better = 0;
    for set in [Set::Public, Set::Private] {
        let rows: Vec<(&Clip, &Outcome)> = clips
            .iter()
            .zip(&outcomes)
            .filter(|(c, _)| c.set == set)
            .collect();
        if rows.is_empty() {
            continue;
        }
        let base = if set == Set::Public {
            &public_base
        } else {
            &private_base
        };
        println!(
            "\n{} clips, model {model}",
            if set == Set::Public { "Public" } else { "Your" }
        );
        println!("{}", score::header());
        for (c, o) in &rows {
            let b = base.clips.get(&o.name);
            let v = judge_with_model(c, o, b, base, model);
            failed += usize::from(v.fails());
            better += usize::from(v == Verdict::Better);
            println!("{}", score::row(o, b, &v));
        }
        let os: Vec<&Outcome> = rows.iter().map(|(_, o)| *o).collect();
        println!("{}", score::totals(&os));
        // A baseline clip that no longer runs is a hole.
        for name in base.clips.keys() {
            if !rows.iter().any(|(_, o)| &o.name == name) {
                println!("FAIL {name}: in the baseline but not run (removed? accept again)");
                failed += 1;
            }
        }
    }

    write_results(&outcomes, &pdir, model)?;
    if better > 0 {
        println!("\n{better} clip(s) improved: `just golden-accept` makes them the new baseline.");
    }

    if compare {
        compare_runs(&utter, &clips, &outcomes, model)?;
    }

    let secs = started.elapsed().as_secs();
    if accept {
        write_baselines(
            &outcomes,
            &public_base,
            &private_base,
            &public_base_path,
            &private_base_path,
            &pdir,
            model,
        )?;
        println!("\nBaselines written. Took {secs} s.");
        return Ok(true);
    }
    if failed > 0 {
        println!("\n{failed} clip(s) failed. Took {secs} s.");
        Ok(false)
    } else {
        println!("\nAll clips passed. Took {secs} s.");
        Ok(true)
    }
}

/// A baseline made with another model is no baseline.
fn judge_with_model(
    c: &Clip,
    o: &Outcome,
    b: Option<&Outcome>,
    base: &Baseline,
    model: &str,
) -> Verdict {
    let b = b.filter(|_| base.model == model);
    score::judge(c, o, b)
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

#[allow(clippy::too_many_arguments)]
fn write_baselines(
    outcomes: &[Outcome],
    public_old: &Baseline,
    private_old: &Baseline,
    public_path: &Path,
    private_path: &Path,
    pdir: &Path,
    model: &str,
) -> Result<(), String> {
    let build = utter_core::BUILD_ID.to_owned();
    for (set, old, path) in [
        (Set::Public, public_old, public_path),
        (Set::Private, private_old, private_path),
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
        let prev = path.with_extension("prev.json");
        if path.exists() {
            std::fs::rename(path, &prev).map_err(|e| e.to_string())?;
        }
        if set == Set::Private {
            check_private(pdir)?;
            write_private(path, &json)?;
        } else {
            std::fs::write(path, json).map_err(|e| e.to_string())?;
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
        if let Some(o) = on.iter().find(|o| !o.hints_used) {
            return Err(format!(
                "{}: hints were on but utter did not use them",
                o.name
            ));
        }
        rows.push((format!("{model}, hints on"), on));
    }
    println!("\nComparison (clips with terms only for the hints row):");
    for (label, os) in &rows {
        for set in [Set::Public, Set::Private] {
            let names: Vec<&str> = if label.ends_with("hints on") {
                with_terms
                    .iter()
                    .filter(|c| c.set == set)
                    .map(|c| c.name.as_str())
                    .collect()
            } else {
                clips
                    .iter()
                    .filter(|c| c.set == set)
                    .map(|c| c.name.as_str())
                    .collect()
            };
            let picked: Vec<&Outcome> = os
                .iter()
                .filter(|o| names.contains(&o.name.as_str()))
                .collect();
            if !picked.is_empty() {
                let set_name = if set == Set::Public {
                    "public"
                } else {
                    "yours"
                };
                println!("  {label:<48} {set_name:<7} {}", score::totals(&picked));
            }
        }
        if label.ends_with("hints off") && label.starts_with(model) {
            let picked: Vec<&Outcome> = os
                .iter()
                .filter(|o| with_terms.iter().any(|c| c.name == o.name))
                .collect();
            if !picked.is_empty() {
                println!(
                    "  {:<48} {:<7} {}",
                    format!("{model}, hints off"),
                    "terms",
                    score::totals(&picked)
                );
            }
        }
    }
    Ok(())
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
    check_private(&dir)?;

    let tmp = tempfile::Builder::new()
        .prefix("utter-golden-add-")
        .tempdir_in(&dir)
        .map_err(|e| e.to_string())?;
    let converted = tmp.path().join("c.wav");
    let status = Command::new("/usr/bin/afconvert")
        .args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1"])
        .arg(file)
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
    let (peak, rms) = audio::levels(&samples);
    write_private(&dir.join(format!("{name}.wav")), &audio::wav(&samples))?;
    write_private(
        &dir.join(format!("{name}.txt")),
        format!("{}\n", text.trim()).as_bytes(),
    )?;

    println!("Saved {name}: {secs:.1} s, peak {peak:.0} dB, average {rms:.0} dB.");
    if secs < 1.0 || secs > 300.0 {
        println!("Note: clips should be 1 s to 5 minutes long.");
    }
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
    if text_file.is_none() {
        println!(
            "Its text is the script's; if you said something different, edit {name}.txt in {}.",
            dir.display()
        );
    }
    println!("You can delete the original recording now.");
    Ok(true)
}
