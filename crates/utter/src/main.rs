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

/// The speech worker: the real engine behind the daemon's pipe.
fn run_worker() -> ExitCode {
    utter_daemon::worker::worker_main(utter_engine::transcribe_cpp::TranscribeCpp::new)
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
        let mut opts = DaemonOptions::new(
            home,
            WorkerSpawn {
                program,
                args: vec!["worker".into()],
            },
        );
        opts.selftest = Some(std::sync::Arc::new(self_test_clips()));
        match run(opts, ctl).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("utter: {e}");
                ExitCode::from(1)
            }
        }
    })
}

/// The self-test's built-in clips: LibriSpeech dev-clean excerpts (CC BY 4.0; see
/// THIRD-PARTY-NOTICES.md).
fn self_test_clips() -> utter_daemon::selftest::Clips {
    use utter_daemon::selftest::{Clip, Clips};
    Clips {
        short: Clip {
            wav: std::sync::Arc::from(&include_bytes!("../assets/selftest/short.wav")[..]),
            text: include_str!("../assets/selftest/short.txt")
                .trim()
                .to_owned(),
        },
        long: Clip {
            wav: std::sync::Arc::from(&include_bytes!("../assets/selftest/long.wav")[..]),
            text: include_str!("../assets/selftest/long.txt")
                .trim()
                .to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn built_in_self_test_clips_make_jobs() {
        let clips = super::self_test_clips();
        let jobs = utter_daemon::selftest::jobs(&clips).expect("usable clips");
        assert_eq!(jobs.len(), 2);
        let short_s = jobs[0].pcm.len() / 32_000;
        let long_s = jobs[1].pcm.len() / 32_000;
        assert!((9..=11).contains(&short_s), "{short_s}");
        assert!(
            (295..=320).contains(&long_s),
            "the long run is about 5 minutes: {long_s}"
        );
        assert!(clips.short.text.split_whitespace().count() > 10);
    }
}
