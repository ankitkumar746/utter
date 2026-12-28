//! `utter transcribe`: the text of a sound file of any format and length.
//!
//! The file goes to the running utter piece by piece, each up to 30 seconds and cut where it
//! is quiet, so a dictation can go in between and utter never holds more than one piece.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use signal_hook::consts::SIGINT;
use utter_core::wav::wav_bytes;
use utter_engine::prep::{FIRST_CUT_NEEDS, first_cut};

use crate::audio_file::{AudioFile, AudioFileError, RATE};
use crate::client::{Client, Reply};
use crate::cmd::{CmdError, Out};
use crate::running::NO_TOKEN;

/// Longest wait for one piece: well over utter's own limit for it.
const PIECE_WAIT: Duration = Duration::from_secs(15 * 60);
/// Longest wait for a model that is loading, in the middle of a file.
const LOADING_WAIT: Duration = Duration::from_secs(2 * 60);
/// Shortest pause before a piece is sent again.
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1_000 });
/// Gaps closer together than this are told as one, as within a piece.
const GAP_MIN_MS: u64 = 1_000;

/// What to tell on the terminal while a file is worked on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    /// Nothing: nobody is looking.
    #[default]
    Nothing,
    /// How far it is: the text goes elsewhere.
    Progress,
    /// How long the file is: the text itself shows how far it is.
    Length,
}

impl Show {
    /// `notes`: messages are seen on a terminal; `text`: so is the text, as it comes.
    pub fn pick(notes: bool, text: bool) -> Show {
        match (notes, text) {
            (false, _) => Show::Nothing,
            (true, true) => Show::Length,
            (true, false) => Show::Progress,
        }
    }
}

/// Options of `utter transcribe`.
#[derive(Debug, Default)]
pub struct Opts {
    /// `--output`.
    pub output: Option<PathBuf>,
    /// `--lang`.
    pub lang: Option<String>,
    /// `--no-trim`.
    pub no_trim: bool,
    /// `--as-heard`: the word list changes nothing.
    pub as_heard: bool,
    /// `--no-keep`.
    pub no_keep: bool,
    /// Wait for a busy or loading utter from the start, not only once the file is under way.
    pub patient: bool,
    /// `--json`.
    pub json: bool,
    /// What to tell meanwhile.
    pub show: Show,
    /// Set to stop after the piece utter is working on (Ctrl-C).
    pub stop: Arc<AtomicBool>,
}

/// `utter transcribe <file>`.
pub fn transcribe(
    client: &Client,
    file: &Path,
    opts: &Opts,
    io: &mut Out<'_>,
) -> Result<(), CmdError> {
    if !client.has_token() {
        return Err(CmdError(format!("{NO_TOKEN}.")));
    }
    let sound = AudioFile::open(file).map_err(|e| cannot_read(file, &e))?;
    let Some(path) = &opts.output else {
        return write_text(client, sound, opts, io.out, io.err);
    };
    let (mut out, is_new) = new_file(path)?;
    let done = write_text(client, sound, opts, &mut out, io.err);
    if done.is_err() && is_new && is_still_empty(&out, path) {
        let _ = std::fs::remove_file(path);
    }
    done
}

/// Whether `path` is still the file `out`, with nothing in it.
fn is_still_empty(out: &File, path: &Path) -> bool {
    match (out.metadata(), std::fs::symlink_metadata(path)) {
        (Ok(out), Ok(at)) => out.len() == 0 && (out.dev(), out.ino()) == (at.dev(), at.ino()),
        _ => false,
    }
}

