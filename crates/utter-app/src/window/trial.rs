//! Stands in for the running utter while the window is a trial: it writes each action to
//! stderr and pretends it worked. Nothing real is started, stopped, downloaded, copied or
//! deleted, and nothing goes online. Only a chosen model is written in the settings file it
//! was given, as every other setting is.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use utter_core::models;

use super::recording::{Order, Phase, Recording, Saved};
use super::removal::{Removal, Rest};
use super::setup::{Progress, Seen, Setup, Step, ThisMac};
use super::{
    Action, Change, Checkup, Daemon, Disk, Found, Grant, Grants, Kept, Permission, Run, State,
    Unready, Update, set,
};

/// How long a pretended check takes.
const CHECK: Duration = Duration::from_secs(2);
/// A pretended download gets this much a second.
const MB_PER_SECOND: u32 = 40;
/// The pretended newer version.
const NEWER: &str = "1.4.0";

/// A state to start in, to look at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pretend {
    /// All is well.
    Running,
    /// The check for a new version is going on.
    Asking,
    /// It found nothing newer.
    Newest,
    /// It got no answer.
    NoAnswer,
    /// It found a newer version.
    NewVersion,
    /// The smaller model is being downloaded.
    Downloading,
    /// utter is stopped.
    Stopped,
    /// No permission, no model and no dictations yet.
    NothingYet,
    /// utter is being restarted.
    Restarting,
    /// It runs, but it cannot transcribe.
    Trouble,
    /// The check for problems found some.
    Problems,
    /// The model is being tested.
    Checking,
    /// Setup's first screen, on a Mac without utter.
    SetupWelcome,
    /// Its permissions, none asked for yet.
    SetupPermissions,
    /// Waiting for Input Monitoring.
    SetupWaiting,
    /// The steps for pasting.
    SetupPaste,
    /// The same before macOS 27.3.
    SetupPasteOld,
    /// Everything is allowed.
    SetupAllowed,
    /// Pasting was skipped.
    SetupSkipped,
    /// The mic and Input Monitoring were left for later.
    SetupLater,
    /// The model, before its download.
    SetupModel,
    /// The same, with another model picked.
    SetupOtherModel,
    /// Its download.
    SetupDownloading,
    /// It is here.
    SetupDownloaded,
    /// The model is being tested, before the first dictation.
    SetupChecking,
    /// The same on a busy Mac.
    SetupCheckingLong,
    /// The first dictation.
    SetupTry,
    /// The same, with pasting skipped.
    SetupTryCopies,
    /// It worked.
    SetupWorked,
    /// A recording was chosen.
    RecordingReady,
    /// It is being transcribed.
    RecordingRunning,
    /// It was stopped.
    RecordingStopped,
    /// It was given up.
    RecordingCancelled,
    /// It is done.
    RecordingDone,
    /// The same, but the text could not be saved.
    RecordingNotSaved,
    /// Uninstalling goes on.
    Removing,
    /// utter was uninstalled.
    Removed,
    /// The same, but not all of it could be removed.
    RemovedPartly,
}

impl Pretend {
    /// Setup's screens, in order.
    pub const SETUP: [Pretend; 17] = [
        Pretend::SetupWelcome,
        Pretend::SetupPermissions,
        Pretend::SetupWaiting,
        Pretend::SetupPaste,
        Pretend::SetupPasteOld,
        Pretend::SetupAllowed,
        Pretend::SetupSkipped,
        Pretend::SetupLater,
        Pretend::SetupModel,
        Pretend::SetupOtherModel,
        Pretend::SetupDownloading,
        Pretend::SetupDownloaded,
        Pretend::SetupChecking,
        Pretend::SetupCheckingLong,
        Pretend::SetupTry,
        Pretend::SetupTryCopies,
        Pretend::SetupWorked,
    ];
}

/// A pretended recording of 42 minutes.
fn recording(phase: Phase) -> Recording {
    let text = [
        "Good morning, everyone. Let us start with the plan for the spring release. The first \
         point is the budget, and then we look at the open questions from last week.",
        "The tests are nearly done. Two of them still need a second look, and I would like to \
         have that settled before Thursday.",
        "Thank you all. We meet again on Monday at ten.",
    ];
    let length = 42 * 60_000;
    let (at_ms, paragraphs) = match phase {
        Phase::Ready => (0, 0),
        Phase::Done { .. } => (length, 3),
        _ => (length * 30 / 100, 2),
    };
    Recording {
        length_ms: Some(length),
        at_ms,
        phase,
        text: text.into_iter().take(paragraphs).map(Into::into).collect(),
        ..Recording::new("meeting.m4a".into())
    }
}

