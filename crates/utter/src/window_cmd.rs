//! `utter window`: what its buttons really do, with the code behind the other commands.
//! What takes long runs on a thread of its own, so the window keeps showing what goes on.
//! Whatever is outside utter's folder is behind [`Outside`], which tests replace.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use utter_app::macos::awake::Awake;
use utter_app::macos::clock;
use utter_app::menu::Pane;
use utter_app::permissions::{Grant, Permissions};
use utter_app::window::recording::Recording;
use utter_app::window::removal::Removal;
use utter_app::window::{
    Action, Change, Checkup, Daemon, Disk, Found, Grants, Kept, Link, Permission, Run, State,
    Unready, Update, update_lines,
};
use utter_core::download::{self, DownloadError, Step};
use utter_core::ids::TranscriptionId;
use utter_core::models::{self, Entry, Kind};
use utter_core::newest;
use utter_core::paths::UtterHome;
use utter_daemon::history;

use crate::client::{Client, ClientError, QUICK, Reply};
use crate::cmd::{CmdError, Out, printable};
use crate::doctor_cmd::{self, Finding, Level};
use crate::models_cmd;
use crate::running;
use crate::setup_cmd::{self, Perm, PermissionHelper};

mod recording;
mod setup;
mod uninstall;

pub use uninstall::Removed;

/// The most dictations shown: as many as `keep_recordings` can keep.
const MOST_KEPT: usize = 10;
/// The longest text shown of one; Copy copies all of it.
const SHOWN_CHARS: usize = 200;

/// The service commands behind the window's buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// `utter start`.
    Start,
    /// `utter stop`.
    Stop,
    /// `utter restart`.
    Restart,
    /// `utter enable`.
    Enable,
    /// `utter disable`.
    Disable,
    /// `utter cancel`.
    Cancel,
}

/// What the window reaches outside utter's folder.
pub trait Outside: Send + Sync + 'static {
    /// Runs a service command, for the default home only.
    fn service(&self, home: &UtterHome, command: Command) -> Result<(), CmdError>;
    /// Whether utter starts at login.
    fn at_login(&self, home: &UtterHome) -> bool;
    /// Opens something with macOS's `open`.
    fn open(&self, args: &[&str]) -> Result<(), CmdError>;
    /// Puts a text on the clipboard.
    fn copy(&self, text: &str);
    /// Helps the user to allow this; `now` is what macOS says about it.
    fn set_up(&self, home: &UtterHome, what: Permission, now: Grant) -> Result<(), CmdError>;
    /// What `utter doctor` finds.
    fn doctor(&self, home: &UtterHome) -> Result<Vec<Finding>, CmdError>;
    /// Asks GitHub for the newest version.
    fn newest(&self) -> Result<String, newest::Unknown>;
    /// The Mac's chip, memory and free space.
    fn this_mac(&self, home: &UtterHome) -> setup_cmd::Mac;
    /// macOS lets the user pick the apps utter may paste in (27.3 and later).
    fn chosen_apps(&self) -> bool;
    /// The permissions as a fresh utter.app sees them; `None` if it could not tell.
    fn look(&self, home: &UtterHome) -> Option<Permissions>;
    /// Keeps the Mac from falling asleep, and this window at full speed, until dropped.
    fn stay_awake(&self) -> Option<Awake>;
    /// Removes utter, and its signing keychain if `keychain`; `Err` if it did not begin.
    fn uninstall(&self, home: &UtterHome, keychain: bool) -> Result<Removed, CmdError>;
}

/// This Mac.
pub struct Mac;

impl Outside for Mac {
    fn service(&self, home: &UtterHome, command: Command) -> Result<(), CmdError> {
        // What the commands say in Terminal, the window shows in its own way.
        let (mut out, mut err) = (std::io::sink(), std::io::sink());
        let io = &mut Out {
            out: &mut out,
            err: &mut err,
        };
        crate::on_service(home, |svc| match command {
            Command::Start => svc.start(io),
            Command::Stop => svc.stop(io),
            Command::Restart => svc.restart(io),
            Command::Enable => svc.enable(io),
            Command::Disable => svc.disable(io),
            Command::Cancel => svc.cancel(io),
        })
    }

    fn at_login(&self, home: &UtterHome) -> bool {
        crate::service::require_default_home(home).is_ok()
            && crate::service_parts().is_ok_and(|parts| parts.service(home).login_on())
    }

    fn open(&self, args: &[&str]) -> Result<(), CmdError> {
        let status = std::process::Command::new("/usr/bin/open")
            .args(args)
            .stdin(std::process::Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(CmdError(format!(
                "macOS could not open {}",
                args.last().unwrap_or(&"it")
            )))
        }
    }

    fn copy(&self, text: &str) {
        use utter_app::output::Pasteboard;
        utter_app::macos::pasteboard::General.write_text(text, false);
    }

    fn set_up(&self, home: &UtterHome, what: Permission, now: Grant) -> Result<(), CmdError> {
        let (ask, page) = set_up_steps(what, now, self.chosen_apps());
        if ask {
            let mut helper = crate::permits::AppHelper::for_this_build(home.state_dir())
                .ok_or_else(|| {
                    CmdError(
                        "this window is not from the installed utter.app, so macOS would not \
                         know which app to allow; open the window of the installed utter"
                            .into(),
                    )
                })?;
            helper.request(match what {
                Permission::Mic => Perm::Microphone,
                Permission::Keys => Perm::InputMonitoring,
                Permission::Paste => Perm::Accessibility,
            });
        }
        match page {
            Some(page) => self.open(&[page.url()]),
            None => Ok(()),
        }
    }

    fn doctor(&self, home: &UtterHome) -> Result<Vec<Finding>, CmdError> {
        let doctor = crate::doctor_for(home, false)?;
        Ok(doctor_cmd::check(&doctor, &mut std::io::sink()))
    }

    fn newest(&self) -> Result<String, newest::Unknown> {
        newest::ask(newest::URL)
    }

    fn this_mac(&self, home: &UtterHome) -> setup_cmd::Mac {
        crate::this_mac(home)
    }

    fn chosen_apps(&self) -> bool {
        utter_app::macos::app_access::available()
    }

    fn look(&self, home: &UtterHome) -> Option<Permissions> {
        crate::permits::AppHelper::for_this_build(home.state_dir())?.check()
    }

    fn stay_awake(&self) -> Option<Awake> {
        Some(Awake::working())
    }