/// Opens the file the text goes to. One that has something in it is never overwritten: it may
/// be a corrected text, or the recording itself. Also tells whether it was made here.
fn new_file(path: &Path) -> Result<(File, bool), CmdError> {
    let at = |e: std::io::Error| CmdError(format!("{}: {e}", shown(path)));
    let mut options = OpenOptions::new();
    options.append(true);
    match options.clone().create_new(true).open(path) {
        Ok(file) => return Ok((file, true)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(at(e)),
    }
    // `create`: the name may be a link to a file that is not there yet.
    let file = options.create(true).open(path).map_err(at)?;
    let meta = file.metadata().map_err(at)?;
    if meta.is_file() && meta.len() > 0 {
        return Err(CmdError(format!(
            "{} already exists; choose another name, or delete it first",
            shown(path)
        )));
    }
    Ok((file, false))
}

/// A file's name, safe to print to a terminal.
fn shown(path: &Path) -> String {
    crate::cmd::printable(&path.display().to_string())
}

fn cannot_read(file: &Path, e: &AudioFileError) -> CmdError {
    let file = shown(file);
    CmdError(match e {
        AudioFileError::Io(e) => format!("{file}: {e}"),
        AudioFileError::NotAFile => format!("{file} is not a file; give a sound file"),
        AudioFileError::NoOpus | AudioFileError::ManyChannels => {
            format!("utter cannot read {file}: there is {e}")
        }
        AudioFileError::Unknown | AudioFileError::Damaged => format!(
            "utter cannot read {file}: it is damaged, or not a format utter knows (M4A, MP3, FLAC, OGG, Opus, WAV, AIFF, MP4, MOV, WebM, MKV)"
        ),
    })
}

/// Writes the text of `sound` to `out`, piece by piece (`--json`: the reply, at the end).
fn write_text(
    client: &Client,
    sound: AudioFile,
    opts: &Opts,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), CmdError> {
    let length = sound.duration_ms();
    let mut whole = Whole::default();
    let mut wrote = false;
    match (opts.show, length) {
        (Show::Progress, _) => progress(err, 0, length)?,
        (Show::Length, Some(ms)) if ms > (FIRST_CUT_NEEDS / RATE) as u64 * 1_000 => writeln!(
            err,
            "{} of sound. The text appears as utter writes it; Ctrl-C stops.",
            clock(ms / 1_000)
        )?,
        _ => {}
    }
    let mut at_ms = 0;
    let done = each_piece(client, &mut Pieces::new(sound), opts, |step| {
        let (end_ms, reply) = match step {
            Step::Done { end_ms, reply } => (end_ms, reply),
            Step::Waiting => {
                if opts.show == Show::Progress {
                    progress(err, at_ms, length)?;
                    write!(err, ", waiting: utter is busy")?;
                    err.flush()?;
                }
                return Ok(());
            }
        };
        at_ms = end_ms;
        let text = reply["text"].as_str().unwrap_or_default();
        let text = crate::cmd::printable(text.trim());
        if !opts.json && !text.is_empty() {
            write!(out, "{}{text}", if wrote { " " } else { "" })?;
            out.flush()?;
            wrote = true;
        }
        whole.add(reply);
        if opts.show == Show::Progress {
            progress(err, end_ms, length)?;
        }
        Ok(())
    });
    if opts.show == Show::Progress {
        write!(err, "\r\x1b[K")?;
    }
    if opts.json {
        let mut reply = whole.reply();
        if let Err(stopped) = &done {
            reply["incomplete"] = json!(true);
            reply["message"] = json!(stopped.why.0);
            for (key, value) in stopped.reply.as_object().into_iter().flatten() {
                reply[key] = value.clone();
            }
        }
        // An error alone would only be in the way in a file: the next try needs its name.
        if whole.pieces > 0 || opts.output.is_none() {
            writeln!(out, "{reply}")?;
        }
    } else {
        if wrote || done.is_ok() {
            writeln!(out)?;
        }
        if let Some(warning) = missing_text(&whole.reply()) {
            writeln!(err, "{warning}")?;
        }
    }
    done.map_err(|stopped| {
        if stopped.at_ms == 0 {
            stopped.why
        } else {
            let at = clock(stopped.at_ms / 1_000);
            match stopped.why {
                CmdError(pipe) if pipe == crate::cmd::BROKEN_PIPE => CmdError(pipe),
                CmdError(why) => CmdError(format!("stopped at {at} of the recording: {why}")),
            }
        }
    })
}

fn options(opts: &Opts) -> Value {
    let mut options = json!({ "correct": !opts.as_heard });
    if let Some(lang) = &opts.lang {
        options["lang"] = json!(lang);
    }
    if opts.no_trim {
        options["trim_silence"] = json!(false);
    }
    if opts.no_keep {
        options["keep"] = json!(false);
    }
    options
}

/// The line that tells how far it is, written over the one before.
fn progress(err: &mut dyn Write, at_ms: u64, length_ms: Option<u64>) -> std::io::Result<()> {
    let at = clock(at_ms / 1_000);
    match length_ms {
        Some(all) if all > 0 => write!(
            err,
            "\r\x1b[K{at} of {} ({} %)",
            clock(all / 1_000),
            (at_ms * 100 / all).min(100)
        )?,
        _ => write!(err, "\r\x1b[K{at} done")?,
    }
    err.flush()
}

/// What happens while a file is worked on.
pub enum Step {
    /// utter is busy with something else.
    Waiting,
    /// A piece is done, up to `end_ms` of the file.
    Done { end_ms: u64, reply: Value },
}

/// Why the work on a file ended early.
pub struct Stopped {
    /// How much of the sound was done.
    pub at_ms: u64,
    /// The reason, for people.
    pub why: CmdError,
    /// What kind of reason it is.
    pub cause: Cause,
    /// utter's reply, when it was one that stopped it.
    reply: Value,
}

/// The kinds of reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// [`Opts::stop`] was set.
    Asked,
    /// utter, or the way to it. The piece it was about is sent again if the work goes on.
    Utter,
    /// Nothing more can be read from the file.
    File,
}

