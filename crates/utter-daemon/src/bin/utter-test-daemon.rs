//! Test-only daemon: the real daemon with the fake worker, for tests that need real
//! signals. Never installed. Usage: `utter-test-daemon <home>`.

use std::process::ExitCode;

use utter_core::models::{Entry, Kind};
use utter_core::paths::UtterHome;
use utter_daemon::daemon::{DaemonOptions, control, run, wire_signals};
use utter_daemon::supervisor::WorkerSpawn;

fn main() -> ExitCode {
    let Some(home) = std::env::args_os().nth(1) else {
        eprintln!("usage: utter-test-daemon <home>");
        return ExitCode::from(2);
    };
    let worker = std::env::current_exe()
        .map(|p| p.with_file_name("utter-fake-worker"))
        .unwrap_or_default();
    let Ok(runtime) = tokio::runtime::Runtime::new() else {
        return ExitCode::from(1);
    };
    runtime.block_on(async move {
        let (handle, ctl) = control();
        if wire_signals(handle).is_err() {
            return ExitCode::from(1);
        }
        let mut opts = DaemonOptions::new(
            UtterHome::at(home),
            WorkerSpawn {
                program: worker,
                args: vec![],
            },
        );
        opts.poll = std::time::Duration::from_millis(200);
        opts.models = vec![test_entry("ok", Kind::Speech)];
        opts.engine = "test-engine";
        opts.notifier = utter_daemon::notify::Notifier::Off;
        match run(opts, ctl).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("utter-test-daemon: {e}");
                ExitCode::from(1)
            }
        }
    })
}

/// The tests' model `ok`: a file holding `fake`, verified by the test before it starts
/// this daemon.
fn test_entry(id: &'static str, kind: Kind) -> Entry {
    Entry {
        id,
        kind,
        name: "Test",
        about: "Test",
        file: "ok.gguf",
        repo: "r/m",
        commit: "0123456789abcdef0123456789abcdef01234567",
        path: "ok.gguf",
        size: 4,
        sha256: "b5d54c39e66671c9731b9f471e585d8262cd4f54963f0c93082d8dcf334d4c78",
        licence: "Test",
        licence_url: "https://example.com",
        languages: &["en"],
        hints: true,
        live: false,
        silence: None,
        needs_silence: false,
        on_cpu: false,
        in_setup: true,
        memory_mb: 1,
        graphics_mb: 0,
        engines: &["test-engine"],
        words_wrong_per_mille: None,
    }
}