    fn uninstall(&self, home: &UtterHome, keychain: bool) -> Result<Removed, CmdError> {
        let script = uninstall::script(home, keychain)?;
        crate::service_parts()?.service(home).refuse_uninstall()?;
        uninstall::run_apart(script).map_err(|e| CmdError(format!("cannot run /bin/bash: {e}")))
    }
}

/// As `utter setup` does: whether utter.app asks macOS (which on macOS 27.3, with
/// `chosen_apps`, also opens the Settings page), and which page to open besides.
fn set_up_steps(what: Permission, now: Grant, chosen_apps: bool) -> (bool, Option<Pane>) {
    let refused = matches!(now, Grant::Denied | Grant::Restricted);
    match what {
        // macOS asks only once; after "Don't Allow" only Settings can change it.
        Permission::Mic if refused => (false, Some(Pane::Microphone)),
        Permission::Mic => (true, None),
        // Before 27.3 macOS shows its window only the first time.
        Permission::Keys if refused && !chosen_apps => (true, Some(Pane::InputMonitoring)),
        Permission::Paste if refused && !chosen_apps => (true, Some(Pane::Accessibility)),
        Permission::Keys | Permission::Paste => (true, None),
    }
}

/// A service command under way.
#[derive(Clone, Copy)]
struct Under {
    /// What the window says meanwhile.
    change: Option<Change>,
    /// Where the login switch is going.
    login: Option<bool>,
}

