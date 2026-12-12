//! The microphone, through handy-recorder (plan C9), on its own thread: opening a device
//! can take seconds (Bluetooth), and the main thread must not wait for it. The device is
//! open only during a hold, so macOS's microphone indicator shows only then.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use handy_recorder::{CollectingSink, ErrorKind, Recorder, RecorderConfig};

use crate::dictation::MicError;

/// The longest the main thread waits for the samples at the end of a hold.
const STOP_WAIT: Duration = Duration::from_secs(2);

enum Cmd {
    Open(u64),
    Stop(mpsc::Sender<Result<Vec<i16>, MicError>>),
    Discard,
}

/// Where failures go: the hold's number and why.
pub type OnFail = Arc<dyn Fn(u64, MicError) + Send + Sync>;

/// The microphone thread.
pub struct Mic {
    cmds: mpsc::Sender<Cmd>,
    hold: Arc<AtomicU64>,
}

impl std::fmt::Debug for Mic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Mic")
    }
}

fn mic_error(kind: ErrorKind) -> MicError {
    match kind {
        ErrorKind::PermissionDenied => MicError::Denied,
        ErrorKind::DeviceUnavailable => MicError::NoDevice,
        _ => MicError::Lost,
    }
}

/// -1.0..=1.0 to 16-bit.
fn to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)
        .collect()
}

impl Mic {
    /// Starts the thread; `on_fail` hears failures of the current hold only.
    pub fn start(on_fail: OnFail) -> Mic {
        let (cmds, rx) = mpsc::channel();
        let hold = Arc::new(AtomicU64::new(0));
        let thread_hold = hold.clone();
        let _ = std::thread::Builder::new()
            .name("utter-mic".into())
            .spawn(move || run(rx, thread_hold, on_fail));
        Mic { cmds, hold }
    }

    /// Opens the device and starts recording (returns at once).
    pub fn open(&self) {
        let id = self.hold.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.cmds.send(Cmd::Open(id));
    }

    /// Stops and returns the samples, closing the device.
    pub fn stop(&self) -> Result<Vec<i16>, MicError> {
        let (tx, rx) = mpsc::channel();
        let _ = self.cmds.send(Cmd::Stop(tx));
        let result = rx.recv_timeout(STOP_WAIT).unwrap_or(Err(MicError::Lost));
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

fn run(rx: mpsc::Receiver<Cmd>, hold: Arc<AtomicU64>, on_fail: OnFail) {
    let mut open: Option<Recorder<CollectingSink>> = None;
    for cmd in rx {
        match cmd {
            Cmd::Open(id) => {
                open = None;
                if hold.load(Ordering::SeqCst) != id {
                    continue; // already stopped or discarded
                }
                let fail = on_fail.clone();
                let current = hold.clone();
                let opened =
                    Recorder::open_with_failure_handler(RecorderConfig::speech(), move |e| {
                        if current.load(Ordering::SeqCst) == id {
                            fail(id, mic_error(e.kind()));
                        }
                    });
                match opened.and_then(|r| {
                    r.start(CollectingSink::new())
                        .map(|()| r)
                        .map_err(Into::into)
                }) {
                    // Discarded while it opened: close it again at once.
                    Ok(r) if hold.load(Ordering::SeqCst) == id => open = Some(r),
                    Ok(_) => {}
                    Err(e) => {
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
                        .map(|s| to_i16(&s.sink.into_samples()))
                        .map_err(|e| mic_error(e.kind())),
                    None => Err(MicError::Lost),
                };
                let _ = reply.send(result);
            }
            Cmd::Discard => open = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_scaled_and_clamped() {
        assert_eq!(
            to_i16(&[0.0, 1.0, -1.0, 2.0, -2.0]),
            vec![0, 32767, -32767, 32767, -32767]
        );
    }

    #[test]
    fn recorder_errors_map_to_reasons() {
        assert_eq!(mic_error(ErrorKind::PermissionDenied), MicError::Denied);
        assert_eq!(mic_error(ErrorKind::DeviceUnavailable), MicError::NoDevice);
        assert_eq!(mic_error(ErrorKind::DeviceLost), MicError::Lost);
    }
}
