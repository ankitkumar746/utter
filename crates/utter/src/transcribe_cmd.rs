//! `utter transcribe`: the text of a sound file of any format and length.
//!
//! The file goes to the running utter piece by piece, each up to 30 seconds and cut where it
//! is quiet, so a dictation can go in between and utter never holds more than one piece.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use utter_core::wav::wav_bytes;
use utter_engine::prep::{FIRST_CUT_NEEDS, first_cut};

use crate::audio_file::{AudioFile, AudioFileError, RATE};
use crate::client::{Client, ClientError, QUICK, Reply};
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
    /// `--no-keep`.
    pub no_keep: bool,
    /// `--json`.
    pub json: bool,
    /// What to tell meanwhile.
    pub show: Show,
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
    let is_new = !path.exists();
    let mut out = new_file(path)?;
    let done = write_text(client, sound, opts, &mut out, io.err);
    if done.is_err() && is_new && out.metadata().is_ok_and(|m| m.is_file() && m.len() == 0) {
        let _ = std::fs::remove_file(path);
    }
    done
}

/// Opens the file the text goes to. One that has something in it is never overwritten: it may
/// be a corrected text, or the recording itself.
fn new_file(path: &Path) -> Result<File, CmdError> {
    let at = |e: std::io::Error| CmdError(format!("{}: {e}", path.display()));
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(at)?;
    let meta = file.metadata().map_err(at)?;
    if meta.is_file() && meta.len() > 0 {
        return Err(CmdError(format!(
            "{} already exists; choose another name, or delete it first",
            path.display()
        )));
    }
    Ok(file)
}

fn cannot_read(file: &Path, e: &AudioFileError) -> CmdError {
    let file = file.display();
    CmdError(match e {
        AudioFileError::Io(e) => format!("{file}: {e}"),
        AudioFileError::NotAFile => format!("{file} is not a file; give a sound file"),
        AudioFileError::Unknown | AudioFileError::Damaged => format!(
            "utter cannot read {file}: it is damaged, or not a format utter knows (M4A, MP3, FLAC, OGG, Opus, WAV, AIFF, MP4, MOV)"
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
    let done = each_piece(client, sound, &options(opts), |end_ms, reply| {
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
        if let Err(Stopped { reply: error, .. }) = &done {
            for (key, value) in error.as_object().into_iter().flatten() {
                reply[key] = value.clone();
            }
        }
        if reply != json!({}) {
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
    let mut options = json!({});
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

/// Why the work on a file ended early.
struct Stopped {
    /// How much of the sound was done.
    at_ms: u64,
    why: CmdError,
    /// utter's reply, when it was one that stopped it.
    reply: Value,
}

/// Sends `sound` piece by piece and hands over each piece's end and reply, whose times count
/// from the start of the file.
fn each_piece(
    client: &Client,
    sound: AudioFile,
    options: &Value,
    mut on_piece: impl FnMut(u64, Value) -> Result<(), CmdError>,
) -> Result<(), Stopped> {
    let mut pieces = Pieces::new(sound);
    let mut at_ms = 0;
    while let Some(samples) = pieces.next() {
        let stopped = |why: CmdError, reply: Value| Stopped { at_ms, why, reply };
        let mut reply = send(client, &samples, options, at_ms == 0)
            .map_err(|e| stopped(e.into(), Value::Null))?;
        if reply.status != 200 {
            return Err(stopped(refused(&reply), reply.body));
        }
        if !reply.body["text"].is_string() {
            let why = "utter's reply had no text; see `utter log`";
            return Err(stopped(CmdError(why.into()), Value::Null));
        }
        shift_gaps(&mut reply.body, at_ms);
        let end_ms = pieces.sent_ms();
        on_piece(end_ms, reply.body).map_err(|e| stopped(e, Value::Null))?;
        at_ms = end_ms;
    }
    let why = match (pieces.damaged, at_ms) {
        (true, _) => "the file is damaged from there on",
        (false, 0) => "there is no sound in the file",
        (false, _) => return Ok(()),
    };
    Err(Stopped {
        at_ms,
        why: CmdError(why.into()),
        reply: Value::Null,
    })
}

/// A sound file in pieces, read as they are needed.
struct Pieces {
    sound: AudioFile,
    /// Read and not yet given out.
    ahead: Vec<i16>,
    sent: usize,
    ended: bool,
    /// Reading ended with an error.
    damaged: bool,
}

impl Pieces {
    fn new(sound: AudioFile) -> Pieces {
        Pieces {
            sound,
            ahead: Vec::new(),
            sent: 0,
            ended: false,
            damaged: false,
        }
    }

    /// The sound given out so far, in milliseconds.
    fn sent_ms(&self) -> u64 {
        (self.sent * 1_000 / RATE) as u64
    }

    /// The next piece; `None` at the end, or where the file is damaged.
    fn next(&mut self) -> Option<Vec<i16>> {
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
        self.sent += len;
        (len > 0).then(|| self.ahead.drain(..len).collect())
    }
}

/// Sends one piece. Once a file is under way it is not given up because utter is busy or loads
/// its model again: the piece is sent once more a little later.
fn send(
    client: &Client,
    samples: &[i16],
    options: &Value,
    first: bool,
) -> Result<Reply, ClientError> {
    let wav = wav_bytes(samples);
    let mut loading_since = None;
    loop {
        let reply = client.transcribe(&wav, options, PIECE_WAIT)?;
        let again = !first
            && match reply.body["error"].as_str() {
                Some("busy") => {
                    loading_since = None;
                    true
                }
                Some("not_ready") => {
                    let since = *loading_since.get_or_insert_with(Instant::now);
                    since.elapsed() < LOADING_WAIT
                        && client.get("/v1/health", QUICK)?.body["state"] == "loading"
                }
                _ => false,
            };
        if !again {
            return Ok(reply);
        }
        // At most half a minute: a dictation that ends sooner frees utter.
        std::thread::sleep(Duration::from_secs(reply.retry_after.unwrap_or(0).min(30)).max(PAUSE));
    }
}

/// What a refusal means for the user.
fn refused(reply: &Reply) -> CmdError {
    let code = reply.body["error"].as_str().unwrap_or("");
    let message = reply.body["message"].as_str().unwrap_or("no message");
    CmdError(match code {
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
struct Whole {
    pieces: usize,
    /// The first reply, with what the others add.
    reply: Value,
}

impl Whole {
    fn add(&mut self, reply: Value) {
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

    fn reply(&self) -> Value {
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
fn missing_text(reply: &Value) -> Option<String> {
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

#[cfg(test)]
mod tests;