fn saved() -> Option<Saved> {
    Some(Saved {
        path: "/Users/you/Documents/utter/meeting.txt".into(),
        shown: "~/Documents/utter/meeting.txt".into(),
    })
}

const RUNNING: Phase = Phase::Running {
    waiting: false,
    stopping: false,
};

/// The stand-in.
#[derive(Debug)]
pub struct TrialDaemon {
    state: State,
    /// When the check for a new version began, and what it will say.
    asked: Option<(Instant, Update)>,
    /// When the check for problems began.
    checked: Option<Instant>,
    /// The model being downloaded, and since when.
    getting: Option<(&'static str, Instant)>,
    /// Where to write a chosen model.
    settings: Option<PathBuf>,
    /// The permission being allowed in setup, and since when.
    allowing: Option<(Permission, Instant)>,
    /// When uninstalling began, and what will be left.
    removing: Option<(Instant, Rest)>,
}

/// What a pretended uninstall leaves; the signing keychain unless its box was ticked.
fn rest(keychain: bool) -> Rest {
    let kept = "Kept utter's signing keychain. To delete it: security delete-keychain \
                \"/Users/you/Library/Keychains/utter-signing.keychain-db\"";
    Rest {
        failed: Vec::new(),
        kept: if keychain { vec![] } else { vec![kept.into()] },
    }
}

/// Setup on a Mac without utter, in the state `what`.
fn setup(what: Pretend) -> Setup {
    let grants = |mic, keys, paste| {
        let grant = |yes| if yes { Grant::Allowed } else { Grant::Denied };
        Seen::Grants(Grants {
            mic: if mic { Grant::Allowed } else { Grant::NotAsked },
            keys: grant(keys),
            paste: grant(paste),
        })
    };
    let mut progress = Progress::default();
    let (step, seen) = match what {
        Pretend::SetupPermissions => (Step::Permissions, grants(false, false, false)),
        Pretend::SetupWaiting => (Step::Permissions, grants(true, false, false)),
        Pretend::SetupPaste | Pretend::SetupPasteOld | Pretend::SetupSkipped => {
            (Step::Permissions, grants(true, true, false))
        }
        Pretend::SetupAllowed => (Step::Permissions, grants(true, true, true)),
        Pretend::SetupLater => (Step::Permissions, grants(false, false, false)),
        Pretend::SetupModel
        | Pretend::SetupOtherModel
        | Pretend::SetupDownloading
        | Pretend::SetupDownloaded => (Step::Model, grants(true, true, true)),
        Pretend::SetupTry
        | Pretend::SetupWorked
        | Pretend::SetupChecking
        | Pretend::SetupCheckingLong => (Step::TryIt, grants(true, true, true)),
        Pretend::SetupTryCopies => (Step::TryIt, grants(true, true, false)),
        _ => (Step::Welcome, grants(false, false, false)),
    };
    progress.step = step;
    match what {
        Pretend::SetupWaiting => {
            progress.try_once_more(Permission::Keys);
        }
        Pretend::SetupSkipped => progress.leave(Permission::Paste),
        Pretend::SetupLater => {
            progress.leave(Permission::Mic);
            progress.leave(Permission::Keys);
            progress.leave(Permission::Paste);
        }
        Pretend::SetupWorked => progress.tried = true,
        Pretend::SetupOtherModel => {
            progress.model = models::in_setup(models::LIST).nth(1).map(|e| e.id);
        }
        _ => {}
    }
    Setup {
        progress,
        mac: ThisMac {
            fits: true,
            small: false,
            free_gb: 212,
        },
        seen,
        model: progress.model.unwrap_or(models::default_model().id),
        ready: false,
        found: false,
        minutes: None,
    }
}

fn newest() -> Update {
    Update::Newest("14:27".into())
}

/// A pretended result of the check for problems.
fn problems() -> Checkup {
    Checkup::Done {
        found: vec![
            Found {
                title: "Input Monitoring",
                problem: true,
                text: "This is pretended: utter cannot see the trigger key.".into(),
                fix: Some("switch utter on in System Settings, then restart utter".into()),
            },
            Found {
                title: "Memory",
                problem: false,
                text: "This is pretended: the Mac is short of memory.".into(),
                fix: Some("close apps you are not using".into()),
            },
        ],
        fine: 12,
    }
}

impl Default for TrialDaemon {
    fn default() -> Self {
        let kept = |number, text: &str, when: &str| Kept {
            number,
            text: text.into(),
            when: when.into(),
        };
        TrialDaemon {
            state: State {
                run: Run::Running { model_loaded: true },
                unready: None,
                other_build: None,
                at_login: true,
                unloads_at: Some("14:32".into()),
                disk: vec![(models::default_model().id, Disk::Here)],
                grants: Grants {
                    mic: Grant::Allowed,
                    keys: Grant::Allowed,
                    paste: Grant::Denied,
                },
                history: vec![
                    kept(
                        2,
                        "Can you send me the notes from this morning?",
                        "Today, 14:05",
                    ),
                    kept(
                        1,
                        "Add oat milk and coffee to the shopping list.",
                        "Today, 13:48",
                    ),
                    kept(0, "This is my first sentence with utter.", "Today, 11:20"),
                ],
                update: Update::NotAsked,
                checkup: Checkup::NotRun,
                chosen_apps: true,
                setup: None,
                removal: None,
                recording: None,
            },
            asked: None,
            checked: None,
            getting: None,
            settings: None,
            allowing: None,
            removing: None,
        }
    }
}

impl TrialDaemon {
    /// One that starts in this state.
    pub fn pretending(what: Pretend) -> TrialDaemon {
        let mut d = TrialDaemon::default();
        match what {
            Pretend::Running => {}
            Pretend::Asking => d.asked = Some((Instant::now(), newest())),
            Pretend::Newest => d.state.update = newest(),
            Pretend::NoAnswer => d.state.update = Update::NoAnswer,
            Pretend::NewVersion => d.state.update = Update::Out(NEWER.into()),
            Pretend::Downloading => {
                d.getting = models::LIST.get(1).map(|e| (e.id, Instant::now()));
            }
            Pretend::Stopped => d.state.run = Run::Stopped,
            Pretend::Restarting => d.state.run = Run::Changing(Change::Restart),
            Pretend::Trouble => {
                d.state.run = Run::Running {
                    model_loaded: false,
                };
                d.state.unready = Some(Unready::Trouble(
                    "This is pretended: the speech part ended.".into(),
                ));
            }
            Pretend::Problems => d.state.checkup = problems(),
            Pretend::Checking => {
                d.state.unready = Some(Unready::Checking {
                    first: true,
                    long: false,
                });
            }
            Pretend::NothingYet => {
                d.state.run = Run::Running {
                    model_loaded: false,
                };
                d.state.disk.clear();
                d.state.history.clear();
                d.state.grants = Grants {
                    mic: Grant::NotAsked,
                    keys: Grant::NotAsked,
                    paste: Grant::NotAsked,
                };
            }
            Pretend::RecordingReady => d.state.recording = Some(recording(Phase::Ready)),
            Pretend::RecordingRunning => d.state.recording = Some(recording(RUNNING)),
            Pretend::RecordingStopped => d.state.recording = Some(recording(Phase::Stopped)),
            Pretend::RecordingCancelled => d.state.recording = Some(recording(Phase::Cancelled)),
            Pretend::RecordingDone => {
                let phase = Phase::Done {
                    saved: saved(),
                    cut: false,
                };
                d.state.recording = Some(recording(phase));
            }
            Pretend::RecordingNotSaved => {
                let phase = Phase::Done {
                    saved: None,
                    cut: false,
                };
                d.state.recording = Some(Recording {
                    trouble: Some("This is pretended: the disk is full.".into()),
                    ..recording(phase)
                });
            }
            // Until the window is closed.
            Pretend::Removing => d.state.removal = Some(Removal::Running),
            Pretend::Removed => d.state.removal = Some(Removal::Done(rest(false))),
            Pretend::RemovedPartly => {
                let failed = [
                    "This is pretended: Could not remove /Applications/utter.app; drag it to the \
                     Trash.",
                    "One thing is left: macOS did not reset utter's permissions. Do it by hand:\n\
                     1. Open System Settings > Privacy & Security.\n\
                     2. Open Microphone, then Input Monitoring.\n\
                     3. If utter is in the list, select it and click the minus button (-).",
                ];
                d.state.removal = Some(Removal::Done(Rest {
                    failed: failed.map(str::to_owned).into(),
                    ..rest(false)
                }));
            }
            _ => d.set_up(what),
        }
        d
    }