/// Sends `sound` piece by piece and hands over each piece's end and reply, whose times count
/// from the start of the file. After it was stopped it can be called again with the same
/// `pieces`: it goes on with the first one that is not done.
pub fn each_piece(
    client: &Client,
    pieces: &mut Pieces,
    opts: &Opts,
    mut on: impl FnMut(Step) -> Result<(), CmdError>,
) -> Result<(), Stopped> {
    let options = options(opts);
    let by_user = || opts.stop.load(Ordering::Relaxed);
    while let Some(samples) = pieces.now() {
        let wav = wav_bytes(samples);
        let at_ms = pieces.done_ms();
        let stopped = |why: CmdError, reply: Value| Stopped {
            at_ms,
            why,
            cause: Cause::Utter,
            reply,
        };
        let ctrl_c = || Stopped {
            cause: Cause::Asked,
            ..stopped(CmdError("you pressed Ctrl-C".into()), Value::Null)
        };
        if by_user() {
            return Err(ctrl_c());
        }
        let mut loading_since = None;
        let mut reply = loop {
            let reply = client
                .transcribe(&wav, &options, PIECE_WAIT)
                .map_err(|e| stopped(e.into(), Value::Null))?;
            // Once a file is under way it is not given up because utter is busy or loads its
            // model again.
            if (at_ms == 0 && !opts.patient) || !passes_by_itself(&reply, &mut loading_since) {
                break reply;
            }
            on(Step::Waiting).map_err(|e| stopped(e, Value::Null))?;
            // At most half a minute: a dictation that ends sooner frees utter.
            let pause = Duration::from_secs(reply.retry_after.unwrap_or(0).min(30)).max(PAUSE);
            let until = Instant::now() + pause;
            while Instant::now() < until && !by_user() {
                std::thread::sleep(PAUSE.min(Duration::from_millis(100)));
            }
            if by_user() {
                return Err(ctrl_c());
            }
        };
        if reply.status != 200 {
            return Err(stopped(refused(&reply), reply.body));
        }
        if !reply.body["text"].is_string() {
            let why = "utter's reply had no text; see `utter log`";
            return Err(stopped(CmdError(why.into()), Value::Null));
        }
        shift_gaps(&mut reply.body, at_ms);
        pieces.finish();
        let (end_ms, reply) = (pieces.done_ms(), reply.body);
        on(Step::Done { end_ms, reply }).map_err(|e| stopped(e, Value::Null))?;
    }
    let at_ms = pieces.done_ms();
    let why = match (pieces.damaged, at_ms) {
        (true, 0) => "the file is damaged: utter found no sound in it",
        (true, _) => "the file is damaged or cut off from there on",
        (false, 0) => "there is no sound in the file",
        (false, _) => return Ok(()),
    };
    Err(Stopped {
        at_ms,
        why: CmdError(why.into()),
        cause: Cause::File,
        reply: Value::Null,
    })
}

