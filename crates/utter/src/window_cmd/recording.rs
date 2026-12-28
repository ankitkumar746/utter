//! The Recordings page's work. One thread for each file: it keeps the file open and its place
//! in it, and waits for Start and Resume. The pieces go to utter as `utter transcribe` sends
//! them, but nothing of them is kept: the text is in this window only until it is saved.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use utter_app::window::recording::{Order, Phase, Recording, Saved};
use utter_app::window::short_path;
use utter_core::config::Config;

use super::*;
use crate::audio_file::AudioFile;
use crate::running::NO_TOKEN;
use crate::transcribe_cmd::{Cause, Opts, Pieces, Step, Whole, each_piece, missing_text};

/// The most bytes of a recording's name in the name of its text: with an ending and a number
/// it must stay under the 255 a name can have.
const NAME_BYTES: usize = 200;
/// The highest number tried when names are taken.
const MOST_NUMBERS: u32 = 999;

/// The window's end of a recording's thread, which ends once this is gone.
pub(super) struct Work {
    number: u64,
    go: Sender<Go>,
    /// Ends the work after the piece under way.
    stop: Arc<AtomicBool>,
}

/// What the thread waits for.
enum Go {
    /// Start or Resume.
    On,
    /// Save the text of a recording that is done.
    Save,
}

impl<O: Outside> RealDaemon<O> {
    /// Puts `file` on the page, in the place of the one there.
    pub(super) fn open_file(&mut self, file: PathBuf) -> Result<(), String> {
        self.leave_recording();
        let number = self.recordings + 1;
        self.recordings = number;
        let name = file.file_name().unwrap_or(file.as_os_str());
        let name = printable(&name.to_string_lossy());
        lock(&self.now).recording = Some((number, Recording::new(name)));
        let (go, orders) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        // Not kept: a file is given up when the window closes, which asked first.
        let thread = self.spawn(move |home, outside, now| {
            Thread {
                home,
                outside,
                now,
                number,
                stop: stopped,
                config: Config::default(),
            }
            .run(&file, &orders);
        });
        if let Err(e) = thread {
            lock(&self.now).recording = None;
            return Err(e);
        }
        self.recording = Some(Work { number, go, stop });
        Ok(())
    }