    /// Starts in setup, on a Mac without utter.
    fn set_up(&mut self, what: Pretend) {
        self.state.setup = Some(setup(what));
        self.state.run = Run::Stopped;
        self.state.at_login = false;
        self.state.disk.clear();
        self.state.history.clear();
        self.state.chosen_apps = what != Pretend::SetupPasteOld;
        let model = models::default_model().id;
        match what {
            Pretend::SetupDownloading => {
                let before = Duration::from_secs(9);
                let since = Instant::now().checked_sub(before);
                self.getting = Some((model, since.unwrap_or_else(Instant::now)));
            }
            Pretend::SetupDownloaded => self.put(model, Disk::Here),
            Pretend::SetupTry
            | Pretend::SetupTryCopies
            | Pretend::SetupWorked
            | Pretend::SetupChecking
            | Pretend::SetupCheckingLong => {
                if matches!(what, Pretend::SetupChecking | Pretend::SetupCheckingLong) {
                    self.state.unready = Some(Unready::Checking {
                        first: true,
                        long: what == Pretend::SetupCheckingLong,
                    });
                }
                self.put(model, Disk::Here);
                self.state.run = Run::Running {
                    model_loaded: false,
                };
                if what != Pretend::SetupTryCopies {
                    self.state.grants.paste = Grant::Allowed;
                }
            }
            _ => {}
        }
    }