/// What the threads tell the window.
struct Now {
    service: Option<Under>,
    /// The speech model being downloaded.
    getting: Option<(&'static str, Disk)>,
    update: Update,
    checkup: Checkup,
    failed: Option<String>,
    /// Setup's look at the permissions.
    look: setup::Look,
    /// Uninstalling, once the user asked for it.
    removal: Option<Removal>,
    /// The recording on its page, and its number.
    recording: Option<(u64, Recording)>,
}

impl Now {
    fn fail(&mut self, text: String) {
        self.failed.get_or_insert(text);
    }
}

/// The real utter, as the window sees it.
pub struct RealDaemon<O: Outside> {
    home: UtterHome,
    outside: Arc<O>,
    list: &'static [Entry],
    engine: &'static str,
    /// See [`models_cmd::Ctx::base`].
    base: Option<String>,
    now: Arc<Mutex<Now>>,
    /// Ends the download under way.
    stop_download: Arc<AtomicBool>,
    /// What must be finished before the window's process ends.
    threads: Vec<JoinHandle<()>>,
    /// The dictations shown so far, for [`Action::Copy`].
    shown: RefCell<Vec<TranscriptionId>>,
    /// When the model unloads, as shown.
    unloads_at: Cell<Option<SystemTime>>,
    /// Whether utter ran, and its grants, when last asked.
    last: Cell<(bool, Grants)>,
    /// The first-run setup, while it is not done.
    setup: Option<setup::Guide>,
    /// The thread of the recording on its page.
    recording: Option<recording::Work>,
    /// How many recordings there were.
    recordings: u64,
    /// Whether utter is stopped once this window's last change is finished.
    stops: bool,
}

const UNKNOWN: Grants = Grants::UNKNOWN;

fn grants_of(p: &Permissions) -> Grants {
    Grants {
        mic: p.microphone,
        keys: p.input_monitoring,
        paste: p.post_events,
    }
}

fn lock(now: &Mutex<Now>) -> MutexGuard<'_, Now> {
    now.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<O: Outside> RealDaemon<O> {
    /// The utter of `home`. It starts with setup if that was never done or not finished, and
    /// also if the user wants to go through it `again`.
    pub fn new(home: UtterHome, outside: O, again: bool) -> RealDaemon<O> {
        RealDaemon {
            setup: setup::Guide::begin(&home, &outside, again),
            home,
            outside: Arc::new(outside),
            list: models::LIST,
            engine: utter_engine::ENGINE_VERSION,
            base: None,
            now: Arc::new(Mutex::new(Now {
                service: None,
                getting: None,
                update: Update::NotAsked,
                checkup: Checkup::NotRun,
                failed: None,
                look: setup::Look::default(),
                removal: None,
                recording: None,
            })),
            stop_download: Arc::default(),
            threads: Vec::new(),
            shown: RefCell::default(),
            unloads_at: Cell::default(),
            last: Cell::new((false, UNKNOWN)),
            recording: None,
            recordings: 0,
            stops: false,
        }
    }

    /// utter.app was opened: starts utter if it does not run. Setup starts it itself, at its
    /// end.
    pub fn start_if_stopped(&mut self) {
        if self.setup.is_none()
            && health(self.ask_health()).0 == Run::Stopped
            && let Err(e) = self.act(Action::Start)
        {
            lock(&self.now).fail(e);
        }
    }

    /// What went wrong, once everything that was started has ended: for a process that opens
    /// no window to show it in.
    pub fn last_failure(&mut self) -> Option<String> {
        self.wait();
        lock(&self.now).failed.take()
    }

    fn wait(&mut self) {
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }

    fn ask_health(&self) -> Result<Reply, ClientError> {
        Client::with_token(self.home.socket(), None).get("/v1/health", QUICK)
    }

    /// Runs `work` on a thread of its own.
    fn spawn(
        &self,
        work: impl FnOnce(&UtterHome, &O, &Mutex<Now>) + Send + 'static,
    ) -> Result<JoinHandle<()>, String> {
        let (home, outside, now) = (self.home.clone(), self.outside.clone(), self.now.clone());
        std::thread::Builder::new()
            .name("utter-window-work".into())
            .spawn(move || work(&home, &outside, &now))
            .map_err(|e| format!("The Mac could not start another thread ({e})."))
    }

    /// Keeps the thread, so the window waits for it when it closes.
    fn keep(&mut self, thread: JoinHandle<()>) {
        self.threads.retain(|t| !t.is_finished());
        self.threads.push(thread);
    }

    fn service(
        &mut self,
        command: Command,
        change: Option<Change>,
        login: Option<bool>,
    ) -> Result<(), String> {
        {
            let mut now = lock(&self.now);
            if now.service.is_some() {
                return Err("utter is still busy with the last change. Try again soon.".into());
            }
            now.service = Some(Under { change, login });
        }
        let thread = self.spawn(move |home, outside, now| {
            let done = outside.service(home, command);
            let mut now = lock(now);
            now.service = None;
            if let Err(e) = done {
                now.fail(sentence(&e.0));
            }
        });
        match thread {
            Ok(thread) => {
                self.keep(thread);
                Ok(())
            }
            Err(e) => {
                lock(&self.now).service = None;
                Err(e)
            }
        }
    }

    /// Downloads a model and the silence detector; the user accepted their licences in the
    /// window's question.
    fn download(&mut self, id: &'static str) -> Result<(), String> {
        if lock(&self.now).getting.is_some() {
            return Err("utter is already downloading a model.".into());
        }
        let files = models_cmd::files(self.list, self.engine, id).map_err(said)?;
        self.home.ensure().map_err(|e| sentence(&e.to_string()))?;
        models_cmd::accept(&self.home, &files).map_err(said)?;
        lock(&self.now).getting = Some((id, Disk::Getting(0)));
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_download = stop.clone();
        let base = self.base.clone();
        let thread = self.spawn(move |home, _, now| {
            let mut done = Ok(());
            for e in files {
                let step = |step| {
                    let disk = match step {
                        Step::Receiving(n) if e.id == id => {
                            Disk::Getting(u32::try_from(models_cmd::mb(n)).unwrap_or(u32::MAX))
                        }
                        _ => Disk::Checking,
                    };
                    lock(now).getting = Some((id, disk));
                    !stop.load(Ordering::Relaxed)
                };
                done = models_cmd::fetch(home, base.as_deref(), e, step).map(drop);
                if done.is_err() {
                    break;
                }
            }
            let mut now = lock(now);
            now.getting = None;
            match done {
                Ok(()) | Err(DownloadError::Stopped) => {}
                Err(e) => now.fail(sentence(&e.to_string())),
            }
        });
        match thread {
            Ok(thread) => {
                self.keep(thread);
                Ok(())
            }
            Err(e) => {
                lock(&self.now).getting = None;
                Err(e)
            }
        }
    }

    /// Runs a models command that takes no time.
    fn models(
        &self,
        f: impl FnOnce(&mut models_cmd::Ctx<'_>) -> Result<(), CmdError>,
    ) -> Result<(), String> {
        let (mut out, mut err) = (std::io::sink(), std::io::sink());
        f(&mut models_cmd::Ctx {
            home: &self.home,
            list: self.list,
            out: &mut out,
            err: &mut err,
            input: &mut std::io::empty(),
            interactive: false,
            base: self.base.clone(),
            engine: self.engine,
            look: crate::look::Look::PLAIN,
        })
        .map_err(said)
    }

    fn use_model(&self, id: &str) -> Result<(), String> {
        let here = (self.list.iter())
            .find(|e| e.id == id)
            .is_some_and(|e| models_cmd::is_ready(&self.home, self.list, e));
        if !here {
            return Err(
                "The model’s file is not here, or it changed since utter checked it. Download \
                 it again."
                    .into(),
            );
        }
        self.models(|ctx| models_cmd::use_model(ctx, id))
    }

    fn check_up(&mut self) -> Result<(), String> {
        lock(&self.now).checkup = Checkup::Running;
        let thread = self.spawn(|home, outside, now| {
            let found = outside.doctor(home);
            let mut now = lock(now);
            match found {
                Ok(findings) => now.checkup = checkup(findings),
                Err(e) => {
                    now.checkup = Checkup::NotRun;
                    now.fail(sentence(&e.0));
                }
            }
        })?;
        self.keep(thread);
        Ok(())
    }

    fn check_for_update(&mut self) -> Result<(), String> {
        lock(&self.now).update = Update::Asking;
        // Not kept: the window need not wait for GitHub when it closes.
        self.spawn(|_, outside, now| {
            let update = match outside.newest() {
                Ok(new) if newest::is_newer(&new, utter_core::VERSION) => Update::Out(new),
                Ok(_) => Update::Newest(clock::time_of_day(SystemTime::now())),
                Err(newest::Unknown::NoAnswer) => Update::NoAnswer,
                Err(newest::Unknown::NotSaid) => Update::NotSaid,
            };
            lock(now).update = update;
        })
        .map(drop)
    }

    fn set_up(&mut self, what: Permission, grant: Grant) -> Result<(), String> {
        let thread = self.spawn(move |home, outside, now| {
            if let Err(e) = outside.set_up(home, what, grant) {
                lock(now).fail(sentence(&e.0));
            }
        })?;
        self.keep(thread);
        Ok(())
    }

    fn copy(&self, number: usize) -> Result<(), String> {
        let id = self.shown.borrow().get(number).cloned();
        let text = id.and_then(|id| history::dictation_text(&self.home.history_dir(), &id));
        match text {
            Some(text) => {
                self.outside.copy(&text);
                Ok(())
            }
            None => Err("That dictation is not kept any more.".into()),
        }
    }

    fn history(&self) -> Vec<Kept> {
        let recent = history::recent_dictations(&self.home.history_dir(), MOST_KEPT);
        let recent = recent.unwrap_or_default();
        let times: Vec<Duration> = recent
            .iter()
            .map(|(id, _)| Duration::from_millis(id.unix_ms()))
            .collect();
        let mut shown = self.shown.borrow_mut();
        recent
            .into_iter()
            .zip(clock::days_and_times(&times))
            .map(|((id, text), when)| {
                let number = shown.iter().position(|s| *s == id).unwrap_or_else(|| {
                    shown.push(id);
                    shown.len() - 1
                });
                let mut start: String = printable(&text).chars().take(SHOWN_CHARS + 1).collect();
                if start.chars().count() > SHOWN_CHARS {
                    start.pop();
                    start.push('…');
                }
                Kept {
                    number,
                    text: start,
                    when,
                }
            })
            .collect()
    }

    /// `/v1/status` with the `utter` command's own token, as `utter status` asks it.
    fn status(&self) -> Option<serde_json::Value> {
        let reply = Client::for_home(&self.home).get("/v1/status", QUICK).ok()?;
        (reply.status == 200).then_some(reply.body)
    }

    /// The test of the model, if it is going on.
    fn checking(&self) -> Option<Unready> {
        let check = self.status()?["checking"].take();
        Some(Unready::Checking {
            first: check["first"].as_bool()?,
            long: check["seconds"].as_u64()? >= running::CHECK_IS_SHORT.as_secs(),
        })
    }

    /// When the model unloads by itself.
    fn unload_time(&self) -> Option<String> {
        let seconds = self.status()?["unload_in_s"].as_u64()?;
        let mut at = SystemTime::now().checked_add(Duration::from_secs(seconds))?;
        // The same moment, told in whole seconds, must not go back and forth on screen.
        if let Some(shown) = self.unloads_at.get()
            && (shown.duration_since(at).unwrap_or_else(|e| e.duration())) < Duration::from_secs(3)
        {
            at = shown;
        }
        self.unloads_at.set(Some(at));
        Some(clock::time_of_day(at))
    }

    fn disk(&self, getting: Option<(&'static str, Disk)>) -> Vec<(&'static str, Disk)> {
        self.list
            .iter()
            .filter(|e| e.kind == Kind::Speech)
            .filter_map(|e| match getting {
                Some((id, disk)) if id == e.id => Some((e.id, disk)),
                _ => models_cmd::is_ready(&self.home, self.list, e).then_some((e.id, Disk::Here)),
            })
            .collect()
    }
}

impl<O: Outside> Daemon for RealDaemon<O> {
    fn state(&self) -> State {
        let reply = self.ask_health();
        let other = reply
            .as_ref()
            .is_ok_and(|r| running::other_model(&self.home, &r.body));
        let (mut run, mut unready, other_build) = health(reply);
        match unready {
            // Until utter has taken over the user's choice, what it says is about another model.
            None if other => unready = Some(Unready::Loading),
            Some(Unready::Loading) => unready = Some(self.checking().unwrap_or(Unready::Loading)),
            _ => {}
        }
        let grants = doctor_cmd::trusted_permissions(&self.home, run != Run::Stopped);
        let grants = grants.as_ref().map_or(UNKNOWN, grants_of);
        self.last.set((run != Run::Stopped, grants));
        let unloads_at = match run {
            Run::Running { model_loaded: true } => self.unload_time(),
            _ => None,
        };
        let (under, getting, update, checkup, removal, recording) = {
            let now = lock(&self.now);
            let (update, checkup) = (now.update.clone(), now.checkup.clone());
            let removal = now.removal.clone();
            let recording = now.recording.as_ref().map(|(_, r)| r.clone());
            (
                now.service,
                now.getting,
                update,
                checkup,
                removal,
                recording,
            )
        };
        if let Some(change) = under.and_then(|u| u.change) {
            run = Run::Changing(change);
            unready = None;
        }
        let at_login = under.and_then(|u| u.login);
        State {
            run,
            unready,
            other_build,
            at_login: at_login.unwrap_or_else(|| self.outside.at_login(&self.home)),
            unloads_at,
            disk: self.disk(getting),
            grants,
            history: self.history(),
            update,
            checkup,
            chosen_apps: self.outside.chosen_apps(),
            // Its looks would open utter.app again and again while that is deleted.
            setup: removal.is_none().then(|| self.setup_state()).flatten(),
            removal,
            recording,
        }
    }

    fn open_recording(&mut self, file: PathBuf) -> Result<(), String> {
        if lock(&self.now).removal.is_some() {
            return Err("utter is being removed.".into());
        }
        self.open_file(file)
    }

    fn act(&mut self, action: Action) -> Result<(), String> {
        if lock(&self.now).removal.is_some() {
            return Err("utter is being removed.".into());
        }
        if self.done_elsewhere() {
            // This window shows the settings from now on, and keeps no step any more.
            self.setup = None;
        }
        if let Some(setup) = self.setup_state()
            && let Some(why) = setup.refuses(action, self.dictation())
        {
            return Err(why.into());
        }
        match action {
            Action::Start => self.service(Command::Start, Some(Change::Start), None),
            Action::Stop => self.service(Command::Stop, Some(Change::Stop), None),
            Action::Restart => self.service(Command::Restart, Some(Change::Restart), None),
            Action::LoginOn => {
                // `utter enable` also starts utter.
                let running = self.last.get().0;
                let change = (!running).then_some(Change::Start);
                self.service(Command::Enable, change, Some(true))
            }
            Action::LoginOff => self.service(Command::Disable, None, Some(false)),
            Action::Unload => self.service(Command::Cancel, None, None),
            Action::UseModel(id) => self.use_model(id),
            Action::Download(id) => self.download(id),
            Action::StopDownload => {
                self.stop_download.store(true, Ordering::Relaxed);
                Ok(())
            }
            Action::RemoveModel(id) => self.models(|ctx| models_cmd::remove(ctx, id)),
            Action::SetUp(what) if self.setup.is_some() => self.ask_for(what),
            Action::SetUp(what) => self.set_up(what, self.last.get().1.of(what)),
            Action::Next => self.next_step(),
            Action::Back
            | Action::Later(_)
            | Action::ChooseModel(_)
            | Action::Accept(_)
            | Action::AtLoginLater(_) => self.note(action),
            Action::Tried => {
                self.words_arrived();
                Ok(())
            }
            Action::Copy(number) => self.copy(number),
            Action::ClearHistory => history::clear(&self.home.history_dir())
                .map(drop)
                .map_err(|e| format!("The dictations could not be deleted ({e}).")),
            Action::CheckForUpdate => self.check_for_update(),
            Action::CheckUp => self.check_up(),
            Action::CopyUpdateLines => {
                self.outside.copy(update_lines());
                Ok(())
            }
            // By its ID: another app could be called Terminal, too.
            Action::OpenTerminal => {
                (self.outside.open(&["-b", "com.apple.Terminal"])).map_err(said)
            }
            Action::Open(link) => self.outside.open(&[address(link)]).map_err(said),
            Action::Recording(order) => self.recording(order),
            Action::Uninstall { keychain } => self.uninstall(keychain),
        }
    }

    fn stop_at_the_end(&mut self) {
        self.stops = true;
    }

    fn failure(&mut self) -> Option<String> {
        lock(&self.now).failed.take()
    }
}

/// Closing the window gives up a download, and waits for the rest: a restart cut off
/// between its stop and its start would leave utter stopped. A recording is given up: the
/// window asked first, and utter drops the piece when this end of the connection goes.
impl<O: Outside> Drop for RealDaemon<O> {
    fn drop(&mut self) {
        self.stop_download.store(true, Ordering::Relaxed);
        self.leave_recording();
        self.wait();
        // Uninstalling stops utter itself.
        if self.stops
            && lock(&self.now).removal.is_none()
            && let Err(e) = self.outside.service(&self.home, Command::Stop)
        {
            eprintln!("utter window: utter could not be stopped ({})", e.0);
        }
    }
}

/// A page's address. The repository is the one in Cargo.toml.
fn address(link: Link) -> &'static str {
    match link {
        Link::Changes => concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest"),
        Link::Guide => concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/docs/guide.md"),
        Link::Source => env!("CARGO_PKG_REPOSITORY"),
        Link::Licence => concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/LICENSE"),
        Link::ModelLicence(id) => {
            models::find(id).map_or(env!("CARGO_PKG_REPOSITORY"), |e| e.licence_url)
        }
    }
}

/// What utter's health check says: whether it runs, why it cannot transcribe, and its
/// version if it is another build than this one.
fn health(reply: Result<Reply, ClientError>) -> (Run, Option<Unready>, Option<String>) {
    let trouble = |text: &str| {
        let run = Run::Running {
            model_loaded: false,
        };
        (run, Some(Unready::Trouble(sentence(text))), None)
    };
    let body = match reply {
        Ok(reply) if reply.status == 200 => reply.body,
        Ok(reply) => {
            return trouble(&format!(
                "utter answered its health check with {}",
                reply.status
            ));
        }
        Err(ClientError::NotRunning) => return (Run::Stopped, None, None),
        Err(e) => return trouble(&e.to_string()),
    };
    let unready = match body["state"].as_str() {
        Some("ready") => None,
        Some("starting" | "loading") => Some(Unready::Loading),
        _ => {
            let why = body["detail"].as_str().unwrap_or("utter does not say why");
            Some(Unready::Trouble(sentence(why)))
        }
    };
    let same = body["version"] == utter_core::VERSION && body["build"] == utter_core::BUILD_ID;
    let other = (!same).then(|| {
        // Shown in a sentence of the window's own: a version is digits and dots.
        let version = body["version"].as_str().unwrap_or("");
        let plain = |c: char| c.is_ascii_digit() || c == '.';
        match version {
            v if !v.is_empty() && v.len() < 20 && v.chars().all(plain) => v.to_owned(),
            _ => "unknown".to_owned(),
        }
    });
    let run = Run::Running {
        model_loaded: body["models"][0]["loaded"] == true,
    };
    (run, unready, other)
}

/// What the doctor found, problems first.
fn checkup(findings: Vec<Finding>) -> Checkup {
    let (fine, rest): (Vec<_>, Vec<_>) = findings.into_iter().partition(|f| f.level == Level::Ok);
    let mut found: Vec<Found> = rest
        .into_iter()
        .map(|f| Found {
            title: title(f.check),
            problem: f.level == Level::Problem,
            text: sentence(&f.detail),
            fix: f.fix.as_deref().map(readable),
        })
        .collect();
    found.sort_by_key(|f| !f.problem);
    Checkup::Done {
        found,
        fine: fine.len(),
    }
}

/// A doctor check's name for people.
fn title(check: &'static str) -> &'static str {
    match check {
        "folder" | "access" | "parents" => "utter’s folder",
        "settings" => "Settings file",
        "token" | "reserved" | "leftovers" => "Keys for other apps",
        "model" => "Speech model",
        "licence" => "Model licence",
        "silence" => "Silence detector",
        "model load" => "Loading the model",
        "running" | "build" => "utter",
        "dictation" => "Permissions",
        "microphone" => "Microphone",
        "keys" => "Input Monitoring",
        "typing" => "Paste for you",
        "sandbox" => "Sandbox",
        "service" => "Start at login",
        "stderr" => "Unexpected output",
        "memory" => "Memory",
        other => other,
    }
}

fn said(e: CmdError) -> String {
    sentence(&e.0)
}

/// A command's message, safe to show, with quotes for Terminal's `marks`.
fn readable(text: &str) -> String {
    let mut open = false;
    printable(text.trim())
        .chars()
        .map(|c| {
            if c != '`' {
                return c;
            }
            open = !open;
            if open { '“' } else { '”' }
        })
        .collect()
}

/// A command's message as a sentence, safe to show.
fn sentence(text: &str) -> String {
    let text = readable(text);
    let mut chars = text.chars();
    let mut out: String = match chars.next() {
        // The name is written small, and a path or command stays as it is.
        Some(first) if first.is_lowercase() && !text.starts_with("utter") => {
            first.to_uppercase().chain(chars).collect()
        }
        _ => text.clone(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models_cmd::tests::{server, test_list};
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::Instant;
    use utter_core::ids::id_from_parts;

    /// Notes what it is asked and touches nothing.
    #[derive(Default)]
    pub(super) struct Stub {
        pub(super) log: Mutex<Vec<String>>,
        /// A service command waits for this.
        pub(super) gate: Mutex<Option<mpsc::Receiver<()>>>,
        pub(super) refuse: bool,
        pub(super) newest: Option<Result<String, newest::Unknown>>,
        /// What a look at the permissions says next; the last one again and again.
        pub(super) looks: Mutex<Vec<Option<Permissions>>>,
        /// What uninstalling says; `None`: it does not begin.
        pub(super) removed: Option<Removed>,
    }

    impl Stub {
        fn note(&self, what: String) {
            self.log.lock().expect("log").push(what);
        }
        fn done(&self) -> Result<(), CmdError> {
            if self.refuse {
                Err(CmdError("launchd did not take the service: 5".into()))
            } else {
                Ok(())
            }
        }
    }

    impl Outside for Stub {
        fn service(&self, _: &UtterHome, command: Command) -> Result<(), CmdError> {
            if let Some(gate) = &*self.gate.lock().expect("gate") {
                let _ = gate.recv_timeout(Duration::from_secs(10));
            }
            self.note(format!("{command:?}"));
            self.done()
        }
        fn at_login(&self, _: &UtterHome) -> bool {
            false
        }
        fn open(&self, args: &[&str]) -> Result<(), CmdError> {
            self.note(format!("open {}", args.join(" ")));
            self.done()
        }
        fn copy(&self, text: &str) {
            self.note(format!("copy {text}"));
        }
        fn set_up(&self, _: &UtterHome, what: Permission, now: Grant) -> Result<(), CmdError> {
            self.note(format!("set up {what:?} {now:?}"));
            self.done()
        }
        fn doctor(&self, _: &UtterHome) -> Result<Vec<Finding>, CmdError> {
            let finding = |check, level, fix: Option<&str>| Finding {
                check,
                level,
                detail: "it is\u{1b}[31m so".into(),
                fix: fix.map(str::to_owned),
            };
            self.done().map(|()| {
                vec![
                    finding("folder", Level::Ok, None),
                    finding("memory", Level::Note, None),
                    finding("service", Level::Problem, Some("utter restart")),
                ]
            })
        }
        fn newest(&self) -> Result<String, newest::Unknown> {
            self.newest.clone().expect("not asked for in this test")
        }
        fn this_mac(&self, _: &UtterHome) -> setup_cmd::Mac {
            setup_cmd::Mac {
                apple_silicon: true,
                memory_gb: 8,
                free_mb: 50 * 1024,
            }
        }
        fn chosen_apps(&self) -> bool {
            true
        }
        fn look(&self, _: &UtterHome) -> Option<Permissions> {
            let mut looks = self.looks.lock().expect("looks");
            if looks.len() > 1 {
                looks.remove(0)
            } else {
                looks.first().cloned().flatten()
            }
        }
        fn stay_awake(&self) -> Option<Awake> {
            self.note("stay awake".into());
            None
        }
        fn uninstall(&self, _: &UtterHome, keychain: bool) -> Result<Removed, CmdError> {
            self.note(format!("uninstall {:?}", uninstall::options(keychain)));
            let removed = self.removed.clone();
            removed.ok_or_else(|| CmdError("cannot run /bin/bash".into()))
        }
    }

    pub(super) fn daemon(outside: Stub) -> (tempfile::TempDir, RealDaemon<Stub>) {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        home.ensure().expect("home");
        let mut d = RealDaemon::new(home, outside, false);
        // Its own tests are in `setup`.
        d.setup = None;
        test_models(&mut d);
        (dir, d)
    }

    /// The models of the tests, from nowhere.
    pub(super) fn test_models(d: &mut RealDaemon<Stub>) {
        d.list = Box::leak(test_list().into_boxed_slice());
        d.engine = "e";
        // Nothing listens there.
        d.base = Some("http://127.0.0.1:9".into());
    }

    pub(super) fn log(d: &RealDaemon<Stub>) -> Vec<String> {
        d.outside.log.lock().expect("log").clone()
    }

    pub(super) fn wait_until(d: &RealDaemon<Stub>, what: impl Fn(&State) -> bool) -> State {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let state = d.state();
            if what(&state) {
                return state;
            }
            assert!(Instant::now() < until, "still {state:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A stand-in for the running utter that answers every request with these bodies.
    pub(super) fn answering(
        home: &UtterHome,
        health: serde_json::Value,
        status: serde_json::Value,
    ) {
        let listener = std::os::unix::net::UnixListener::bind(home.socket()).expect("bind");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let asked = String::from_utf8_lossy(&buf[..n]).into_owned();
                let body = if asked.starts_with("GET /v1/health ") {
                    health.to_string()
                } else {
                    status.to_string()
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
    }

    pub(super) fn ready() -> serde_json::Value {
        serde_json::json!({
            "state": "ready",
            "version": utter_core::VERSION,
            "build": utter_core::BUILD_ID,
            "models": [{"id": "m-small", "loaded": true}],
        })
    }

    #[test]
    fn without_an_utter_it_is_stopped_and_nothing_is_known() {
        let (_dir, d) = daemon(Stub::default());
        let state = d.state();
        assert_eq!(state.run, Run::Stopped);
        assert_eq!(state.grants, UNKNOWN);
        assert_eq!((state.unready, state.unloads_at), (None, None));
        assert!(state.disk.is_empty() && state.history.is_empty());
        assert!(log(&d).is_empty(), "looking asks for nothing");
    }

    #[test]
    fn a_running_utter_says_whether_its_model_is_loaded_and_until_when() {
        let (_dir, d) = daemon(Stub::default());
        answering(&d.home, ready(), serde_json::json!({"unload_in_s": 120}));
        let state = d.state();
        assert_eq!(state.run, Run::Running { model_loaded: true });
        assert_eq!((&state.unready, &state.other_build), (&None, &None));
        let at = state.unloads_at.expect("known");
        assert_eq!(d.state().unloads_at, Some(at), "it does not jump about");
    }

    #[test]
    fn the_test_of_the_model_is_told_apart_from_its_loading() {
        let (_dir, d) = daemon(Stub::default());
        let mut loading = ready();
        loading["state"] = serde_json::json!("loading");
        let check = |check| serde_json::json!({"checking": check});
        for (status, unready) in [
            (check(serde_json::Value::Null), Unready::Loading),
            (
                check(serde_json::json!({"seconds": 4, "first": true})),
                Unready::Checking {
                    first: true,
                    long: false,
                },
            ),
            (
                check(serde_json::json!({"seconds": 31, "first": false})),
                Unready::Checking {
                    first: false,
                    long: true,
                },
            ),
        ] {
            let _ = std::fs::remove_file(d.home.socket());
            answering(&d.home, loading.clone(), status);
            assert_eq!(d.state().unready, Some(unready));
        }
    }

    /// Just after the user picked another model, utter still tells about the old one.
    #[test]
    fn utter_is_not_ready_until_it_has_the_chosen_model() {
        let (_dir, d) = daemon(Stub::default());
        answering(&d.home, ready(), serde_json::json!({}));
        let choose = |id: &str| {
            std::fs::write(d.home.config_file(), format!("model = \"{id}\"\n")).expect("write");
        };
        choose("m-other");
        assert_eq!(d.state().unready, Some(Unready::Loading));
        choose("m-small");
        assert_eq!(d.state().unready, None);
    }

    #[test]
    fn health_is_told_in_the_windows_words() {
        let reply = |body| {
            health(Ok(Reply {
                status: 200,
                body,
                retry_after: None,
            }))
        };
        let with = |key: &str, value: &str| {
            let mut body = ready();
            body[key] = serde_json::json!(value);
            body
        };
        let loading = Some(Unready::Loading);
        assert_eq!(reply(with("state", "starting")).1, loading);
        assert_eq!(reply(with("state", "loading")).1, loading);
        let mut broken = with("state", "error");
        broken["detail"] = serde_json::json!("no model\u{202e} installed");
        assert_eq!(
            reply(broken).1,
            Some(Unready::Trouble("No model installed.".into()))
        );
        assert_eq!(reply(with("version", "1.0.7")).2.as_deref(), Some("1.0.7"));
        assert_eq!(
            reply(with("build", "x")).2.as_deref(),
            Some(utter_core::VERSION)
        );
        // Shown inside a sentence with marks.
        assert_eq!(
            reply(with("version", "**1**")).2.as_deref(),
            Some("unknown")
        );
        assert_eq!(
            health(Err(ClientError::NotRunning)),
            (Run::Stopped, None, None)
        );
        assert!(matches!(
            health(Err(ClientError::TimedOut)),
            (Run::Running { .. }, Some(Unready::Trouble(_)), None)
        ));
    }

    #[test]
    fn opening_the_app_starts_an_utter_that_does_not_run() {
        let (_dir, mut d) = daemon(Stub::default());
        d.start_if_stopped();
        wait_until(&d, |s| s.run == Run::Stopped);
        assert_eq!(log(&d), ["Start"]);

        // One that runs is left alone.
        let (_dir, mut d) = daemon(Stub::default());
        answering(&d.home, ready(), serde_json::json!({}));
        d.start_if_stopped();
        assert!(d.threads.is_empty() && log(&d).is_empty());

        // One that did not start is told, also when no window of this process shows it.
        let (_dir, mut d) = daemon(Stub {
            refuse: true,
            ..Stub::default()
        });
        d.start_if_stopped();
        assert!(d.last_failure().is_some());
        assert!(d.last_failure().is_none(), "told once");

        // Setup starts it at its end.
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        let mut d = RealDaemon::new(home, Stub::default(), false);
        d.start_if_stopped();
        assert!(d.threads.is_empty() && log(&d).is_empty());
    }

    #[test]
    fn a_service_command_runs_aside_and_one_at_a_time() {
        let (open, gate) = mpsc::channel();
        let (_dir, mut d) = daemon(Stub {
            gate: Mutex::new(Some(gate)),
            ..Stub::default()
        });
        d.state();
        d.act(Action::LoginOn).expect("started");
        let state = d.state();
        assert_eq!(
            state.run,
            Run::Changing(Change::Start),
            "it starts utter too"
        );
        assert!(state.at_login, "the switch stays where the user put it");
        assert!(d.act(Action::Stop).is_err(), "busy");
        open.send(()).expect("open");
        wait_until(&d, |s| s.run == Run::Stopped);
        assert_eq!(log(&d), ["Enable"]);
        assert_eq!(d.failure(), None);
    }

    #[test]
    fn every_service_button_has_its_command() {
        for (action, command) in [
            (Action::Start, "Start"),
            (Action::Stop, "Stop"),
            (Action::Restart, "Restart"),
            (Action::LoginOn, "Enable"),
            (Action::LoginOff, "Disable"),
            (Action::Unload, "Cancel"),
        ] {
            let (_dir, mut d) = daemon(Stub {
                refuse: true,
                ..Stub::default()
            });
            d.act(action).expect("started");
            let until = Instant::now() + Duration::from_secs(10);
            let failure = loop {
                if let Some(text) = d.failure() {
                    break text;
                }
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(log(&d), [command]);
            assert_eq!(failure, "Launchd did not take the service: 5.");
            assert_eq!(d.failure(), None, "told once");
        }
    }

    /// A restart cut off half way would leave utter stopped.
    #[test]
    fn closing_the_window_waits_for_a_command() {
        let (open, gate) = mpsc::channel();
        let (_dir, mut d) = daemon(Stub {
            gate: Mutex::new(Some(gate)),
            ..Stub::default()
        });
        let outside = d.outside.clone();
        d.act(Action::Restart).expect("started");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let _ = open.send(());
        });
        drop(d);
        assert_eq!(*outside.log.lock().expect("log"), ["Restart"]);
    }

    /// Quit in the Dock while a change is under way: `utter stop` comes after it, not refused.
    #[test]
    fn quitting_stops_utter_after_the_last_change() {
        let (open, gate) = mpsc::channel();
        let (_dir, mut d) = daemon(Stub {
            gate: Mutex::new(Some(gate)),
            ..Stub::default()
        });
        let outside = d.outside.clone();
        d.act(Action::Restart).expect("started");
        d.stop_at_the_end();
        for _ in 0..2 {
            open.send(()).expect("open");
        }
        drop(d);
        assert_eq!(*outside.log.lock().expect("log"), ["Restart", "Stop"]);
    }

    #[test]
    fn a_model_is_downloaded_chosen_and_removed() {
        let (_dir, mut d) = daemon(Stub::default());
        d.base = Some(server());
        assert!(d.act(Action::UseModel("m-small")).is_err(), "not here yet");
        assert!(!d.home.config_file().exists());

        d.act(Action::Download("m-small")).expect("started");
        wait_until(&d, |s| s.disk == [("m-small", Disk::Here)]);
        assert_eq!(d.failure(), None);
        // With the silence detector, and both licences on record.
        let accepted = utter_core::licences::load(&utter_core::licences::path(&d.home));
        assert!(accepted.has("m-small") && accepted.has("vad"));
        wait_until(&d, |_| lock(&d.now).getting.is_none());
        assert!(download::is_verified(&d.home, &d.list[2]));

        d.act(Action::UseModel("m-small")).expect("chosen");
        let config = utter_core::config::load_config(&d.home.config_file()).expect("valid");
        assert_eq!(config.model.expect("chosen").as_str(), "m-small");
        assert!(d.act(Action::RemoveModel("m-small")).is_err(), "in use");
        d.act(Action::Download("m-other")).expect("started");
        wait_until(&d, |s| s.disk.contains(&("m-other", Disk::Here)));
        wait_until(&d, |_| lock(&d.now).getting.is_none());
        d.act(Action::RemoveModel("m-other")).expect("removed");
        assert_eq!(d.state().disk, [("m-small", Disk::Here)]);
    }

    #[test]
    fn a_model_without_the_silence_detector_it_needs_is_to_be_downloaded() {
        let (_dir, mut d) = daemon(Stub::default());
        d.list = Box::leak(crate::models_cmd::tests::needy_list().into_boxed_slice());
        d.base = Some(server());
        d.act(Action::Download("m-small")).expect("started");
        wait_until(&d, |s| s.disk == [("m-small", Disk::Here)]);
        wait_until(&d, |_| lock(&d.now).getting.is_none());
        std::fs::remove_file(d.home.models_dir().join("vad.bin")).expect("gone");
        assert_eq!(d.state().disk, [], "so the window offers the download");
        assert!(d.act(Action::UseModel("m-small")).is_err());
        d.act(Action::Download("m-small")).expect("started");
        wait_until(&d, |s| s.disk == [("m-small", Disk::Here)]);
    }

    /// A changed file is not used, whatever its name.
    #[test]
    fn a_model_whose_file_changed_is_not_chosen() {
        let (_dir, mut d) = daemon(Stub::default());
        std::fs::write(d.home.models_dir().join("m-small.gguf"), b"something else").expect("file");
        let e = d.act(Action::UseModel("m-small")).expect_err("refused");
        assert!(e.contains("Download it again"), "{e}");
    }

    #[test]
    fn a_download_can_be_cancelled_and_a_failed_one_is_told() {
        let (_dir, mut d) = daemon(Stub::default());
        // Accepts and never answers.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = silent.local_addr().expect("addr").port();
        d.base = Some(format!("http://127.0.0.1:{port}"));
        d.act(Action::Download("m-small")).expect("started");
        assert!(matches!(
            d.state().disk[..],
            [("m-small", Disk::Getting(_))]
        ));
        assert!(d.act(Action::Download("m-other")).is_err(), "one at a time");
        d.act(Action::StopDownload).expect("stopped");
        wait_until(&d, |s| s.disk.is_empty());
        assert_eq!(d.failure(), None, "the user asked for it");

        drop(silent);
        d.act(Action::Download("m-small")).expect("started");
        wait_until(&d, |s| s.disk.is_empty());
        let failure = d.failure().expect("told");
        assert!(failure.starts_with("The download failed: "), "{failure}");
    }

    fn keep(home: &UtterHome, n: u8, text: &str) {
        let id = id_from_parts(1_766_500_000_000 + u64::from(n), [n; 10]);
        let entry = serde_json::json!({
            "schema": 2, "source": "dictation", "id": id, "raw": text,
        });
        std::fs::create_dir_all(home.history_dir()).expect("history");
        std::fs::write(
            home.history_dir().join(format!("{id}.json")),
            entry.to_string(),
        )
        .expect("write");
    }

    /// A new dictation between the picture and the click must not change what is copied.
    #[test]
    fn copy_takes_the_dictation_that_was_clicked() {
        let (_dir, mut d) = daemon(Stub::default());
        keep(&d.home, 1, "first\nline \u{1b}[31mred");
        keep(&d.home, 2, &"long ".repeat(100));
        let seen = d.state().history;
        assert_eq!(seen[1].text, "first line [31mred", "safe to show");
        assert_eq!(seen[0].text.chars().count(), SHOWN_CHARS + 1);
        assert!(seen[0].text.ends_with('…'));
        assert!(!seen[0].when.is_empty());
        keep(&d.home, 3, "third");
        assert_eq!(d.state().history.len(), 3);
        d.act(Action::Copy(seen[1].number)).expect("copied");
        d.act(Action::CopyUpdateLines).expect("copied");
        assert_eq!(
            log(&d),
            [
                "copy first\nline \u{1b}[31mred".to_owned(),
                format!("copy {}", update_lines())
            ]
        );
        d.act(Action::ClearHistory).expect("cleared");
        assert!(d.state().history.is_empty());
        assert!(d.act(Action::Copy(seen[1].number)).is_err());
        assert!(d.act(Action::Copy(99)).is_err());
    }

    #[test]
    fn the_check_shows_problems_first_in_plain_words() {
        let (_dir, mut d) = daemon(Stub::default());
        d.act(Action::CheckUp).expect("started");
        let state = wait_until(&d, |s| matches!(s.checkup, Checkup::Done { .. }));
        let found = |title, problem, fix: Option<&str>| Found {
            title,
            problem,
            text: "It is[31m so.".into(),
            fix: fix.map(str::to_owned),
        };
        assert_eq!(
            state.checkup,
            Checkup::Done {
                found: vec![
                    found("Start at login", true, Some("utter restart")),
                    found("Memory", false, None),
                ],
                fine: 1,
            }
        );
    }

    #[test]
    fn the_newest_version_is_compared_with_this_one() {
        use newest::Unknown;
        let answer = |newest| {
            let (_dir, mut d) = daemon(Stub {
                newest: Some(newest),
                ..Stub::default()
            });
            assert_eq!(d.state().update, Update::NotAsked, "only on a click");
            d.act(Action::CheckForUpdate).expect("asked");
            wait_until(&d, |s| s.update != Update::Asking).update
        };
        assert_eq!(answer(Ok("99.0.0".into())), Update::Out("99.0.0".into()));
        assert!(matches!(
            answer(Ok(utter_core::VERSION.into())),
            Update::Newest(_)
        ));
        assert!(matches!(answer(Ok("0.9".into())), Update::Newest(_)));
        assert_eq!(answer(Err(Unknown::NoAnswer)), Update::NoAnswer);
        assert_eq!(answer(Err(Unknown::NotSaid)), Update::NotSaid);
    }

    #[test]
    fn permissions_are_set_up_as_utter_setup_does() {
        use Grant::{Denied, NotAsked, Restricted};
        use Permission::{Keys, Mic, Paste};
        for (what, now, chosen_apps, steps) in [
            (Mic, NotAsked, true, (true, None)),
            (Mic, Denied, true, (false, Some(Pane::Microphone))),
            (Mic, Restricted, false, (false, Some(Pane::Microphone))),
            // utter.app opens the page itself.
            (Keys, Denied, true, (true, None)),
            (Paste, Denied, true, (true, None)),
            (Keys, NotAsked, false, (true, None)),
            (Keys, Denied, false, (true, Some(Pane::InputMonitoring))),
            (Paste, Denied, false, (true, Some(Pane::Accessibility))),
        ] {
            assert_eq!(
                set_up_steps(what, now, chosen_apps),
                steps,
                "{what:?} {now:?}"
            );
        }
        let (_dir, mut d) = daemon(Stub::default());
        d.act(Action::SetUp(Paste)).expect("asked");
        wait_until(&d, |_| log(&d) == ["set up Paste Unknown"]);
    }

    #[test]
    fn links_are_fixed_pages_of_the_repository() {
        for link in [Link::Changes, Link::Guide, Link::Source, Link::Licence] {
            assert!(address(link).starts_with("https://github.com/ankitkumar746/utter"));
        }
        let path = newest::URL.strip_prefix("https://api.github.com/repos/");
        let repo = address(Link::Source).strip_prefix("https://github.com/");
        assert!(path.expect("path").starts_with(repo.expect("repo")));
        let (_dir, mut d) = daemon(Stub::default());
        d.act(Action::Open(Link::Guide)).expect("opened");
        d.act(Action::OpenTerminal).expect("opened");
        assert_eq!(
            log(&d),
            [
                format!("open {}", address(Link::Guide)),
                "open -b com.apple.Terminal".into()
            ]
        );
    }

    #[test]
    fn messages_become_sentences() {
        assert_eq!(sentence("cannot run launchctl"), "Cannot run launchctl.");
        assert_eq!(sentence("utter did not answer "), "utter did not answer.");
        assert_eq!(sentence("/a/b: no\nspace."), "/a/b: no space.");
        assert_eq!(sentence("`x` is odd"), "“x” is odd.");
    }
}
