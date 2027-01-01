//! `utter`: local speech-to-text for the Mac.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod audio_file;
mod client;
mod clients_cmd;
mod cmd;
mod config_cmd;
mod doctor_cmd;
mod history_cmd;
mod log_cmd;
mod look;
mod models_cmd;
mod peer;
mod permits;
mod running;
mod sandbox_probe;
mod service;
mod setup_cmd;
mod summary;
mod transcribe_cmd;
mod webm;
mod window_cmd;

#[derive(Debug, Parser)]
#[command(name = "utter", version = utter_core::VERSION_LINE, about = "Local speech-to-text for the Mac")]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Runs as the daemon's speech worker (started by the daemon, not by people).
    #[command(hide = true)]
    Worker {
        /// Try what the sandbox must refuse, and report (`utter doctor`, tests).
        #[arg(long, hide = true)]
        sandbox_probe: bool,
    },
    /// utter.app opened by `utter setup` to ask macOS for a permission (not for people).
    #[command(hide = true)]
    PermissionsHelper {
        /// input-monitoring, accessibility, microphone or check.
        #[arg(long)]
        ask: String,
        /// Tags the check result for the setup that asked.
        #[arg(long)]
        nonce: String,
    },
    /// utter's window: its settings, state, models, permissions and history.
    #[command(hide = true)]
    Window {
        /// Light or dark, whatever the Mac uses.
        #[arg(long)]
        appearance: Option<WindowAppearance>,
        /// The page to show.
        #[arg(long)]
        page: Option<WindowPage>,
        /// Only pretend, starting in this state (development). Needs `UTTER_HOME` set to a
        /// scratch folder: the settings in it are real; nothing else is.
        #[arg(long, num_args = 0..=1, default_missing_value = "running")]
        pretend: Option<WindowState>,
        /// Open the uninstall sheet.
        #[arg(long)]
        uninstall: bool,
        /// Open the sheet with the steps that let utter paste.
        #[arg(long, conflicts_with = "uninstall")]
        paste_steps: bool,
        /// Draw the box that stands beside System Settings, for `--snapshot` (development).
        #[arg(long, requires = "snapshot")]
        guide: Option<WindowGuide>,
        /// Make the window as high as its page, so nothing has to scroll.
        #[arg(long)]
        whole: bool,
        /// Write a picture of the window (or of its sheet) to this new PNG file, then end.
        /// Nothing comes on screen. Only with `--pretend`: the real window may show
        /// dictations.
        #[arg(long, value_name = "FILE", requires = "pretend")]
        snapshot: Option<std::path::PathBuf>,
    },
    /// The small window that offers to let utter paste in one more app (started by the
    /// daemon, not by people).
    #[command(hide = true)]
    PasteOffer {
        /// The app's name.
        #[arg(long)]
        app: String,
        /// The second and last time for this app.
        #[arg(long)]
        last: bool,
        /// utter could paste there before.
        #[arg(long, conflicts_with = "last")]
        again: bool,
    },
    /// Runs the daemon in the foreground (the login service starts it this way).
    #[command(hide = true)]
    Daemon {
        /// Started by utter's login service (written into its launchd plist).
        #[arg(long)]
        launchd: bool,
        /// Headless: no menu bar icon, no key listener, no microphone (debugging).
        #[arg(long)]
        headless: bool,
    },
    /// Starts utter now (start at login stays as it is).
    Start,
    /// Stops utter now (a job in progress gets up to 15 s); it starts again at login if
    /// login start is on.
    Stop {
        /// Stop at once, dropping a dictation or job in progress.
        #[arg(long)]
        force: bool,
    },
    /// Makes utter start at login from now on, and starts it now.
    Enable,
    /// Stops utter starting at login (a running utter keeps running).
    Disable,
    /// Restarts utter (puts a newly installed utter to use).
    Restart,
    /// Stops the running job and unloads the model.
    Cancel,
    /// Installs, removes or shows the login service.
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// First-run guide: checks the Mac, creates utter's folders and its token, offers the
    /// model download, and starts utter at login. Asks before each step.
    Setup {
        /// Answer yes to every step (a model licence is still only accepted at a
        /// terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Removes utter from this Mac: the login service, its permissions, the app, this
    /// command, and `~/.utter` with your models, settings and recordings. Asks first.
    Uninstall {
        /// Do not ask (the signing keychain is kept).
        #[arg(long)]
        yes: bool,
    },
    /// Checks utter's folders, settings, model file, service and memory, and says how to
    /// fix what it finds.
    Doctor {
        /// Print the findings as JSON.
        #[arg(long)]
        json: bool,
        /// Remove leftover temporary token files.
        #[arg(long)]
        fix: bool,
        /// Also load the model here and transcribe a built-in clip, showing the
        /// engine's own messages (refused while utter has its model loaded).
        #[arg(long, conflicts_with = "json")]
        engine: bool,
    },
    /// Shows whether utter is running, its state, model, memory and speed.
    Status {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Writes down what is said in a sound or video file of any length (M4A, MP3, FLAC,
    /// OGG, Opus, WAV, AIFF, MP4, MOV, WebM, MKV), through the running utter.
    Transcribe {
        /// The file.
        file: std::path::PathBuf,
        /// Save the text in this new file instead of printing it.
        #[arg(short, long, value_name = "FILE")]
        output: Option<std::path::PathBuf>,
        /// Language code, such as `en`.
        #[arg(long)]
        lang: Option<String>,
        /// Do not trim silence for this file.
        #[arg(long)]
        no_trim: bool,
        /// Accepted for older scripts; changes nothing (utter never keeps recordings sent by
        /// `utter transcribe`).
        #[arg(long)]
        no_keep: bool,
        /// Print the whole reply as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Shows utter's log (newest last).
    Log {
        /// How many lines to show.
        #[arg(long, default_value_t = 20)]
        tail: usize,
        /// Keep showing new lines as they come (Ctrl-C to stop).
        #[arg(short, long)]
        follow: bool,
        /// The raw JSON lines.
        #[arg(long)]
        json: bool,
    },
    /// Reads and changes settings (`~/.utter/config.toml`).
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Lists or deletes the recordings utter kept.
    History {
        #[command(subcommand)]
        cmd: HistoryCmd,
    },
    /// Manages the apps allowed to use utter (one token each).
    Clients {
        #[command(subcommand)]
        cmd: ClientsCmd,
    },
    /// Lists, downloads, activates and removes speech models.
    Models {
        #[command(subcommand)]
        cmd: ModelsCmd,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum WindowAppearance {
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum WindowGuide {
    Keys,
    Paste,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum WindowPage {
    General,
    Dictation,
    Recordings,
    Model,
    Privacy,
    About,
    Advanced,
    /// The first-run setup, even if it was done before.
    Setup,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum WindowState {
    Running,
    Restarting,
    Trouble,
    Problems,
    Asking,
    Newest,
    NoAnswer,
    NewVersion,
    Downloading,
    Stopped,
    NothingYet,
    Checking,
    SetupWelcome,
    SetupPermissions,
    SetupWaiting,
    SetupPaste,
    SetupPasteOld,
    SetupAllowed,
    SetupSkipped,
    SetupLater,
    SetupModel,
    SetupOtherModel,
    SetupDownloading,
    SetupDownloaded,
    SetupChecking,
    SetupCheckingLong,
    SetupTry,
    SetupTryCopies,
    SetupWorked,
    RecordingReady,
    RecordingRunning,
    RecordingStopped,
    RecordingCancelled,
    RecordingDone,
    RecordingNotSaved,
    Removing,
    Removed,
    RemovedPartly,
}

#[derive(Debug, Subcommand)]
enum ServiceCmd {
    /// The same as `utter enable`.
    Install,
    /// The same as `utter disable`.
    Uninstall,
    /// Points an installed login service at this program without starting it (used by
    /// `scripts/bundle.sh`).
    #[command(hide = true)]
    Refresh,
    /// Waits until utter has checked its speech model, at most half a minute; exits with 3
    /// if that is not done by then, with 4 if utter does not run, with 1 if it cannot
    /// transcribe (used by `install.sh`).
    #[command(hide = true)]
    AwaitModel,
    /// Shows whether utter starts at login and whether it is running.
    Status {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCmd {
    /// Prints one setting's value.
    Get {
        /// The setting, such as `keep_recordings`.
        key: String,
    },
    /// Changes one setting; the running utter applies it within 2 seconds.
    Set {
        /// The setting.
        key: String,
        /// The new value.
        value: String,
    },
    /// Lists every setting and its value.
    List {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum HistoryCmd {
    /// Lists the kept recordings, oldest first.
    List {
        /// Machine-readable output, with the full text.
        #[arg(long)]
        json: bool,
    },
    /// Deletes every kept recording and its text.
    Clear {
        /// Do not ask first.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ClientsCmd {
    /// Adds an app and makes its token file.
    Add {
        /// The app's name: lower-case letters, digits and `-`.
        name: String,
        /// How long its requests may wait for their turn, in seconds (0 to 120; default 10).
        #[arg(long, value_name = "SECONDS")]
        wait: Option<u32>,
    },
    /// Changes how long an app's requests may wait for their turn.
    Set {
        /// The app's name.
        name: String,
        /// Seconds, 0 to 120 (0 = answer "busy" at once).
        #[arg(long, value_name = "SECONDS")]
        wait: u32,
    },
    /// Lists the apps.
    List {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Removes an app's token; utter refuses it from then on.
    Revoke {
        /// The app's name.
        name: String,
        /// Needed to revoke `cli`, the `utter` command's own token.
        #[arg(long)]
        force: bool,
    },
    /// Gives an app a new token; the old one stops working.
    Rotate {
        /// The app's name.
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum ModelsCmd {
    /// Every model utter knows, with size, memory need, licence and status.
    List {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Downloads and verifies a model, with the silence detector.
    Download {
        /// The model ID (see `utter models list`); required.
        id: Option<String>,
        /// Accept the model's licence without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Makes a downloaded model the active one.
    Use {
        /// The model ID.
        id: String,
    },
    /// Deletes a downloaded model (not the active one).
    Remove {
        /// The model ID.
        id: String,
    },
}

fn main() -> ExitCode {
    let started = std::time::Instant::now();
    let cli = Cli::parse();
    match cli.command {
        Some(Cmd::Worker {
            sandbox_probe: true,
        }) => {
            let (mut input, mut out) = (std::io::stdin(), std::io::stdout());
            ExitCode::from(sandbox_probe::run(&mut input, &mut out).unwrap_or(1))
        }
        Some(Cmd::Worker { .. }) => run_worker(),
        Some(Cmd::PermissionsHelper { ask, nonce }) => permissions_helper(&ask, &nonce),
        Some(Cmd::Window {
            appearance,
            page,
            pretend,
            uninstall,
            paste_steps,
            guide,
            whole,
            snapshot,
        }) => run(|home, _| {
            use utter_app::macos::window::{Appearance, Options, SheetKind};
            use utter_app::window::{Permission, Section, trial::Pretend};
            let options = Options {
                appearance: appearance.map(|a| match a {
                    WindowAppearance::Light => Appearance::Light,
                    WindowAppearance::Dark => Appearance::Dark,
                }),
                page: page.and_then(|page| match page {
                    WindowPage::General => Some(Section::General),
                    WindowPage::Dictation => Some(Section::Dictation),
                    WindowPage::Recordings => Some(Section::Recordings),
                    WindowPage::Model => Some(Section::Model),
                    WindowPage::Privacy => Some(Section::Privacy),
                    WindowPage::About => Some(Section::About),
                    WindowPage::Advanced => Some(Section::Advanced),
                    WindowPage::Setup => None,
                }),
                sheet: match (uninstall, paste_steps) {
                    (true, _) => Some(SheetKind::Uninstall),
                    (_, true) => Some(SheetKind::PasteSteps),
                    _ => None,
                },
                guide: guide.map(|guide| match guide {
                    WindowGuide::Keys => Permission::Keys,
                    WindowGuide::Paste => Permission::Paste,
                }),
                whole,
                snapshot,
                ..window_options(home, started)
            };
            let pretend = pretend.map(|p| match p {
                WindowState::Running => Pretend::Running,
                WindowState::Restarting => Pretend::Restarting,
                WindowState::Trouble => Pretend::Trouble,
                WindowState::Problems => Pretend::Problems,
                WindowState::Asking => Pretend::Asking,
                WindowState::Newest => Pretend::Newest,
                WindowState::NoAnswer => Pretend::NoAnswer,
                WindowState::NewVersion => Pretend::NewVersion,
                WindowState::Downloading => Pretend::Downloading,
                WindowState::Stopped => Pretend::Stopped,
                WindowState::NothingYet => Pretend::NothingYet,
                WindowState::Checking => Pretend::Checking,
                WindowState::SetupWelcome => Pretend::SetupWelcome,
                WindowState::SetupPermissions => Pretend::SetupPermissions,
                WindowState::SetupWaiting => Pretend::SetupWaiting,
                WindowState::SetupPaste => Pretend::SetupPaste,
                WindowState::SetupPasteOld => Pretend::SetupPasteOld,
                WindowState::SetupAllowed => Pretend::SetupAllowed,
                WindowState::SetupSkipped => Pretend::SetupSkipped,
                WindowState::SetupLater => Pretend::SetupLater,
                WindowState::SetupModel => Pretend::SetupModel,
                WindowState::SetupOtherModel => Pretend::SetupOtherModel,
                WindowState::SetupDownloading => Pretend::SetupDownloading,
                WindowState::SetupDownloaded => Pretend::SetupDownloaded,
                WindowState::SetupChecking => Pretend::SetupChecking,
                WindowState::SetupCheckingLong => Pretend::SetupCheckingLong,
                WindowState::SetupTry => Pretend::SetupTry,
                WindowState::SetupTryCopies => Pretend::SetupTryCopies,
                WindowState::SetupWorked => Pretend::SetupWorked,
                WindowState::RecordingReady => Pretend::RecordingReady,
                WindowState::RecordingRunning => Pretend::RecordingRunning,
                WindowState::RecordingStopped => Pretend::RecordingStopped,
                WindowState::RecordingCancelled => Pretend::RecordingCancelled,
                WindowState::RecordingDone => Pretend::RecordingDone,
                WindowState::RecordingNotSaved => Pretend::RecordingNotSaved,
                WindowState::Removing => Pretend::Removing,
                WindowState::Removed => Pretend::Removed,
                WindowState::RemovedPartly => Pretend::RemovedPartly,
            });
            let setup = matches!(page, Some(WindowPage::Setup));
            // Setup's page is a pretended state of its own.
            let pretend = pretend.map(|p| match p {
                Pretend::Running if setup => Pretend::SetupWelcome,
                p => p,
            });
            open_window(home, pretend, setup, options)
        }),
        Some(Cmd::PasteOffer { app, last, again }) => paste_offer(&app, last, again),
        Some(Cmd::Daemon { launchd, headless }) => run_daemon(launchd, headless),
        Some(Cmd::Models { cmd }) => run_models(cmd),
        Some(Cmd::Log { tail, follow, json }) => {
            run(|home, io| log_cmd::log(home, tail, follow, json, io, &|| false))
        }
        Some(Cmd::Start) => with_service(|svc, io| svc.start(io)),
        Some(Cmd::Stop { force: false }) => with_service(|svc, io| svc.stop(io)),
        Some(Cmd::Stop { force: true }) => with_service(|svc, io| svc.stop_force(io)),
        Some(Cmd::Enable) => with_service(|svc, io| svc.enable(io)),
        Some(Cmd::Disable) => with_service(|svc, io| svc.disable(io)),
        Some(Cmd::Restart) => with_service(|svc, io| svc.restart(io)),
        Some(Cmd::Cancel) => with_service(|svc, io| svc.cancel(io)),
        Some(Cmd::Service {
            cmd: ServiceCmd::Status { json },
        }) => status(json),
        Some(Cmd::Uninstall { yes }) => uninstall(yes),
        Some(Cmd::Service {
            cmd: ServiceCmd::Refresh,
        }) => refresh_service(),
        Some(Cmd::Service {
            cmd: ServiceCmd::AwaitModel,
        }) => await_model(),
        Some(Cmd::Service { cmd }) => with_service(|svc, io| match cmd {
            ServiceCmd::Install => svc.install(io),
            ServiceCmd::Uninstall => svc.uninstall(io),
            // Answered above.
            ServiceCmd::Refresh | ServiceCmd::AwaitModel | ServiceCmd::Status { .. } => Ok(()),
        }),
        Some(Cmd::Config { cmd }) => run(|home, io| match cmd {
            ConfigCmd::Get { key } => config_cmd::get(home, &key, io),
            ConfigCmd::Set { key, value } => {
                config_cmd::set(home, utter_core::models::LIST, &key, &value, io)
            }
            ConfigCmd::List { json } => config_cmd::list(home, io, json),
        }),
        Some(Cmd::History { cmd }) => run(|home, io| match cmd {
            HistoryCmd::List { json } => history_cmd::list(home, io, json),
            HistoryCmd::Clear { yes } => {
                use std::io::IsTerminal;
                let stdin = std::io::stdin();
                let interactive = stdin.is_terminal() && std::io::stderr().is_terminal();
                history_cmd::clear(home, yes, interactive, &mut stdin.lock(), io)
            }
        }),
        Some(Cmd::Clients { cmd }) => run(|home, io| match cmd {
            ClientsCmd::Add { name, wait } => clients_cmd::add(home, &name, wait, io),
            ClientsCmd::Set { name, wait } => clients_cmd::set(home, &name, wait, io),
            ClientsCmd::List { json } => clients_cmd::list(home, io, json),
            ClientsCmd::Revoke { name, force } => clients_cmd::revoke(home, &name, force, io),
            ClientsCmd::Rotate { name } => clients_cmd::rotate(home, &name, io),
        }),
        Some(Cmd::Setup { yes }) => run_setup(yes),
        // Doctor reports an unsafe home as a finding rather than refusing to look.
        Some(Cmd::Doctor { json, fix, engine }) => run_unchecked(|home, io| {
            let d = doctor_for(home, fix)?;
            let findings = doctor_cmd::check(&d, io.err);
            let checked = doctor_cmd::report(&findings, io, json);
            if engine {
                writeln!(io.out)?;
                if !doctor_cmd::model_ok(&findings) {
                    return Err(cmd::CmdError(
                        "--engine skipped: the model check above did not pass".into(),
                    ));
                }
                let mut real = utter_engine::real::Real::new();
                doctor_cmd::engine_check(&d, &mut real, &self_test_clips().short, io)?;
            }
            checked
        }),
        Some(Cmd::Status { json }) => status(json),
        Some(Cmd::Transcribe {
            file,
            output,
            lang,
            no_trim,
            no_keep,
            json,
        }) => run(|home, io| {
            use std::io::IsTerminal;
            let client = client::Client::for_home(home);
            let notes = std::io::stderr().is_terminal();
            let opts = transcribe_cmd::Opts {
                stop: transcribe_cmd::stop_on_ctrl_c(notes)?,
                show: transcribe_cmd::Show::pick(
                    notes,
                    std::io::stdout().is_terminal() && output.is_none() && !json,
                ),
                output,
                lang,
                no_trim,
                no_keep,
                patient: false,
                json,
            };
            let done = transcribe_cmd::transcribe(&client, &file, &opts, io);
            if opts.stop.load(std::sync::atomic::Ordering::Relaxed) {
                return transcribe_cmd::end_by_ctrl_c(done, io);
            }
            done
        }),
        None => {
            let facts = utter_app::handover::Facts {
                daemon_cmd: false,
                launchd_flag: false,
                headless: false,
                default_home: default_home(),
                opened_as_app: opened_as_app(),
                window_server: false,
            };
            if utter_app::handover::decide(facts) == utter_app::handover::Start::OpenWindow {
                // Finder or System Settings opened utter.app (while utter runs, macOS tells
                // that one instead, see utter_app::macos::reopen). Nobody sees this process's
                // output, so a failure is a notification.
                let no_window = |cmd::CmdError(e)| {
                    cmd::CmdError(format!("utter could not open its window: {e}"))
                };
                let result = home().map_err(no_window).and_then(|home| {
                    let options = window_options(&home, started);
                    let mut daemon =
                        window_cmd::RealDaemon::new(home.clone(), window_cmd::Mac, false);
                    daemon.start_if_stopped();
                    if utter_app::macos::window::show_open() {
                        // That window did not start utter, so it cannot say what went wrong.
                        return daemon.last_failure().map_or(Ok(()), |text| {
                            Err(cmd::CmdError(format!("utter could not start: {text}")))
                        });
                    }
                    utter_app::macos::window::run(daemon, options)
                        .map_err(|e| no_window(cmd::CmdError(e)))
                });
                if let Err(cmd::CmdError(text)) = &result {
                    utter_daemon::notify::Notifier::Osascript.show(text, None);
                }
                finish(result)
            } else {
                eprintln!("utter: no command given; run `utter --help`");
                ExitCode::from(2)
            }
        }
    }
}

/// utter's home; an existing one must be safe (a fresh Mac has none yet).
fn home() -> Result<utter_core::paths::UtterHome, cmd::CmdError> {
    let home = utter_core::paths::UtterHome::resolve()?;
    if home.root().exists() {
        home.check()?;
    }
    Ok(home)
}

/// Like [`run`], for a home that may be unsafe (`utter doctor` reports it).
fn run_unchecked(
    f: impl FnOnce(&utter_core::paths::UtterHome, &mut cmd::Out<'_>) -> Result<(), cmd::CmdError>,
) -> ExitCode {
    let result = utter_core::paths::UtterHome::resolve()
        .map_err(cmd::CmdError::from)
        .and_then(|home| {
            let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
            f(
                &home,
                &mut cmd::Out {
                    out: &mut out,
                    err: &mut err,
                },
            )
        });
    finish(result)
}

/// Runs a command with the home, stdout and stderr; prints its error and sets the exit
/// code.
fn run(
    f: impl FnOnce(&utter_core::paths::UtterHome, &mut cmd::Out<'_>) -> Result<(), cmd::CmdError>,
) -> ExitCode {
    let result = home().and_then(|home| {
        let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
        f(
            &home,
            &mut cmd::Out {
                out: &mut out,
                err: &mut err,
            },
        )
    });
    finish(result)
}

/// What `utter doctor` looks at on this Mac.
fn doctor_for(
    home: &utter_core::paths::UtterHome,
    fix: bool,
) -> Result<doctor_cmd::Doctor<'_>, cmd::CmdError> {
    let service = match service::require_default_home(home) {
        Err(_) => service::ServiceView::NotForThisHome,
        Ok(()) => service_parts()?.service(home).view()?,
    };
    Ok(doctor_cmd::Doctor {
        home,
        list: utter_core::models::LIST,
        engine: utter_engine::ENGINE_VERSION,
        service,
        pressure: utter_daemon::memory::pressure().as_str(),
        fix,
        sandbox: std::env::current_exe()
            .ok()
            .map(|exe| utter_daemon::sandbox::Setup::new(exe, home.models_dir())),
    })
}

/// How the window opens when nothing special is asked for.
fn window_options(
    home: &utter_core::paths::UtterHome,
    started: std::time::Instant,
) -> utter_app::macos::window::Options {
    utter_app::macos::window::Options {
        file: home.config_file(),
        appearance: None,
        page: None,
        sheet: None,
        guide: None,
        whole: false,
        snapshot: None,
        started,
    }
}

/// `utter window`. With `pretend` it works on a scratch home only, so it can never change
/// the user's settings, and its daemon only pretends. Otherwise it opens with setup if utter
/// was never set up, or if `setup` asks for that.
fn open_window(
    home: &utter_core::paths::UtterHome,
    pretend: Option<utter_app::window::trial::Pretend>,
    setup: bool,
    options: utter_app::macos::window::Options,
) -> Result<(), cmd::CmdError> {
    use utter_app::window::trial::TrialDaemon;
    let Some(pretend) = pretend else {
        if setup {
            // One that is open shows the settings, perhaps those of the version before.
            utter_app::macos::window::close_open();
        }
        let daemon = window_cmd::RealDaemon::new(home.clone(), window_cmd::Mac, setup);
        return utter_app::macos::window::run(daemon, options).map_err(cmd::CmdError);
    };
    let real = std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".utter"));
    if !scratch_home(home.root(), real.as_deref()) {
        return Err(cmd::CmdError(
            "`--pretend` needs UTTER_HOME set to an existing folder that is not your real one"
                .into(),
        ));
    }
    let daemon = TrialDaemon::pretending(pretend).with_settings(home.config_file());
    utter_app::macos::window::run(daemon, options).map_err(cmd::CmdError)
}

/// Whether `root` is an existing folder other than (and not inside) `real`, links resolved.
fn scratch_home(root: &std::path::Path, real: Option<&std::path::Path>) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else {
        return false;
    };
    real.is_some_and(|real| {
        let real = std::fs::canonicalize(real).unwrap_or_else(|_| real.to_path_buf());
        !root.starts_with(real)
    })
}

/// What a [`service::Service`] needs besides the home.
struct ServiceParts {
    plist: std::path::PathBuf,
    program: std::path::PathBuf,
}

impl ServiceParts {
    fn service<'a>(&self, home: &'a utter_core::paths::UtterHome) -> service::Service<'a> {
        service::Service {
            home,
            plist: self.plist.clone(),
            session_plist: home.state_dir().join(format!("{}.plist", service::LABEL)),
            program: self.program.clone(),
            uid: rustix::process::getuid().as_raw(),
            launchd: &service::RealLaunchd,
            signature: &service::Codesign,
            start_wait: service::START_WAIT,
        }
    }
}

fn service_parts() -> Result<ServiceParts, cmd::CmdError> {
    let user_home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| cmd::CmdError("HOME is not set".into()))?;
    let program = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| cmd::CmdError(format!("cannot find the utter program: {e}")))?;
    Ok(ServiceParts {
        plist: user_home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", service::LABEL)),
        program,
    })
}

/// Runs a service command for the default home with the real launchctl.
fn with_service(
    f: impl FnOnce(&service::Service<'_>, &mut cmd::Out<'_>) -> Result<(), cmd::CmdError>,
) -> ExitCode {
    run(|home, io| on_service(home, |svc| f(svc, io)))
}

fn on_service(
    home: &utter_core::paths::UtterHome,
    f: impl FnOnce(&service::Service<'_>) -> Result<(), cmd::CmdError>,
) -> Result<(), cmd::CmdError> {
    service::require_default_home(home)?;
    if !home.root().exists() {
        return Err(cmd::CmdError(format!(
            "{} does not exist yet; run `utter setup`",
            home.root().display()
        )));
    }
    f(&service_parts()?.service(home))
}

/// `utter service refresh`: on a new Mac there is no `~/.utter` yet, and nothing to do.
fn refresh_service() -> ExitCode {
    run(|home, io| {
        service::require_default_home(home)?;
        service_parts()?.service(home).refresh(io)
    })
}

/// `utter service await-model`: silent, `install.sh` has the words.
fn await_model() -> ExitCode {
    use running::ModelWait;
    match home().map(|home| running::wait_for_model(&home, running::CHECK_IS_SHORT)) {
        Ok(ModelWait::Ready) => ExitCode::SUCCESS,
        Ok(ModelWait::StillAtIt) => ExitCode::from(3),
        Ok(ModelWait::NotRunning) => ExitCode::from(4),
        Ok(ModelWait::Trouble) | Err(_) => ExitCode::from(1),
    }
}

/// `utter uninstall`: the script `just uninstall` runs, carried in this program so that
/// the source folder is not needed. bash takes this process over with the whole script in
/// memory, so it can remove the app this program is in.
fn uninstall(yes: bool) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let options = if yes { &["--yes"][..] } else { &[] };
    let failed = uninstall_command(options, cfg!(debug_assertions)).exec();
    finish(Err(cmd::CmdError(format!(
        "cannot run /bin/bash: {failed}"
    ))))
}

/// What `utter uninstall` and the window's Uninstall run; the options are the script's.
fn uninstall_command(options: &[&str], debug_build: bool) -> std::process::Command {
    const SCRIPT: &str = include_str!("../../../scripts/uninstall.sh");
    let mut bash = std::process::Command::new("/bin/bash");
    // -p: no functions or start-up file from the environment.
    bash.args(["-p", "-c", SCRIPT, "utter uninstall"])
        .args(options);
    if !debug_build {
        // Only tests may point the script at stand-ins.
        bash.env_remove("UTTER_TEST_DIR");
    }
    bash
}

/// `utter status` (and its other name, `utter service status`).
fn status(json: bool) -> ExitCode {
    use std::io::IsTerminal;
    run(|home, io| {
        // launchd's side only for the default home, where start at login applies.
        let service = if service::require_default_home(home).is_ok() {
            Some(service_parts()?.service(home).facts()?)
        } else {
            None
        };
        // Shown only when utter answers (the line is printed with its summary); a folder
        // others may change is not trusted.
        let dictation = (service.is_some() && home.check().is_ok())
            .then(|| utter_core::config::load_config(&home.config_file()).ok())
            .flatten()
            .map(|c| {
                let p = doctor_cmd::trusted_permissions(home, true);
                summary::dictation_line(c.dictation, p.as_ref())
            });
        let view = running::View {
            service,
            dictation,
            colour: summary::colour_wanted(
                std::io::stdout().is_terminal(),
                std::env::var_os("NO_COLOR").as_deref(),
            ),
        };
        let client = client::Client::for_home(home);
        running::status(home, &client, utter_core::models::LIST, io, json, &view)
    })
}

fn finish(result: Result<(), cmd::CmdError>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // The reader went away (`utter log | head`): nothing more to say.
        Err(cmd::CmdError(message)) if message == cmd::BROKEN_PIPE => ExitCode::SUCCESS,
        // The command already said everything (`utter status` when utter is down).
        Err(cmd::CmdError(message)) if message == cmd::SAID_ALREADY => ExitCode::from(1),
        Err(cmd::CmdError(message)) => {
            eprintln!("utter: {message}");
            ExitCode::from(1)
        }
    }
}

/// `utter models ...`.
fn run_models(cmd: ModelsCmd) -> ExitCode {
    use std::io::IsTerminal;
    let home = match home() {
        Ok(home) => home,
        Err(e) => return finish(Err(e)),
    };
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal() && std::io::stderr().is_terminal();
    let mut input = stdin.lock();
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let mut ctx = models_cmd::Ctx {
        home: &home,
        list: utter_core::models::LIST,
        out: &mut out,
        err: &mut err,
        input: &mut input,
        interactive,
        base: None,
        engine: utter_engine::ENGINE_VERSION,
        look: look::Look::PLAIN,
    };
    let result = match cmd {
        ModelsCmd::List { json } => models_cmd::list(&mut ctx, json),
        ModelsCmd::Download { id, yes } => models_cmd::download(&mut ctx, id.as_deref(), yes),
        ModelsCmd::Use { id } => models_cmd::use_model(&mut ctx, &id),
        ModelsCmd::Remove { id } => models_cmd::remove(&mut ctx, &id),
    };
    finish(result)
}

/// `utter setup`.
fn run_setup(yes: bool) -> ExitCode {
    use std::io::IsTerminal;
    let result = home().and_then(|home| {
        let mac = this_mac(&home);
        let stdin = std::io::stdin();
        let interactive = stdin.is_terminal() && std::io::stderr().is_terminal();
        let mut input = stdin.lock();
        let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
        let out_is_terminal = out.is_terminal();
        let mut ctx = models_cmd::Ctx {
            home: &home,
            list: utter_core::models::LIST,
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive,
            base: None,
            engine: utter_engine::ENGINE_VERSION,
            look: look::Look::new(out_is_terminal),
        };
        let parts = match service::require_default_home(&home) {
            Ok(()) => Some(service_parts()?),
            Err(_) => None,
        };
        let mut start = |io: &mut cmd::Out<'_>| -> Result<(), cmd::CmdError> {
            let parts = parts
                .as_ref()
                .ok_or_else(|| cmd::CmdError("no service".into()))?;
            parts.service(&home).enable(io)
        };
        let start: setup_cmd::Start<'_> = if parts.is_some() {
            Some(&mut start)
        } else {
            None
        };
        // macOS shows permission windows on the Mac's own screen only.
        let at_screen = !yes && std::env::var_os("SSH_CONNECTION").is_none();
        let mut helper = at_screen
            .then(|| permits::AppHelper::for_this_build(home.state_dir()))
            .flatten();
        // An already running utter sees new grants only after a restart.
        let running_before = client::Client::with_token(home.socket(), None)
            .get("/v1/health", client::QUICK)
            .is_ok_and(|r| r.status == 200);
        let mut restart = |io: &mut cmd::Out<'_>| -> Result<(), cmd::CmdError> {
            let parts = parts
                .as_ref()
                .ok_or_else(|| cmd::CmdError("no service".into()))?;
            parts.service(&home).restart(io)
        };
        let mut permits = setup_cmd::Permits {
            helper: helper
                .as_mut()
                .map(|h| h as &mut dyn setup_cmd::PermissionHelper),
            dictation: utter_core::config::load_config(&home.config_file())
                .map_or(true, |c| c.dictation),
            chosen_apps: utter_app::macos::app_access::available(),
            running: doctor_cmd::trusted_permissions(&home, running_before),
            restart: running_before.then_some(
                &mut restart as &mut dyn FnMut(&mut cmd::Out<'_>) -> Result<(), cmd::CmdError>,
            ),
        };
        setup_cmd::setup(&mut ctx, yes, &mac, start, Some(&mut permits))
    });
    finish(result)
}

/// This Mac's chip, memory and free space (for `utter setup`).
fn this_mac(home: &utter_core::paths::UtterHome) -> setup_cmd::Mac {
    let sysctl = |name: &str| -> Option<u64> {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", name])
            .env_clear()
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    };
    // The folder utter will use, or the nearest one above it that exists.
    let free_mb = home
        .root()
        .ancestors()
        .find(|p| p.exists())
        .and_then(|p| rustix::fs::statvfs(p).ok())
        .map_or(0, |s| s.f_bavail * s.f_frsize / (1 << 20));
    setup_cmd::Mac {
        apple_silicon: std::env::consts::ARCH == "aarch64"
            || sysctl("hw.optional.arm64") == Some(1),
        memory_gb: sysctl("hw.memsize").map_or(0, |b| b >> 30),
        free_mb,
    }
}

/// `utter permissions-helper`: see utter_app::macos::permits. Only fixed words are
/// accepted; anything else does nothing.
fn permissions_helper(ask: &str, nonce: &str) -> ExitCode {
    use utter_app::macos::permits::{Ask, run};
    let ask = match ask {
        "input-monitoring" => Ask::InputMonitoring,
        "accessibility" => Ask::Accessibility,
        "microphone" => Ask::Microphone,
        "check" => Ask::Check,
        _ => return ExitCode::from(2),
    };
    let nonce_ok = nonce.len() == 16 && nonce.bytes().all(|b| b.is_ascii_hexdigit());
    let Ok(home) = utter_core::paths::UtterHome::resolve() else {
        return ExitCode::from(1);
    };
    if !nonce_ok || home.check().is_err() {
        return ExitCode::from(2);
    }
    match run(ask, &home.state_dir(), nonce) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(1),
    }
}

/// `utter paste-offer`: the answer is the exit code (see utter_app::other_app).
fn paste_offer(app: &str, last: bool, again: bool) -> ExitCode {
    use utter_app::other_app::{Offer, short_name};
    let offer = match (last, again) {
        (_, true) => Offer::Again,
        (true, false) => Offer::Last,
        (false, false) => Offer::First,
    };
    match utter_app::macos::ask::show_offer(&offer.words(&short_name(app))) {
        Some(answer) => ExitCode::from(answer.code()),
        None => ExitCode::FAILURE,
    }
}

/// The speech worker: the real engine behind the daemon's pipe.
fn run_worker() -> ExitCode {
    utter_daemon::worker::worker_main(utter_engine::real::Real::new)
}

/// Whether utter's home is the default `~/.utter` (no `UTTER_HOME` elsewhere).
fn default_home() -> bool {
    utter_core::paths::UtterHome::resolve()
        .is_ok_and(|home| service::require_default_home(&home).is_ok())
}

/// Whether Finder or System Settings opened utter.app: macOS's Launch Services starts
/// it with no command, as a child of launchd (process 1), without a terminal.
fn opened_as_app() -> bool {
    use std::io::IsTerminal;
    rustix::process::getppid().is_some_and(|p| p.as_raw_nonzero().get() == 1)
        && !std::io::stdin().is_terminal()
}

/// `utter daemon`: exactly one utter, however it is started (see utter_app::handover).
fn run_daemon(launchd: bool, headless: bool) -> ExitCode {
    use utter_app::handover::{Facts, Start, decide};
    let default = default_home();
    let wants_menu = launchd && default && !headless;
    let has_window_server = wants_menu && window_server();
    if wants_menu && !has_window_server {
        eprintln!("utter: no window server in this session; running without the menu bar icon");
    }
    let facts = Facts {
        daemon_cmd: true,
        launchd_flag: launchd,
        headless,
        default_home: default,
        opened_as_app: false,
        window_server: has_window_server,
    };
    match decide(facts) {
        // launchd's own job from an entry older than `--launchd`: asking launchd to start
        // it would find itself. Say what fixes it, and exit 0 so launchd does not loop.
        Start::AskLaunchd
            if std::env::var_os("XPC_SERVICE_NAME").is_some_and(|s| s == service::LABEL) =>
        {
            eprintln!("utter: the login entry is from an older utter; run `utter restart`");
            ExitCode::SUCCESS
        }
        Start::AskLaunchd => with_service(|svc, io| svc.start(io)),
        // (`OpenWindow` and `Usage` are for no command at all.)
        Start::RunHeadless | Start::OpenWindow | Start::Usage => run_daemon_here(launchd, false),
        Start::RunWithMenu => run_daemon_here(launchd, true),
    }
}

#[cfg(target_os = "macos")]
fn window_server() -> bool {
    utter_app::macos::session::has_window_server()
}

#[cfg(not(target_os = "macos"))]
fn window_server() -> bool {
    false
}

/// Runs the daemon in this process; with `menu`, AppKit runs the menu bar icon on the
/// main thread and the daemon runs on its own thread.
fn run_daemon_here(launchd: bool, menu: bool) -> ExitCode {
    use utter_daemon::daemon::{DaemonOptions, control_with_app, wire_signals};
    use utter_daemon::supervisor::WorkerSpawn;

    let home = match utter_core::paths::UtterHome::resolve() {
        Ok(home) => home,
        Err(e) => {
            eprintln!("utter: {e}");
            return ExitCode::from(1);
        }
    };
    if launchd {
        service::shorten_error_file(&home);
    }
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
    let (handle, ctl, link) = control_with_app();
    {
        let _inside = runtime.enter();
        if let Err(e) = wire_signals(handle.clone()) {
            eprintln!("utter: cannot handle signals: {e}");
            return ExitCode::from(1);
        }
    }
    let config_file = home.config_file();
    let menu_config = config_file.clone();
    let history = home.history_dir();
    let state_dir = home.state_dir();
    let menu = menu
        && {
            let crashed = utter_app::crash_guard::crashed_last_time(&state_dir);
            if crashed {
                eprintln!(
                    "utter: the menu bar icon crashed utter last time; running without it until the next start"
                );
            }
            !crashed
        };
    let (sandbox_exe, sandbox_models) = (program.clone(), home.models_dir());
    let mut opts = DaemonOptions::new(
        home,
        WorkerSpawn {
            program,
            args: vec!["worker".into()],
        },
    );
    opts.selftest = Some(std::sync::Arc::new(self_test_clips()));
    opts.sandbox = Some(utter_daemon::sandbox::Setup::new(
        sandbox_exe,
        sandbox_models,
    ));
    // At the Mac (screen unlocked, input in the last 2 minutes): the idle unload waits
    // longer. Without a login session the probe answers "away".
    #[cfg(target_os = "macos")]
    {
        opts.presence = Some(utter_app::macos::presence::probe());
    }
    let daemon = async move {
        let result = utter_daemon::daemon::run(opts, ctl).await;
        daemon_exit(result, launchd, &config_file).await
    };
    if !menu {
        return ExitCode::from(runtime.block_on(daemon));
    }
    menu_and_daemon(
        runtime,
        daemon,
        link,
        handle,
        history,
        state_dir,
        menu_config,
    )
}

#[cfg(target_os = "macos")]
fn menu_and_daemon(
    runtime: tokio::runtime::Runtime,
    daemon: impl std::future::Future<Output = u8> + Send + 'static,
    mut link: utter_daemon::daemon::AppLink,
    handle: utter_daemon::daemon::ControlHandle,
    history: std::path::PathBuf,
    state_dir: std::path::PathBuf,
    config_file: std::path::PathBuf,
) -> ExitCode {
    let rt = runtime.handle().clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("utter-daemon".into())
        .spawn(move || {
            let code = runtime.block_on(daemon);
            let _ = done_tx.send(code);
        });
    if let Err(e) = spawned {
        eprintln!("utter: cannot start: {e}");
        return ExitCode::from(1);
    }
    // No menu until this copy holds utter's lock and serves its socket.
    let first = rt.block_on(async {
        link.status
            .wait_for(Option::is_some)
            .await
            .map(|s| s.clone())
    });
    let Ok(Some(first)) = first else {
        return ExitCode::from(done_rx.recv().unwrap_or(1));
    };
    std::thread::spawn(move || utter_app::exit_process(i32::from(done_rx.recv().unwrap_or(1))));
    if let Err(e) = utter_app::run_menu(
        first,
        link.status,
        &rt,
        handle,
        utter_app::MenuFiles {
            history,
            state_dir,
            config_file,
        },
        utter_app::Channels {
            dictation: link.dictation,
            live: link.live,
        },
    ) {
        eprintln!("utter: no menu bar icon ({e})");
    }
    // Only reached without AppKit: wait for the daemon, which ends the process.
    loop {
        std::thread::park();
    }
}

#[cfg(not(target_os = "macos"))]
fn menu_and_daemon(
    runtime: tokio::runtime::Runtime,
    daemon: impl std::future::Future<Output = u8> + Send + 'static,
    _link: utter_daemon::daemon::AppLink,
    _handle: utter_daemon::daemon::ControlHandle,
    _history: std::path::PathBuf,
    _state_dir: std::path::PathBuf,
    _config_file: std::path::PathBuf,
) -> ExitCode {
    ExitCode::from(runtime.block_on(daemon))
}

/// The exit code for how the daemon ended.
async fn daemon_exit(
    result: Result<(), utter_daemon::daemon::DaemonError>,
    launchd: bool,
    config_file: &std::path::Path,
) -> u8 {
    match result {
        Ok(()) => 0,
        // Starting again would fail the same way: say so once, and exit 0 so launchd
        // does not restart utter in a loop (its KeepAlive restarts failures only).
        Err(e) if e.is_permanent() && launchd => {
            eprintln!("utter: {e}");
            if notifications_on(config_file) {
                let text = format!("utter could not start: {e}");
                let _ = tokio::task::spawn_blocking(move || {
                    utter_daemon::notify::Notifier::Osascript.show(&text, None);
                })
                .await;
            }
            0
        }
        Err(e) => {
            eprintln!("utter: {e}");
            1
        }
    }
}

/// Whether the user's settings allow notifications. Settings that cannot be read count
/// as on: a failure to start is exactly when the user needs to hear.
fn notifications_on(config_file: &std::path::Path) -> bool {
    utter_core::config::load_config(config_file).map_or(true, |c| c.notifications)
}

#[cfg(test)]
mod uninstall_tests {
    #[test]
    fn only_a_debug_build_passes_the_test_folder_on() {
        let removed = |debug_build| {
            super::uninstall_command(&["--yes"], debug_build)
                .get_envs()
                .any(|(name, value)| name == "UTTER_TEST_DIR" && value.is_none())
        };
        assert!(removed(false), "a release build always works on this Mac");
        assert!(!removed(true));
    }
}

#[cfg(test)]
mod launchd_tests {
    #[test]
    fn stop_takes_force() {
        use clap::Parser;
        let cli = super::Cli::try_parse_from(["utter", "stop", "--force"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(super::Cmd::Stop { force: true })
        ));
        let cli = super::Cli::try_parse_from(["utter", "stop"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(super::Cmd::Stop { force: false })
        ));
    }

    #[test]
    fn enable_and_disable_are_commands() {
        use clap::Parser;
        for (word, want) in [("enable", true), ("disable", false)] {
            let cli = super::Cli::try_parse_from(["utter", word]).expect("parse");
            let got = match cli.command {
                Some(super::Cmd::Enable) => true,
                Some(super::Cmd::Disable) => false,
                other => panic!("{other:?}"),
            };
            assert_eq!(got, want);
        }
    }

    #[test]
    fn the_daemon_takes_launchd_and_headless_flags() {
        use clap::Parser;
        let cli = super::Cli::try_parse_from(["utter", "daemon", "--launchd", "--headless"])
            .expect("parse");
        assert!(matches!(
            cli.command,
            Some(super::Cmd::Daemon {
                launchd: true,
                headless: true
            })
        ));
        let cli = super::Cli::try_parse_from(["utter", "daemon"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(super::Cmd::Daemon {
                launchd: false,
                headless: false
            })
        ));
    }

    #[test]
    fn a_failed_start_notifies_unless_the_user_turned_notifications_off() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("config.toml");
        assert!(
            super::notifications_on(&file),
            "no settings: the default is on"
        );
        std::fs::write(&file, "notifications = false\n").expect("write");
        assert!(!super::notifications_on(&file));
        std::fs::write(&file, "notifications = true\n").expect("write");
        assert!(super::notifications_on(&file));
        std::fs::write(&file, "this is not toml [").expect("write");
        assert!(
            super::notifications_on(&file),
            "unreadable settings: tell the user"
        );
    }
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
    use clap::Parser;

    /// The words the daemon starts the small window with (see utter_app::macos::ask::offer).
    #[test]
    fn the_paste_offer_takes_what_the_daemon_passes() {
        let parse = |more: &[&str]| {
            let words = ["utter", "paste-offer", "--app=Notes"];
            match super::Cli::try_parse_from(words.iter().chain(more)).map(|cli| cli.command) {
                Ok(Some(super::Cmd::PasteOffer { app, last, again })) => Some((app, last, again)),
                _ => None,
            }
        };
        let notes = || "Notes".to_owned();
        assert_eq!(parse(&[]), Some((notes(), false, false)));
        assert_eq!(parse(&["--last"]), Some((notes(), true, false)));
        assert_eq!(parse(&["--again"]), Some((notes(), false, true)));
        assert_eq!(parse(&["--last", "--again"]), None);
    }

    /// An engine update must come with a model list tested against it.
    #[test]
    fn every_listed_model_was_tested_with_this_engine() {
        for e in utter_core::models::LIST {
            assert!(
                e.engines.contains(&utter_engine::ENGINE_VERSION),
                "{} lists {:?}, this build has {}",
                e.id,
                e.engines,
                utter_engine::ENGINE_VERSION
            );
        }
    }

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

#[cfg(test)]
mod docs_tests {
    /// Every `utter …` command quoted in the user docs, split into words. Placeholders
    /// (`<name>`, `…`) and commands chained with `;`, `|` or `&&` are cut at that point.
    fn quoted_commands(text: &str) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        for (i, span) in text.split('`').enumerate() {
            // Odd pieces are inside backticks; code blocks are lines inside ``` pieces.
            let lines: Vec<&str> = if i % 2 == 1 {
                span.lines().collect()
            } else {
                continue;
            };
            for line in lines {
                for part in line.split([';', '|']).flat_map(|p| p.split("&&")) {
                    let words: Vec<String> = part.split_whitespace().map(str::to_owned).collect();
                    if words.first().map(String::as_str) != Some("utter") {
                        continue;
                    }
                    // Example output (`utter      ● running`), not a command.
                    if words.get(1).is_some_and(|w| {
                        !w.starts_with(|c: char| c.is_ascii_lowercase() || c == '-')
                    }) {
                        continue;
                    }
                    let words: Vec<String> = words
                        .into_iter()
                        .take_while(|w| !w.contains(['<', '…', '#', '[']) && !w.starts_with('"'))
                        .collect();
                    out.push(words);
                }
            }
        }
        out
    }

    /// The window's trial never opens on the owner's own settings, whatever the path.
    #[test]
    fn the_window_trial_needs_a_scratch_home() {
        let dir = tempfile::tempdir().expect("dir");
        let real = dir.path().join(".utter");
        let scratch = dir.path().join("scratch");
        let link = dir.path().join("link");
        for d in [&real, &real.join("state"), &scratch] {
            std::fs::create_dir(d).expect("mkdir");
        }
        std::os::unix::fs::symlink(&real, &link).expect("link");
        let ok = |root: &std::path::Path| super::scratch_home(root, Some(&real));
        assert!(ok(&scratch));
        assert!(!ok(&real));
        assert!(!ok(&link));
        assert!(!ok(&real.join("state")));
        assert!(!ok(&dir.path().join("missing")));
        assert!(!super::scratch_home(&scratch, None));
    }

    /// A picture of the real window could have dictations in it.
    #[test]
    fn only_a_pretended_window_has_its_picture_taken() {
        use clap::Parser;
        let parse = |more: &[&str]| {
            super::Cli::try_parse_from(
                ["utter", "window", "--snapshot", "a.png"]
                    .iter()
                    .chain(more),
            )
        };
        let refused = parse(&[]).expect_err("refused").kind();
        assert_eq!(refused, clap::error::ErrorKind::MissingRequiredArgument);
        assert!(parse(&["--pretend"]).is_ok());
        assert!(parse(&["--pretend", "stopped"]).is_ok());
        assert!(parse(&["--pretend", "--guide", "paste"]).is_ok());
        // The box alone is only for a picture.
        let alone = ["utter", "window", "--pretend", "--guide", "paste"];
        assert!(super::Cli::try_parse_from(alone).is_err());
    }

    #[test]
    fn every_command_in_the_docs_exists() {
        use clap::Parser;
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let mut bad = Vec::new();
        for doc in [
            "README.md",
            "docs/guide.md",
            "docs/integration.md",
            "docs/development.md",
        ] {
            let text = std::fs::read_to_string(format!("{root}/{doc}")).expect(doc);
            let commands = quoted_commands(&text);
            assert!(!commands.is_empty(), "{doc}");
            for words in commands {
                if let Err(e) = super::Cli::try_parse_from(&words) {
                    // Only wrong words count: a command cut at a placeholder may lack
                    // a value, and a bare group (`utter clients`) prints its help.
                    use clap::error::ErrorKind::*;
                    if matches!(e.kind(), InvalidSubcommand | UnknownArgument | InvalidValue) {
                        bad.push(format!("{doc}: {} ({:?})", words.join(" "), e.kind()));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }
}
