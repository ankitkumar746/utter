//! Test-only daemon: the real daemon with the fake worker, for tests that need real
//! signals. Never installed. Usage: `utter-test-daemon <home>`.

use std::process::ExitCode;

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
        match run(opts, ctl).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("utter-test-daemon: {e}");
                ExitCode::from(1)
            }
        }
    })
}