    /// What setup's own buttons do.
    fn step(&mut self, action: Action) -> Result<(), String> {
        let Some(setup) = &mut self.state.setup else {
            return Ok(());
        };
        let progress = &mut setup.progress;
        match action {
            Action::Next => match progress.step.next() {
                Some(next) => {
                    if next == Step::TryIt {
                        self.state.grants = setup.grants();
                        self.state.run = Run::Running {
                            model_loaded: false,
                        };
                    }
                    setup.progress.step = next;
                }
                None => {
                    self.state.at_login = progress.login;
                    self.state.setup = None;
                }
            },
            Action::Back => progress.step = progress.step.back().unwrap_or(progress.step),
            Action::Later(what) => progress.leave(what),
            Action::ChooseModel(id) => {
                progress.choose(id);
                setup.model = id;
            }
            Action::Accept(on) => progress.accepted = on,
            Action::AtLoginLater(on) => progress.login = on,
            Action::Tried => progress.tried = true,
            Action::SetUp(what) if progress.try_once_more(what) => {
                self.allowing = Some((what, Instant::now()));
            }
            _ => {}
        }
        Ok(())
    }

    /// Writes a chosen model in this settings file.
    pub fn with_settings(self, file: PathBuf) -> TrialDaemon {
        TrialDaemon {
            settings: Some(file),
            ..self
        }
    }

    /// The state now that some time has passed.
    fn settle(&mut self) {
        self.state = self.state();
        self.asked = self.asked.take().filter(|(at, _)| at.elapsed() < CHECK);
        self.checked = self.checked.take().filter(|at| at.elapsed() < CHECK);
        self.getting = self
            .getting
            .take()
            .filter(|(id, _)| !self.state.disk.contains(&(*id, Disk::Here)));
        self.allowing = self.allowing.filter(|(_, at)| at.elapsed() < CHECK);
        self.removing = self.removing.take().filter(|(at, _)| at.elapsed() < CHECK);
    }

