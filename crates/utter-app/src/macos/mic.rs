//! The microphone, through handy-recorder (plan C9), on its own thread: opening a device
//! can take seconds (Bluetooth), and the main thread must not wait for it. The device is
//! open only during a hold, so macOS's microphone indicator shows only then.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use handy_recorder::{AudioChunk, CollectingSink, ErrorKind, Recorder, RecorderConfig, Sink};

use crate::dictation::MicError;
use crate::indicator::{self, Level};
use crate::live::{Pieces, to_i16};

/// The longest the main thread waits for the samples at the end of a hold.
const STOP_WAIT: Duration = Duration::from_secs(2);

enum Cmd {
    Open(u64, Option<Feed>),
    Stop(mpsc::Sender<Result<Vec<i16>, MicError>>),
    Discard,
}

/// Where failures go: the hold's number and why.
pub type OnFail = Arc<dyn Fn(u64, MicError) + Send + Sync>;

/// Told when a recording's microphone is open: the hold's number.
pub type OnReady = Arc<dyn Fn(u64) + Send + Sync>;

/// The microphone thread.
pub struct Mic {
    cmds: mpsc::Sender<Cmd>,
    hold: Arc<AtomicU64>,
    level: Level,
    /// The name of the mic last opened or last failing (shown with a mic problem).
    name: Arc<Mutex<Option<String>>>,
    /// A device is being opened (which can take seconds with Bluetooth).
    opening: Arc<AtomicBool>,
}

impl std::fmt::Debug for Mic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Mic")
    }
}

/// What a stop that got no answer in time means: the mic was still opening (often
/// Bluetooth), or something else went wrong.
fn stop_timed_out(opening: bool) -> MicError {
    if opening {
        MicError::SlowStart
    } else {
        MicError::Failed
    }
}

/// What a stop with no recorder means: the open failed (its reason), else no sound.
fn no_recorder(failed_open: Option<MicError>) -> MicError {
    failed_open.unwrap_or(MicError::NoSound)
}

fn mic_error(kind: ErrorKind) -> MicError {
    match kind {
        ErrorKind::PermissionDenied => MicError::Denied,
        ErrorKind::DeviceUnavailable => MicError::NoDevice,
        ErrorKind::DeviceBusy => MicError::Busy,
        ErrorKind::OpenTimedOut => MicError::SlowStart,
        ErrorKind::NoAudio | ErrorKind::Stalled => MicError::NoSound,
        ErrorKind::DeviceLost => MicError::Disconnected,
        ErrorKind::StreamInvalidated => MicError::Changed,
        _ => MicError::Failed,
    }
}

/// Takes the pieces of a recording as it runs (for live words), until it returns false.
/// Called on the recorder's thread, so it must not wait.
pub type Feed = Box<dyn FnMut(Vec<i16>) -> bool + Send>;

/// Records like [`CollectingSink`] and publishes how loud each chunk is (one number;
/// for the indicator). With live words on, the samples also go to utter's own engine as
/// they come; nothing else leaves the recording.
struct LevelSink {
    inner: CollectingSink,
    level: Level,
    pieces: Pieces<Feed>,
}

impl Sink for LevelSink {
    fn process_chunk(&mut self, chunk: AudioChunk<'_>) {
        let real = chunk
            .valid_frames
            .saturating_mul(usize::from(chunk.channels));
        let samples = chunk.samples.get(..real).unwrap_or(chunk.samples);
        self.level.set(indicator::level(samples));
        self.pieces.push(samples);
        self.inner.process_chunk(chunk);
    }
}

impl Mic {
    /// Starts the thread; both callbacks hear of the current hold only.
    pub fn start(on_ready: OnReady, on_fail: OnFail) -> Mic {
        let (cmds, rx) = mpsc::channel();
        let hold = Arc::new(AtomicU64::new(0));
        let thread_hold = hold.clone();
        let level = Level::default();
        let name = Arc::new(Mutex::new(None));
        let opening = Arc::new(AtomicBool::new(false));
        let thread = Shared {
            level: level.clone(),
            name: name.clone(),
            opening: opening.clone(),
        };
        let _ = std::thread::Builder::new()
            .name("utter-mic".into())
            .spawn(move || run(rx, thread_hold, on_ready, on_fail, thread));
        Mic {
            cmds,
            hold,
            level,
            name,
            opening,
        }
    }

