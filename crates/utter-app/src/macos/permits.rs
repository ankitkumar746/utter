//! `utter permissions-helper`: utter.app opened for a moment by `utter setup`, so that
//! macOS shows its permission windows for utter (not for Terminal) and reports what a
//! freshly started utter would have. Never records anything.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::permissions::write_check;

/// The longest the microphone stays open waiting for macOS's window to be answered.
const MIC_ANSWER: Duration = Duration::from_secs(30);
/// How long the asking process stays, so macOS's window is not tied to a process that
/// has already gone (shorter than a person takes to reach System Settings).
const LINGER: Duration = Duration::from_secs(3);

/// What setup wants from this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// macOS's Input Monitoring window.
    InputMonitoring,
    /// macOS's Accessibility window ("control this computer").
    Accessibility,
    /// macOS's microphone window; returns once answered.
    Microphone,
    /// Only report the three grants.
    Check,
}

/// Runs one helper request. `Check` writes the grants for `nonce` into `state_dir`.
pub fn run(ask: Ask, state_dir: &Path, nonce: &str) -> std::io::Result<()> {
    match ask {
        Ask::InputMonitoring => {
            objc2_core_graphics::CGRequestListenEventAccess();
            std::thread::sleep(LINGER);
        }
        Ask::Accessibility => {
            objc2_core_graphics::CGRequestPostEventAccess();
            std::thread::sleep(LINGER);
        }
        Ask::Microphone => ask_microphone(),
        Ask::Check => write_check(state_dir, nonce, &super::dictation::granted())?,
    }
    Ok(())
}

/// Notes whether real sound arrived (macOS sends silence until the microphone is
/// allowed); keeps no samples.
struct Heard(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl handy_recorder::Sink for Heard {
    fn process_chunk(&mut self, chunk: handy_recorder::AudioChunk<'_>) {
        if !chunk.is_digital_silence() {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Opens the microphone only to make macOS ask, and closes it as soon as sound arrives
/// (allowed) or after [`MIC_ANSWER`]. No sample is kept or read.
fn ask_microphone() {
    use handy_recorder::Permission;
    use std::sync::atomic::{AtomicBool, Ordering};
    if handy_recorder::permission_status() != Permission::NotDetermined {
        return;
    }
    let heard = std::sync::Arc::new(AtomicBool::new(false));
    let recorder = handy_recorder::Recorder::open_with_failure_handler(
        handy_recorder::RecorderConfig::speech(),
        |_| {},
    );
    let started = recorder.and_then(|r| {
        r.start(Heard(heard.clone()))
            .map(|()| r)
            .map_err(Into::into)
    });
    let deadline = Instant::now() + MIC_ANSWER;
    while !heard.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(started);
}
