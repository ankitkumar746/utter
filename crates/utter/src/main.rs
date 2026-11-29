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
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Cmd::Worker) => run_worker(),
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