/// A sound file in pieces, read as they are needed.
pub struct Pieces {
    sound: AudioFile,
    /// Read and not yet in a piece.
    ahead: Vec<i16>,
    /// The piece to work on; empty: the next one is still to be made.
    now: Vec<i16>,
    /// Samples in the pieces before it.
    done: usize,
    ended: bool,
    /// Reading ended with an error.
    damaged: bool,
}

impl Pieces {
    /// From the beginning of `sound`.
    pub fn new(sound: AudioFile) -> Pieces {
        Pieces {
            sound,
            ahead: Vec::new(),
            now: Vec::new(),
            done: 0,
            ended: false,
            damaged: false,
        }
    }

    /// The sound of the pieces that are done, in milliseconds.
    fn done_ms(&self) -> u64 {
        (self.done * 1_000 / RATE) as u64
    }

    /// The piece to work on is done.
    fn finish(&mut self) {
        self.done += self.now.len();
        self.now.clear();
    }

    /// The piece to work on, the same one until it is done; `None` at the end, or where the
    /// file is damaged.
    fn now(&mut self) -> Option<&[i16]> {
        if self.now.is_empty() {
            self.cut();
        }
        (!self.now.is_empty()).then_some(&self.now)
    }

    fn cut(&mut self) {
        while !self.ended && self.ahead.len() < FIRST_CUT_NEEDS {
            match self.sound.read(&mut self.ahead) {
                Ok(more) => self.ended = !more,
                Err(_) => (self.ended, self.damaged) = (true, true),
            }
        }
        let audio: Vec<f32> = self
            .ahead
            .iter()
            .take(FIRST_CUT_NEEDS)
            .map(|&s| f32::from(s) / 32_768.0)
            .collect();
        let len = first_cut(&audio).unwrap_or(audio.len());
        self.now = self.ahead.drain(..len).collect();
    }
}

/// Whether utter refused a piece for a reason that ends without anyone doing something.
fn passes_by_itself(reply: &Reply, loading_since: &mut Option<Instant>) -> bool {
    match reply.body["error"].as_str() {
        Some("busy") => {
            *loading_since = None;
            true
        }
        // Not after `utter cancel`, which answers `not_ready` too.
        Some("not_ready") if reply.body["message"] == utter_daemon::api::LOADING => {
            loading_since.get_or_insert_with(Instant::now).elapsed() < LOADING_WAIT
        }
        _ => false,
    }
}

/// What a refusal means for the user.
fn refused(reply: &Reply) -> CmdError {
    let said = |key: &str| reply.body[key].as_str().map(crate::cmd::printable);
    let code = said("error").unwrap_or_default();
    let message = said("message").unwrap_or_else(|| "no message".into());
    CmdError(match code.as_str() {
        "busy" => format!(
            "utter is busy: {message}; try again in {} s (`utter clients set cli --wait <seconds>` sets how long `utter transcribe` waits for its turn)",
            reply.retry_after.unwrap_or(1)
        ),
        "unauthorized" => {
            "utter does not accept the `cli` token; run `utter clients rotate cli`".into()
        }
        "not_ready" => format!("utter is not ready: {message}; see `utter status`"),
        "timeout" => format!("{message}; the recording took longer than utter allows"),
        "internal" => format!("{message}; see `utter log`"),
        _ => format!("{message} ({}, {code})", reply.status),
    })
}

/// Makes the times in a piece's reply count from the start of the file.
fn shift_gaps(reply: &mut Value, by_ms: u64) {
    for gap in reply["gaps"].as_array_mut().into_iter().flatten() {
        for key in ["start_ms", "end_ms"] {
            if let Some(ms) = gap[key].as_u64() {
                gap[key] = json!(ms + by_ms);
            }
        }
    }
}