    fn put(&mut self, id: &'static str, disk: Disk) {
        self.state.disk.retain(|(i, _)| *i != id);
        self.state.disk.push((id, disk));
    }
}

impl Daemon for TrialDaemon {
    fn state(&self) -> State {
        let mut state = self.state.clone();
        if let Some((at, answer)) = &self.asked {
            state.update = if at.elapsed() < CHECK {
                Update::Asking
            } else {
                answer.clone()
            };
        }
        if let Some((at, rest)) = &self.removing {
            state.removal = Some(if at.elapsed() < CHECK {
                Removal::Running
            } else {
                Removal::Done(rest.clone())
            });
        }
        if let Some(at) = self.checked {
            state.checkup = if at.elapsed() < CHECK {
                Checkup::Running
            } else {
                problems()
            };
        }
        if let Some((id, at)) = self.getting {
            let done = at.elapsed().as_secs() as u32 * MB_PER_SECOND;
            let size = models::find(id).map_or(0, |e| (e.size / 1_000_000) as u32);
            state.disk.retain(|(i, _)| *i != id);
            let disk = if done < size {
                Disk::Getting(done)
            } else {
                Disk::Here
            };
            state.disk.push((id, disk));
        }
        if let Some(setup) = &mut state.setup {
            let here = (setup.model, Disk::Here);
            setup.ready = state.disk.contains(&here);
            if let Some((_, Disk::Getting(done))) = state.disk.iter().find(|d| d.0 == setup.model) {
                let size = models::find(setup.model).map_or(0, |e| (e.size / 1_000_000) as u32);
                setup.minutes = Some((size.saturating_sub(*done)).div_ceil(MB_PER_SECOND * 60));
            }
            if let (Some((what, at)), Seen::Grants(grants)) = (self.allowing, &mut setup.seen)
                && at.elapsed() >= CHECK
            {
                match what {
                    Permission::Mic => grants.mic = Grant::Allowed,
                    Permission::Keys => grants.keys = Grant::Allowed,
                    Permission::Paste => grants.paste = Grant::Allowed,
                }
            }
        }
        state
    }

    fn open_recording(&mut self, file: PathBuf) -> Result<(), String> {
        eprintln!("utter window (trial): a recording was chosen; it is not read");
        self.settle();
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        self.state.recording = Some(Recording {
            name: name.into_owned(),
            ..recording(Phase::Ready)
        });
        Ok(())
    }

    fn act(&mut self, action: Action) -> Result<(), String> {
        eprintln!("utter window (trial): {action:?} asked for; nothing done");
        self.settle();
        if let Some(setup) = &self.state.setup {
            if let Some(why) = setup.refuses(action, true) {
                return Err(why.into());
            }
            let own = !matches!(
                action,
                Action::Start | Action::Download(_) | Action::StopDownload | Action::Open(_)
            );
            if own {
                return self.step(action);
            }
        }
        let state = &mut self.state;
        match action {
            Action::Start | Action::Restart => state.run = Run::Running { model_loaded: true },
            Action::Stop => state.run = Run::Stopped,
            Action::LoginOn => state.at_login = true,
            Action::LoginOff => state.at_login = false,
            Action::Unload => {
                state.run = Run::Running {
                    model_loaded: false,
                };
            }
            Action::UseModel(id) => {
                if let Some(file) = &self.settings {
                    return set(file, "model", id);
                }
            }
            Action::Download(id) => self.getting = Some((id, Instant::now())),
            Action::StopDownload => {
                if let Some((id, _)) = self.getting.take() {
                    self.put(id, Disk::Missing);
                }
            }
            Action::RemoveModel(id) => self.put(id, Disk::Missing),
            Action::SetUp(Permission::Mic) => state.grants.mic = Grant::Allowed,
            Action::SetUp(Permission::Keys) => state.grants.keys = Grant::Allowed,
            Action::SetUp(Permission::Paste) => state.grants.paste = Grant::Allowed,
            Action::ClearHistory => state.history.clear(),
            Action::CheckForUpdate => {
                // Each click shows the next of the three answers.
                let answer = match &state.update {
                    Update::Newest(_) => Update::NoAnswer,
                    Update::NoAnswer => Update::Out(NEWER.into()),
                    _ => newest(),
                };
                self.asked = Some((Instant::now(), answer));
            }
            Action::CheckUp => self.checked = Some(Instant::now()),
            Action::Uninstall { keychain } => {
                self.removing = Some((Instant::now(), rest(keychain)));
            }
            Action::Recording(order) => {
                if let Some(r) = &mut state.recording {
                    match order {
                        Order::Go => *r = recording(RUNNING),
                        Order::Stop => r.phase = Phase::Stopped,
                        Order::Cancel => r.phase = Phase::Cancelled,
                        Order::Copy => r.copied = true,
                        Order::Show => {}
                        Order::Save => {
                            r.trouble = None;
                            r.phase = Phase::Done {
                                saved: saved(),
                                cut: false,
                            };
                        }
                    }
                }
            }
            Action::Copy(_)
            | Action::CopyUpdateLines
            | Action::OpenTerminal
            | Action::Open(_)
            | Action::Next
            | Action::Back
            | Action::Later(_)
            | Action::ChooseModel(_)
            | Action::Accept(_)
            | Action::AtLoginLater(_)
            | Action::Tried => {}
        }
        Ok(())
    }
}
