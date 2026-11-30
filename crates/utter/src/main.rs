//! `utter`: local speech-to-text for the Mac.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "utter", version, about = "Local speech-to-text for the Mac")]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Runs as the daemon's speech worker (started by the daemon, not by people).
    #[command(hide = true)]
    Worker,
    /// Runs the daemon in the foreground (launchd starts it; `utter start` arrives later).
    #[command(hide = true)]
    Daemon,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Cmd::Worker) => run_worker(),
        Some(Cmd::Daemon) => run_daemon(),
        None => {
            eprintln!("utter: no command given; run `utter --help`");
            ExitCode::from(2)
        }
    }
}

/// The speech worker. The real engine arrives with the engine milestone.
fn run_worker() -> ExitCode {
    eprintln!("utter: this utter was built without a speech engine");
    ExitCode::from(2)
}

/// The daemon, in the foreground, until SIGTERM or SIGINT.
fn run_daemon() -> ExitCode {
    use utter_daemon::daemon::{DaemonOptions, control, run, wire_signals};
    use utter_daemon::supervisor::WorkerSpawn;

    let home = match utter_core::paths::UtterHome::resolve() {
        Ok(home) => home,
        Err(e) => {
            eprintln!("utter: {e}");
            return ExitCode::from(1);
        }
    };
    let program = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("utter: cannot find the utter program: {e}");
            return ExitCode::from(1);
        }
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("utter: cannot start: {e}");
            return ExitCode::from(1);
        }
    };
    runtime.block_on(async move {
        let (handle, ctl) = control();
        if let Err(e) = wire_signals(handle) {
            eprintln!("utter: cannot handle signals: {e}");
            return ExitCode::from(1);
        }
        let opts = DaemonOptions::new(
            home,
            WorkerSpawn {
                program,
                args: vec!["worker".into()],
            },
        );
        match run(opts, ctl).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("utter: {e}");
                ExitCode::from(1)
            }
        }
    })
}