    /// Gives up the recording's thread; what it still finds out is not wanted.
    pub(super) fn leave_recording(&mut self) {
        if let Some(work) = self.recording.take() {
            work.stop.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn recording(&mut self, order: Order) -> Result<(), String> {
        let mut now = lock(&self.now);
        let Some((number, r)) = &mut now.recording else {
            return Ok(());
        };
        let work = self.recording.as_ref().filter(|w| w.number == *number);
        let gone = || "utter lost its place in this recording. Choose the file again.".to_owned();
        // An order that came too late, such as Stop for one that is done, does nothing.
        match (order, &r.phase) {
            (Order::Go, Phase::Ready | Phase::Stopped) => {
                let work = work.ok_or_else(gone)?;
                work.stop.store(false, Ordering::Relaxed);
                work.go.send(Go::On).map_err(|_| gone())?;
                r.trouble = None;
                r.phase = Phase::Running {
                    waiting: false,
                    stopping: false,
                };
            }
            (Order::Stop, Phase::Running { waiting, .. }) => {
                let waiting = *waiting;
                r.phase = Phase::Running {
                    waiting,
                    stopping: true,
                };
                if let Some(work) = work {
                    work.stop.store(true, Ordering::Relaxed);
                }
            }
            (Order::Cancel, Phase::Running { .. } | Phase::Stopped) => {
                r.phase = Phase::Cancelled;
                r.trouble = None;
                drop(now);
                self.leave_recording();
            }
            (Order::Save, Phase::Done { saved: None, .. }) => {
                work.ok_or_else(gone)?
                    .go
                    .send(Go::Save)
                    .map_err(|_| gone())?;
            }
            (Order::Copy, _) if !r.text.is_empty() => {
                r.copied = true;
                let text = r.whole();
                drop(now);
                self.outside.copy(&text);
            }
            (
                Order::Show,
                Phase::Done {
                    saved: Some(saved), ..
                },
            ) => {
                let path = saved.path.clone();
                drop(now);
                let path = path.to_str().ok_or("Finder cannot show this file.")?;
                self.outside.open(&["-R", path]).map_err(said)?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// A recording's own thread.
struct Thread<'a, O: Outside> {
    home: &'a UtterHome,
    outside: &'a O,
    now: &'a Mutex<Now>,
    number: u64,
    stop: Arc<AtomicBool>,
    /// The settings when last read without a mistake.
    config: Config,
}

impl<O: Outside> Thread<'_, O> {
    /// Changes the recording on the page, unless another one is there by now.
    fn change<T>(&self, change: impl FnOnce(&mut Recording) -> T) -> Option<T> {
        match &mut lock(self.now).recording {
            Some((number, r)) if *number == self.number => Some(change(r)),
            _ => None,
        }
    }

    /// The same, while it runs: not after Cancel.
    fn change_running<T>(&self, change: impl FnOnce(&mut Recording) -> T) -> Option<T> {
        self.change(|r| r.is_running().then(|| change(r))).flatten()
    }

    fn run(mut self, file: &Path, orders: &Receiver<Go>) {
        let sound = match AudioFile::open(file) {
            Ok(sound) => sound,
            Err(e) => {
                self.change(|r| {
                    r.phase = Phase::Unreadable;
                    r.trouble = Some(format!("utter cannot read “{}”: {}.", r.name, cannot(&e)));
                });
                return;
            }
        };
        self.change(|r| {
            r.length_ms = sound.duration_ms();
            r.phase = Phase::Ready;
        });
        let mut pieces = Pieces::new(sound);
        let mut whole = Whole::default();
        while let Ok(order) = orders.recv() {
            self.config = crate::config_cmd::current(self.home).unwrap_or(self.config);
            match order {
                Go::On => self.go_on(file, &mut pieces, &mut whole),
                Go::Save => self.save_again(file),
            }
        }
    }

    /// Transcribes until the end, or until something stops it.
    fn go_on(&mut self, file: &Path, pieces: &mut Pieces, whole: &mut Whole) {
        // Now, while the user is there: macOS may ask about the folder.
        if self.config.recordings_save.saves()
            && let Err(why) = try_folder(&self.folder())
        {
            self.change_running(|r| {
                r.phase = if r.at_ms == 0 {
                    Phase::Ready
                } else {
                    Phase::Stopped
                };
                r.trouble = Some(why);
            });
            return;
        }
        let client = Client::for_home(self.home);
        if !client.has_token() {
            self.stopped(Some(sentence(NO_TOKEN)));
            return;
        }
        let _awake = self.outside.stay_awake();
        let opts = Opts {
            no_keep: true,
            patient: true,
            stop: self.stop.clone(),
            ..Opts::default()
        };
        let done = each_piece(&client, pieces, &opts, |step| {
            let (end_ms, mut reply) = match step {
                Step::Waiting => {
                    return self.still(|r| {
                        if let Phase::Running { waiting, .. } = &mut r.phase {
                            *waiting = true;
                        }
                    });
                }
                Step::Done { end_ms, reply } => (end_ms, reply),
            };
            let text = printable(reply["text"].as_str().unwrap_or_default().trim());
            // Only the times are needed from here on.
            reply["text"] = "".into();
            reply["raw"] = "".into();
            whole.add(reply);
            let missing = missing_text(&whole.reply());
            self.still(|r| {
                r.add(&text);
                r.at_ms = end_ms;
                r.missing = missing;
                if let Phase::Running { waiting, .. } = &mut r.phase {
                    *waiting = false;
                }
            })
        });
        match done {
            Ok(()) => self.finish(file, false),
            Err(end) if end.cause == Cause::File && end.at_ms > 0 => self.finish(file, true),
            Err(end) if end.cause == Cause::File => {
                self.change_running(|r| {
                    r.phase = Phase::Unreadable;
                    let why = &end.why.0;
                    r.trouble = Some(format!("utter cannot read “{}”: {why}.", r.name));
                });
            }
            Err(end) if end.cause == Cause::Asked => self.stopped(None),
            Err(end) => self.stopped(Some(sentence(&end.why.0))),
        }
    }

    /// [`Thread::change_running`] for a step of the work, which ends once it is not wanted.
    fn still(&self, change: impl FnOnce(&mut Recording)) -> Result<(), CmdError> {
        self.change_running(change)
            .ok_or_else(|| CmdError("cancelled".into()))
    }

    fn stopped(&self, trouble: Option<String>) {
        self.change_running(|r| {
            r.phase = Phase::Stopped;
            r.trouble = trouble;
        });
    }

    /// Saves and copies the text, as the settings say now.
    fn finish(&mut self, file: &Path, cut: bool) {
        self.config = crate::config_cmd::current(self.home).unwrap_or(self.config.clone());
        let Some(text) = self.change_running(|r| r.whole()) else {
            return;
        };
        let what = self.config.recordings_save;
        let mut trouble = None;
        let mut saved = None;
        if what.saves() && !text.is_empty() {
            match self.save(file, &text) {
                Ok(at) => saved = Some(at),
                Err(why) => trouble = Some(why),
            }
        }
        let copy = what.copies() && !text.is_empty();
        let path = saved.as_ref().map(|s| s.path.clone());
        let shown = self.change_running(|r| {
            r.copied = copy;
            r.trouble = trouble;
            r.phase = Phase::Done { saved, cut };
        });
        match (shown, path) {
            (Some(()), _) if copy => self.outside.copy(&text),
            (Some(()), _) => {}
            // Cancelled at the last moment, which promises that nothing is saved.
            (None, Some(path)) => drop(std::fs::remove_file(path)),
            (None, None) => {}
        }
    }

    fn save_again(&self, file: &Path) {
        // Not once more after a second click.
        let unsaved = |r: &mut Recording| {
            matches!(r.phase, Phase::Done { saved: None, .. }).then(|| r.whole())
        };
        let Some(text) = self.change(unsaved).flatten() else {
            return;
        };
        let done = self.save(file, &text);
        self.change(|r| match (done, &mut r.phase) {
            (Ok(at), Phase::Done { saved, .. }) => {
                *saved = Some(at);
                r.trouble = None;
            }
            (Err(why), Phase::Done { .. }) => r.trouble = Some(why),
            _ => {}
        });
    }

    fn folder(&self) -> PathBuf {
        let user = std::env::var_os("HOME").map(PathBuf::from);
        self.config
            .recordings_folder_in(&user.unwrap_or_else(|| "/".into()))
    }

    fn save(&self, file: &Path, text: &str) -> Result<Saved, String> {
        let folder = self.folder();
        let path = save_new(&folder, file.file_stem().unwrap_or_default(), text)
            .map_err(|e| no_save(&folder, &e))?;
        Ok(Saved {
            shown: for_people(&path),
            path,
        })
    }
}

/// Why a file cannot be read, to go on a sentence.
fn cannot(e: &crate::audio_file::AudioFileError) -> String {
    use crate::audio_file::AudioFileError as E;
    match e {
        E::Io(e) if e.kind() == ErrorKind::PermissionDenied => {
            "macOS does not let utter open it".into()
        }
        E::Unknown | E::Damaged => {
            "it is damaged, or not a format utter knows (M4A, MP3, FLAC, OGG, Opus, WAV, AIFF, \
             MP4, MOV, WebM, MKV)"
                .into()
        }
        E::NoOpus | E::ManyChannels => format!("there is {e}"),
        E::NotAFile => "it is not a file".into(),
        E::Io(e) => e.to_string(),
    }
}

/// A path for people, with `~` for their folder.
fn for_people(path: &Path) -> String {
    let user = std::env::var_os("HOME").map(PathBuf::from);
    printable(&short_path(path, user.as_deref()))
}

fn no_save(folder: &Path, e: &std::io::Error) -> String {
    if let Some(disk) = missing_disk(folder) {
        return format!(
            "The disk “{disk}” is not connected. Connect it, or choose another folder."
        );
    }
    let folder = for_people(folder);
    if e.kind() == ErrorKind::PermissionDenied {
        format!(
            "macOS does not let utter save in {folder}. Choose another folder, or allow utter in \
             System Settings > Privacy & Security > Files & Folders."
        )
    } else {
        format!("utter could not save in {folder}: {e}.")
    }
}

/// Makes `folder` if it is not there, and sees whether a file can be made in it.
fn try_folder(folder: &Path) -> Result<(), String> {
    let test = folder.join(format!(".utter-{}", std::process::id()));
    let tried = std::fs::create_dir_all(folder).and_then(|()| {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&test)?;
        std::fs::remove_file(&test)
    });
    tried.map_err(|e| no_save(folder, &e))
}

/// Sees to it that `file` is on its disk. Not every disk, such as one on the network, can be
/// asked to empty its own memory too, as `sync_all` does; then it is enough that it has it.
fn to_disk(file: &std::fs::File) -> std::io::Result<()> {
    file.sync_all().or_else(|_| Ok(rustix::fs::fsync(file)?))
}

/// The name of the disk that `folder` is on, if that disk is not connected.
fn missing_disk(folder: &Path) -> Option<String> {
    let disks = Path::new("/Volumes");
    let disk = folder.strip_prefix(disks).ok()?.components().next()?;
    let there = disks.join(disk).exists();
    (!there).then(|| printable(&disk.as_os_str().to_string_lossy()))
}

/// Writes `text` to a new file in `folder` that is called like the recording. One that is
/// there already is never changed: the next free number goes after the name.
fn save_new(folder: &Path, stem: &OsStr, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let stem = stem.to_string_lossy();
    // A dot in front would hide the file.
    let mut stem = stem.trim_start_matches('.').trim();
    while stem.len() > NAME_BYTES {
        let last = stem.char_indices().next_back().map_or(0, |(at, _)| at);
        stem = &stem[..last];
    }
    if stem.is_empty() {
        stem = "Recording";
    }
    for number in 1..=MOST_NUMBERS {
        let path = folder.join(match number {
            1 => format!("{stem}.txt"),
            n => format!("{stem} {n}.txt"),
        });
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| to_disk(&file));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        return Ok(path);
    }
    Err(ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests;