    /// The name of the mic last opened, or of the one that last failed.
    pub fn name(&self) -> Option<String> {
        self.name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The voice level of the current recording, 0..1 (0 when not recording).
    pub fn level(&self) -> Level {
        self.level.clone()
    }

    /// Opens the device and starts recording (returns at once, with the hold's number).
    /// `feed` gets the samples as they come too.
    pub fn open(&self, feed: Option<Feed>) -> u64 {
        let id = self.hold.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.cmds.send(Cmd::Open(id, feed));
        id
    }

    /// Stops and returns the samples, closing the device.
    pub fn stop(&self) -> Result<Vec<i16>, MicError> {
        let (tx, rx) = mpsc::channel();
        let _ = self.cmds.send(Cmd::Stop(tx));
        let result = rx
            .recv_timeout(STOP_WAIT)
            .unwrap_or_else(|_| Err(stop_timed_out(self.opening.load(Ordering::SeqCst))));
        self.hold.fetch_add(1, Ordering::SeqCst);
        result
    }

    /// Whether `hold` is the current hold (a failure for an older one is stale).
    pub fn is_current(&self, hold: u64) -> bool {
        self.hold.load(Ordering::SeqCst) == hold
    }

    /// Closes the device and drops the audio.
    pub fn discard(&self) {
        self.hold.fetch_add(1, Ordering::SeqCst);
        let _ = self.cmds.send(Cmd::Discard);
    }
}

/// What the mic thread shares with [`Mic`].
struct Shared {
    level: Level,
    name: Arc<Mutex<Option<String>>>,
    opening: Arc<AtomicBool>,
}

fn run(
    rx: mpsc::Receiver<Cmd>,
    hold: Arc<AtomicU64>,
    on_ready: OnReady,
    on_fail: OnFail,
    shared: Shared,
) {
    let Shared {
        level,
        name,
        opening,
    } = shared;
    let named = move |device: Option<&handy_recorder::InputDevice>| {
        *name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = device.map(|d| d.name.clone());
    };
    // Why the last open failed, for a stop that finds no recorder.
    let mut failed_open = None;
    let mut open: Option<Recorder<LevelSink>> = None;
    for cmd in rx {
        match cmd {
            Cmd::Open(id, feed) => {
                open = None;
                failed_open = None;
                // The old recorder is gone: start the new hold from silence.
                level.set(0.0);
                if hold.load(Ordering::SeqCst) != id {
                    level.set(0.0);
                    continue; // already stopped or discarded
                }
                let fail = on_fail.clone();
                let current = hold.clone();
                named(None); // a failure before the open says no older mic's name
                opening.store(true, Ordering::SeqCst);
                let opened =
                    Recorder::open_with_failure_handler(RecorderConfig::speech(), move |e| {
                        if current.load(Ordering::SeqCst) == id {
                            fail(id, mic_error(e.kind()));
                        }
                    });
                opening.store(false, Ordering::SeqCst);
                match &opened {
                    Ok(r) => named(Some(&r.info().device)),
                    Err(e) => named(e.device()),
                }
                match opened.and_then(|r| {
                    r.start(LevelSink {
                        inner: CollectingSink::new(),
                        level: level.clone(),
                        pieces: Pieces::new(feed),
                    })
                    .map(|()| r)
                    .map_err(Into::into)
                }) {
                    // Discarded while it opened: close it again at once.
                    Ok(r) if hold.load(Ordering::SeqCst) == id => {
                        open = Some(r);
                        on_ready(id);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        failed_open = Some(mic_error(e.kind()));
                        if hold.load(Ordering::SeqCst) == id {
                            on_fail(id, mic_error(e.kind()));
                        }
                    }
                }
            }
            Cmd::Stop(reply) => {
                let result = match open.take() {
                    Some(r) => r
                        .stop()
                        .map(|s| {
                            // Before the reply: the live words end after their last piece.
                            s.sink.pieces.finish();
                            to_i16(&s.sink.inner.into_samples())
                        })
                        .map_err(|e| mic_error(e.kind())),
                    None => Err(no_recorder(failed_open.take())),
                };
                level.set(0.0);
                let _ = reply.send(result);
            }
            Cmd::Discard => {
                open = None;
                level.set(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_while_the_mic_is_still_opening_says_so() {
        assert_eq!(stop_timed_out(true), MicError::SlowStart);
        assert_eq!(stop_timed_out(false), MicError::Failed);
        assert_eq!(no_recorder(Some(MicError::Busy)), MicError::Busy);
        assert_eq!(no_recorder(None), MicError::NoSound);
    }

    #[test]
    fn samples_are_scaled_and_clamped() {
        assert_eq!(
            to_i16(&[0.0, 1.0, -1.0, 2.0, -2.0]),
            vec![0, 32767, -32767, 32767, -32767]
        );
    }

    #[test]
    fn the_level_sink_keeps_every_sample_and_publishes_only_a_level() {
        let level = Level::default();
        let (tx, fed) = mpsc::channel();
        let mut sink = LevelSink {
            inner: CollectingSink::new(),
            level: level.clone(),
            pieces: Pieces::new(Some(Box::new(move |p| tx.send(p).is_ok()) as Feed)),
        };
        let loud = [0.5f32; 480];
        sink.process_chunk(AudioChunk {
            samples: &loud,
            sample_rate: 16_000,
            channels: 1,
            valid_frames: 480,
        });
        assert!(level.get() > 0.9, "{}", level.get());
        // The last chunk is padded with zeros: only real frames count.
        let mut tail = [0.0f32; 480];
        tail[..10].fill(0.031_623);
        sink.process_chunk(AudioChunk {
            samples: &tail,
            sample_rate: 16_000,
            channels: 1,
            valid_frames: 10,
        });
        assert!((level.get() - 0.5).abs() < 0.02, "{}", level.get());
        sink.pieces.finish();
        assert_eq!(fed.iter().flatten().count(), 490, "live words get the same");
        assert_eq!(sink.inner.into_samples().len(), 490);
    }

    #[test]
    fn recorder_errors_map_to_reasons() {
        for (kind, want) in [
            (ErrorKind::PermissionDenied, MicError::Denied),
            (ErrorKind::DeviceUnavailable, MicError::NoDevice),
            (ErrorKind::DeviceBusy, MicError::Busy),
            (ErrorKind::OpenTimedOut, MicError::SlowStart),
            (ErrorKind::NoAudio, MicError::NoSound),
            (ErrorKind::Stalled, MicError::NoSound),
            (ErrorKind::DeviceLost, MicError::Disconnected),
            (ErrorKind::StreamInvalidated, MicError::Changed),
            (ErrorKind::SinkStalled, MicError::Failed),
            (ErrorKind::Backend, MicError::Failed),
        ] {
            assert_eq!(mic_error(kind), want, "{kind:?}");
        }
    }
}