/// The replies for all pieces, as one.
#[derive(Default)]
pub struct Whole {
    pieces: usize,
    /// The first reply, with what the others add.
    reply: Value,
}

impl Whole {
    /// Adds the next piece's.
    pub fn add(&mut self, reply: Value) {
        self.pieces += 1;
        if self.pieces == 1 {
            self.reply = reply;
            return;
        }
        let all = &mut self.reply;
        // Each request had its own id.
        if let Some(all) = all.as_object_mut() {
            all.remove("id");
        }
        for key in ["raw", "text"] {
            let texts = [&all[key], &reply[key]].map(|t| t.as_str().unwrap_or_default().trim());
            all[key] = json!(texts.join(" ").trim());
        }
        for key in ["ms", "audio_ms", "speech_ms"] {
            all[key] = match (all[key].as_u64(), reply[key].as_u64()) {
                (Some(a), Some(b)) => json!(a + b),
                _ => Value::Null,
            };
        }
        all["trimmed"] = json!(all["trimmed"] == true && reply["trimmed"] == true);
        all["incomplete"] = json!(all["incomplete"] == true || reply["incomplete"] == true);
        let mut gaps = all["gaps"].as_array().cloned().unwrap_or_default();
        for gap in reply["gaps"].as_array().into_iter().flatten() {
            match gaps.last_mut() {
                Some(last)
                    if gap["start_ms"].as_u64()
                        < last["end_ms"].as_u64().map(|end| end + GAP_MIN_MS) =>
                {
                    last["end_ms"] = gap["end_ms"].clone();
                }
                _ => gaps.push(gap.clone()),
            }
        }
        all["gaps"] = json!(gaps);
    }

    /// All of them so far.
    pub fn reply(&self) -> Value {
        if self.pieces == 0 {
            json!({})
        } else {
            self.reply.clone()
        }
    }
}

fn clock(secs: u64) -> String {
    let (hours, mins, secs) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Tells the user where text may be missing in the reply; `None` when nothing seems to be.
pub fn missing_text(reply: &Value) -> Option<String> {
    let places: Vec<String> = reply["gaps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|gap| Some((gap["start_ms"].as_u64()?, gap["end_ms"].as_u64()?)))
        .map(|(start, end)| format!("{}–{}", clock(start / 1_000), clock(end.div_ceil(1_000))))
        .collect();
    // Where the engine stopped early there may be some text.
    let stopped = reply["incomplete"] == true;
    let Some((last, rest)) = places.split_last() else {
        return stopped.then(|| "Text may be missing.".to_owned());
    };
    let places = if rest.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", rest.join(", "))
    };
    Some(if stopped {
        format!("Text may be missing at {places}.")
    } else {
        format!("No text for {places}, although there is speech.")
    })
}

/// After this, the first Ctrl-C sets the flag, so that the text so far is written and utter
/// keeps its model; a second one ends the program at once.
pub fn stop_on_ctrl_c(notes: bool) -> std::io::Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    // In this order: the first looks at the flag before the second sets it.
    signal_hook::flag::register_conditional_default(SIGINT, stop.clone())?;
    signal_hook::flag::register(SIGINT, stop.clone())?;
    if notes {
        let mut signals = signal_hook::iterator::Signals::new([SIGINT])?;
        std::thread::spawn(move || {
            if signals.forever().next().is_some() {
                eprintln!("\nStopping after this piece; Ctrl-C again stops at once.");
            }
        });
    }
    Ok(stop)
}

/// Ends the program as Ctrl-C does, once its text is written: a shell goes on with a loop over
/// many files unless the program itself was ended by the signal.
pub fn end_by_ctrl_c(done: Result<(), CmdError>, io: &mut Out<'_>) -> Result<(), CmdError> {
    if let Err(CmdError(why)) = &done {
        writeln!(io.err, "utter: {why}")?;
    }
    io.out.flush()?;
    signal_hook::low_level::emulate_default_handler(SIGINT)?;
    done
}

#[cfg(test)]
pub mod tests;
