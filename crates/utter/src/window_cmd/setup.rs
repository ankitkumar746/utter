//! The first-run setup in the window, with the code behind `utter setup`: the same folders
//! and token, the same way to ask macOS, the same download and the same start.

use std::time::Instant;

use utter_app::window::setup::{Progress, Seen, Setup, Step as Page, ThisMac};
use utter_core::clients::ClientStore;
use utter_core::config::load_config;

use super::*;

/// How long to wait before macOS is looked at again while the user allows something.
const AGAIN: Duration = Duration::from_secs(2);
/// A download's speed is known after this.
const PACE: Duration = Duration::from_secs(5);

/// Setup, while it is not done.
pub(super) struct Guide {
    pub(super) progress: Progress,
    mac: ThisMac,
    /// When the download got its first part, and how many MB that was.
    pace: Cell<Option<(Instant, u32)>>,
    /// The first dictation.
    first: Cell<First>,
    /// Setup's file was there, so when it is gone, setup is done.
    kept: bool,
    /// utter was not set up when this window opened.
    new: bool,
}

/// How far the first dictation is, in the last step.
#[derive(Clone, Copy)]
struct First {
    /// When the step opened.
    since: Instant,
    /// Words arrived in its box; that could be any text the user pasted.
    arrived: bool,
    /// utter finished a dictation, too.
    worked: bool,
}

/// Whether the `last_job` of `/v1/status` ended in the last `time`.
fn ended_within(job: &serde_json::Value, time: Duration) -> bool {
    // Its age is in whole seconds, rounded down.
    let age = job["age_s"].as_u64();
    age.is_some_and(|s| Duration::from_secs(s.saturating_add(1)) <= time)
}

/// The looks at the permissions, by a utter.app opened for each.
#[derive(Default)]
pub(super) struct Look {
    under_way: bool,
    /// When the last one ended.
    ended: Option<Instant>,
    /// What it saw; `Some(None)`: it could not tell.
    seen: Option<Option<Permissions>>,
}

/// Whether utter was set up, here or with `utter setup`: the `utter` command has its key,
/// and a speech model was chosen (a settings file with a mistake is somebody's settings).
fn was_set_up(home: &UtterHome) -> bool {
    let key = "cli".parse().ok();
    key.is_some_and(|cli| ClientStore::new(home).read(&cli).is_some())
        && load_config(&home.config_file()).map_or(true, |c| c.model.is_some())
}

impl Guide {
    /// Setup, if the window should open with it: where the last window left off, or from
    /// the start.
    pub(super) fn begin(home: &UtterHome, outside: &impl Outside, again: bool) -> Option<Guide> {
        let new = !was_set_up(home);
        let progress = match Progress::load(&home.state_dir()) {
            Some(progress) => progress,
            None if new => Progress::default(),
            // Gone through once more: Done must not change what the user chose since.
            None if again => {
                let mut progress = Progress::default();
                progress.login = outside.at_login(home);
                progress
            }
            None => return None,
        };
        let mac = outside.this_mac(home);
        Some(Guide {
            progress,
            mac: ThisMac {
                fits: mac.apple_silicon,
                small: mac.is_small(),
                free_gb: mac.free_mb / 1024,
            },
            pace: Cell::default(),
            first: Cell::new(First {
                since: Instant::now(),
                arrived: false,
                worked: false,
            }),
            kept: Progress::is_kept(&home.state_dir()),
            new,
        })
    }

    /// How many minutes the download still takes, from its speed so far.
    fn minutes(&self, getting: Option<Disk>, size: u64) -> Option<u32> {
        let Some(Disk::Getting(done)) = getting else {
            self.pace.set(None);
            return None;
        };
        let first = self.pace.get().filter(|(_, mb)| *mb > 0 && *mb <= done);
        let (since, from) = first.unwrap_or_else(|| (Instant::now(), done));
        self.pace.set(Some((since, from)));
        let size = u32::try_from(size / 1_000_000).unwrap_or(u32::MAX);
        minutes_left(since.elapsed(), done - from, size.saturating_sub(done))
    }
}

/// How many minutes `left` MB take when `got` MB took `time`, rounded up; `None` when that
/// cannot be told yet.
fn minutes_left(time: Duration, got: u32, left: u32) -> Option<u32> {
    if time < PACE || got == 0 {
        return None;
    }
    let minutes = time.as_secs_f64() * f64::from(left) / f64::from(got) / 60.0;
    // More than a day says nothing.
    (minutes < 1440.0).then(|| minutes.ceil() as u32)
}

impl<O: Outside> RealDaemon<O> {
    /// The `dictation` setting.
    pub(super) fn dictation(&self) -> bool {
        load_config(&self.home.config_file()).map_or(true, |c| c.dictation)
    }

    /// The model setup is about: the one picked in it, else the one in the settings, else the
    /// one `utter setup` recommends.
    fn model_to_get(&self) -> Option<&'static Entry> {
        let known = |id: &str| {
            let known = |e: &&Entry| e.id == id && e.kind == Kind::Speech;
            self.list.iter().find(known)
        };
        let picked = self.setup.as_ref().and_then(|g| g.progress.model);
        let in_use = || load_config(&self.home.config_file()).ok()?.model;
        picked
            .and_then(known)
            .or_else(|| known(in_use()?.as_str()))
            .or_else(|| setup_cmd::default_model(self.list))
    }

    /// Whether another window or `utter setup` finished the setup that this window is still
    /// in: its file would otherwise bring setup back in the next window.
    pub(super) fn done_elsewhere(&self) -> bool {
        let Some(guide) = &self.setup else {
            return false;
        };
        (guide.kept || guide.new)
            && !Progress::is_kept(&self.home.state_dir())
            && was_set_up(&self.home)
    }

    /// Words arrived in the box of the last step.
    pub(super) fn words_arrived(&self) {
        if let Some(guide) = &self.setup {
            let first = guide.first.get();
            guide.first.set(First {
                arrived: true,
                ..first
            });
        }
    }

    /// Whether the first dictation worked: words arrived, and utter finished a job since the
    /// step opened. Pasted text alone says nothing about utter.
    fn worked(&self, guide: &Guide) -> bool {
        let mut first = guide.first.get();
        if first.arrived && !first.worked {
            let status = self.status();
            let time = first.since.elapsed();
            first.worked = status.is_some_and(|s| ended_within(&s["last_job"], time));
            guide.first.set(first);
        }
        first.worked
    }

    /// What setup's screens show, while it is not done.
    pub(super) fn setup_state(&self) -> Option<Setup> {
        let guide = self.setup.as_ref()?;
        if self.done_elsewhere() {
            return None;
        }
        self.look_if_due(&guide.progress);
        let entry = self.model_to_get()?;
        let files = models_cmd::files(self.list, self.engine, entry.id).unwrap_or_default();
        let (getting, seen) = {
            let now = lock(&self.now);
            let seen = match &now.look.seen {
                None => Seen::Looking,
                Some(None) => Seen::Failed,
                Some(Some(p)) => Seen::Grants(grants_of(p)),
            };
            (now.getting, seen)
        };
        let here = |e: &&Entry| download::is_verified(&self.home, e);
        let ready = getting.is_none() && !files.is_empty() && files.iter().all(here);
        let mut progress = guide.progress;
        progress.tried = self.worked(guide);
        if !progress.accepted && !files.is_empty() {
            let accepted = utter_core::licences::load(&utter_core::licences::path(&self.home));
            progress.accepted = files.iter().all(|e| accepted.has(e.id));
        }
        let file = self.home.models_dir().join(entry.file).symlink_metadata();
        Some(Setup {
            progress,
            mac: guide.mac,
            seen,
            model: entry.id,
            ready,
            found: !ready && file.is_ok_and(|m| m.is_file() && m.len() == entry.size),
            minutes: guide.minutes(getting.map(|(_, disk)| disk), entry.size),
        })
    }

    /// Has a fresh utter.app look at the permissions: once when their step opens, and again
    /// and again while the user is on their way to allow one.
    fn look_if_due(&self, progress: &Progress) {
        if progress.step != Page::Permissions {
            return;
        }
        {
            let mut now = lock(&self.now);
            let grants = now.look.seen.as_ref().and_then(Option::as_ref);
            let grants = grants.map_or(UNKNOWN, grants_of);
            let due = match now.look.ended {
                None => true,
                Some(at) => progress.is_waiting(&grants) && at.elapsed() >= AGAIN,
            };
            if now.look.under_way || !due {
                return;
            }
            now.look.under_way = true;
        }
        // Not kept: a look changes nothing, so the window need not wait for it.
        let started = self.spawn(|home, outside, now| {
            let seen = outside.look(home);
            let look = &mut lock(now).look;
            look.under_way = false;
            look.ended = Some(Instant::now());
            // One that failed does not take away what an earlier one saw.
            if seen.is_some() || look.seen.is_none() {
                look.seen = Some(seen);
            }
        });
        if started.is_err() {
            let look = &mut lock(&self.now).look;
            look.under_way = false;
            look.ended = Some(Instant::now());
            look.seen.get_or_insert(None);
        }
    }

    /// Changes what the user did in setup, and keeps it for the next window.
    fn keep_progress(&mut self, change: impl FnOnce(&mut Progress)) -> Result<(), String> {
        let state_dir = self.home.state_dir();
        let Some(guide) = &mut self.setup else {
            return Ok(());
        };
        let mut progress = guide.progress;
        change(&mut progress);
        // Before the first Continue there is no folder yet, and nothing worth keeping.
        if progress.step != Page::Welcome || state_dir.exists() {
            progress
                .save(&state_dir)
                .map_err(|e| format!("The step could not be saved ({e})."))?;
            guide.kept = true;
        }
        if progress.step != guide.progress.step {
            // Something may have changed since the last look.
            lock(&self.now).look.ended = None;
            guide.first.set(First {
                since: Instant::now(),
                arrived: false,
                ..guide.first.get()
            });
        }
        guide.progress = progress;
        Ok(())
    }

    /// What setup's small buttons and boxes do.
    pub(super) fn note(&mut self, action: Action) -> Result<(), String> {
        if matches!(action, Action::ChooseModel(_)) && lock(&self.now).getting.is_some() {
            return Err("utter is downloading a model. Cancel that first.".into());
        }
        let shown = self.model_to_get().map(|e| e.id);
        self.keep_progress(|p| match action {
            Action::Back => p.step = p.step.back().unwrap_or(p.step),
            Action::Later(what) => p.leave(what),
            Action::ChooseModel(id) => p.choose(id),
            Action::Accept(on) => {
                // For the model on screen, also if the settings name another one later.
                p.model = p.model.or(shown);
                p.accepted = on;
            }
            Action::AtLoginLater(on) => p.login = on,
            _ => {}
        })
    }

    /// Asks macOS for a permission, at most as often as `utter setup` does.
    pub(super) fn ask_for(&mut self, what: Permission) -> Result<(), String> {
        let mut again = false;
        self.keep_progress(|p| again = p.try_once_more(what))?;
        if !again {
            return Ok(());
        }
        let grant = {
            let look = &mut lock(&self.now).look;
            // The user needs a moment.
            look.ended = Some(Instant::now());
            let seen = look.seen.as_ref().and_then(Option::as_ref);
            seen.map_or(UNKNOWN, grants_of).of(what)
        };
        self.set_up(what, grant)
    }

    /// Does what belongs to the end of the step on screen, and goes to the next one.
    pub(super) fn next_step(&mut self) -> Result<(), String> {
        let Some(progress) = self.setup.as_ref().map(|g| g.progress) else {
            return Ok(());
        };
        match progress.step {
            Page::Welcome => {
                setup_cmd::prepare(&self.home).map_err(said)?;
            }
            Page::Permissions => {}
            Page::Model => {
                if let Some(entry) = self.model_to_get() {
                    self.use_model(entry.id)?;
                }
                self.start_with_grants()?;
            }
            Page::TryIt => {
                if progress.login {
                    self.act(Action::LoginOn)?;
                } else if self.outside.at_login(&self.home) {
                    self.act(Action::LoginOff)?;
                }
                Progress::forget(&self.home.state_dir())
                    .map_err(|e| format!("Setup could not be ended ({e})."))?;
                self.setup = None;
                return Ok(());
            }
        }
        self.keep_progress(|p| p.step = p.step.next().unwrap_or(p.step))
    }

    /// Starts utter. One that runs already is restarted if it does not know about the
    /// permissions as they are now.
    fn start_with_grants(&mut self) -> Result<(), String> {
        let running = self.last.get().0;
        if !running {
            return self.act(Action::Start);
        }
        let seen = doctor_cmd::trusted_permissions(&self.home, true);
        let fresh = lock(&self.now).look.seen.clone().flatten();
        if fresh.is_some_and(|fresh| setup_cmd::is_stale(&fresh, seen.as_ref())) {
            return self.act(Action::Restart);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Stub, answering, log, ready, test_models, wait_until};
    use super::*;
    use crate::models_cmd::tests::{SPEECH, server};
    use Grant::{Allowed, Denied, NotAsked};

    fn perms(mic: Grant, keys: Grant, paste: Grant) -> Permissions {
        Permissions {
            pid: 1,
            build: "b".into(),
            microphone: mic,
            input_monitoring: keys,
            post_events: paste,
        }
    }

    fn all() -> Vec<Option<Permissions>> {
        vec![Some(perms(Allowed, Allowed, Allowed))]
    }

    /// A Mac without utter, not even its folder; `looks` is what macOS says.
    fn new_mac(looks: Vec<Option<Permissions>>) -> (tempfile::TempDir, RealDaemon<Stub>) {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        (dir, open(home, looks, false))
    }

    /// Opens a window for `home`.
    fn open(home: UtterHome, looks: Vec<Option<Permissions>>, again: bool) -> RealDaemon<Stub> {
        let stub = Stub::default();
        *stub.looks.lock().expect("looks") = looks;
        let mut d = RealDaemon::new(home, stub, again);
        test_models(&mut d);
        d
    }

    fn step(d: &RealDaemon<Stub>) -> Option<Page> {
        d.setup_state().map(|s| s.progress.step)
    }

    fn seen(d: &RealDaemon<Stub>, what: Seen) {
        wait_until(d, |s| s.setup.is_some_and(|s| s.seen == what));
    }

    /// Goes on to the model, with every permission.
    fn at_the_model(d: &mut RealDaemon<Stub>) {
        d.act(Action::Next).expect("welcome");
        wait_until(d, |s| s.setup.is_some_and(|s| s.may_go_on(true)));
        d.act(Action::Next).expect("permissions");
        assert_eq!(step(d), Some(Page::Model));
    }

    #[test]
    fn a_new_mac_goes_from_nothing_to_a_running_utter() {
        let (_dir, mut d) = new_mac(all());
        assert_eq!(step(&d), Some(Page::Welcome));
        assert!(!d.home.root().exists(), "looking makes no folder");
        at_the_model(&mut d);
        assert!(d.home.clients_dir().join("cli.token").exists());
        assert!(log(&d).is_empty(), "nothing was started yet");
        assert!(d.act(Action::Next).is_err(), "there is no model");

        d.base = Some(server());
        assert!(d.act(Action::Download("m-small")).is_err(), "no licence");
        d.act(Action::Accept(true)).expect("ticked");
        d.act(Action::Download("m-small")).expect("started");
        wait_until(&d, |s| s.setup.is_some_and(|s| s.ready));
        assert_eq!(d.failure(), None);
        d.act(Action::Next).expect("model");
        assert_eq!(step(&d), Some(Page::TryIt));
        let config = load_config(&d.home.config_file()).expect("valid");
        assert_eq!(config.model.expect("chosen").as_str(), "m-small");
        wait_until(&d, |s| !matches!(s.run, Run::Changing(_)));
        assert_eq!(log(&d), ["Start"], "not at login before the user saw that");

        d.act(Action::Next).expect("done");
        wait_until(&d, |s| !matches!(s.run, Run::Changing(_)));
        assert_eq!(log(&d), ["Start", "Enable"]);
        assert_eq!(d.state().setup, None, "the settings");
        let d = open(d.home.clone(), all(), false);
        assert_eq!(step(&d), None, "and so in the next window");
        let d = open(d.home.clone(), all(), true);
        assert_eq!(step(&d), Some(Page::Welcome), "unless asked for");
    }

    #[test]
    fn the_model_picked_in_setup_is_the_one_downloaded_and_used() {
        let (_dir, mut d) = new_mac(all());
        d.base = Some(server());
        assert!(d.act(Action::ChooseModel("m-other")).is_err(), "too early");
        at_the_model(&mut d);
        let model = |d: &RealDaemon<Stub>| d.setup_state().map(|s| s.model);
        assert_eq!(model(&d), Some("m-small"), "recommended");
        d.act(Action::Accept(true)).expect("ticked");
        d.act(Action::ChooseModel("m-other")).expect("picked");
        assert_eq!(model(&d), Some("m-other"));
        assert!(d.act(Action::Download("m-other")).is_err(), "no licence");
        d.act(Action::Accept(true)).expect("ticked");
        d.act(Action::Download("m-other")).expect("started");
        wait_until(&d, |s| s.setup.is_some_and(|s| s.ready));
        assert_eq!(d.failure(), None);
        d.act(Action::Next).expect("model");
        let config = load_config(&d.home.config_file()).expect("valid");
        assert_eq!(config.model.expect("chosen").as_str(), "m-other");
    }

    #[test]
    fn the_tick_holds_for_the_model_that_was_on_screen() {
        let (_dir, mut d) = new_mac(all());
        at_the_model(&mut d);
        d.act(Action::Accept(true)).expect("ticked");
        std::fs::write(d.home.config_file(), "model = \"m-other\"\n").expect("changed elsewhere");
        let setup = d.setup_state().expect("setup");
        assert_eq!((setup.model, setup.progress.accepted), ("m-small", true));
    }

    #[test]
    fn nothing_is_downloaded_before_the_permissions_were_passed() {
        let (_dir, mut d) = new_mac(vec![Some(perms(NotAsked, Denied, Denied))]);
        d.base = Some(server());
        d.act(Action::Accept(true)).expect("noted");
        assert!(d.act(Action::Download("m-small")).is_err(), "welcome");
        d.act(Action::Next).expect("welcome");
        assert!(d.act(Action::Download("m-small")).is_err(), "permissions");
        seen(
            &d,
            Seen::Grants(grants_of(&perms(NotAsked, Denied, Denied))),
        );
        assert!(d.act(Action::Next).is_err(), "nothing was allowed or left");
        assert!(d.state().disk.is_empty());
        for what in Permission::ALL {
            d.act(Action::Later(what)).expect("left");
        }
        d.act(Action::Next).expect("goes on without them");
        assert_eq!(step(&d), Some(Page::Model));
    }

    #[test]
    fn a_permission_is_asked_for_three_times_and_ticked_by_itself() {
        let off = perms(Allowed, Denied, Denied);
        let (_dir, mut d) = new_mac(vec![Some(off.clone())]);
        d.act(Action::Next).expect("welcome");
        seen(&d, Seen::Grants(grants_of(&off)));
        for _ in 0..5 {
            d.act(Action::SetUp(Permission::Keys)).expect("asked");
        }
        wait_until(&d, |_| log(&d).len() == 3);
        // Allowed in System Settings meanwhile; nobody clicks anything.
        let on = perms(Allowed, Allowed, Denied);
        *d.outside.looks.lock().expect("looks") = vec![None, Some(on.clone())];
        seen(&d, Seen::Grants(grants_of(&on)));
        d.act(Action::SetUp(Permission::Paste)).expect("asked");
        wait_until(&d, |_| log(&d).len() == 4);
        assert_eq!(
            log(&d),
            [
                "set up Keys Denied",
                "set up Keys Denied",
                "set up Keys Denied",
                "set up Paste Denied"
            ]
        );
    }

    /// Each look opens a program, so there is none without a reason.
    #[test]
    fn macos_is_looked_at_again_only_while_the_user_is_busy_with_it() {
        let off = perms(NotAsked, Denied, Denied);
        let (_dir, mut d) = new_mac(vec![
            Some(off.clone()),
            Some(perms(Allowed, Denied, Denied)),
        ]);
        std::thread::sleep(Duration::from_millis(50));
        assert!(d.state().setup.is_some_and(|s| s.seen == Seen::Looking));
        d.act(Action::Next).expect("welcome");
        seen(&d, Seen::Grants(grants_of(&off)));
        let ended = |d: &RealDaemon<Stub>| lock(&d.now).look.ended.expect("ended");
        let first = ended(&d);
        lock(&d.now).look.ended = first.checked_sub(AGAIN * 2);
        d.state();
        assert!(!lock(&d.now).look.under_way, "nothing was asked for");
        d.act(Action::SetUp(Permission::Mic)).expect("asked");
        d.state();
        assert!(!lock(&d.now).look.under_way, "the user needs a moment");
        lock(&d.now).look.ended = first.checked_sub(AGAIN * 2);
        seen(&d, Seen::Grants(grants_of(&perms(Allowed, Denied, Denied))));
    }

    #[test]
    fn a_look_that_fails_does_not_stop_setup() {
        let (_dir, mut d) = new_mac(vec![None]);
        d.act(Action::Next).expect("welcome");
        seen(&d, Seen::Failed);
        d.act(Action::Next).expect("goes on");
        assert_eq!(step(&d), Some(Page::Model));
    }

    #[test]
    fn the_next_window_goes_on_at_the_same_step() {
        let (_dir, mut d) = new_mac(vec![Some(perms(Allowed, Allowed, Denied))]);
        d.act(Action::Next).expect("welcome");
        wait_until(&d, |s| s.setup.is_some_and(|s| s.seen != Seen::Looking));
        d.act(Action::Later(Permission::Paste)).expect("skipped");
        let home = d.home.clone();
        drop(d);
        let mut d = open(
            home.clone(),
            vec![Some(perms(Allowed, Allowed, Denied))],
            false,
        );
        assert_eq!(step(&d), Some(Page::Permissions));
        wait_until(&d, |s| s.setup.is_some_and(|s| s.may_go_on(true)));
        d.act(Action::Next).expect("permissions");
        drop(d);
        let mut d = open(home, all(), false);
        assert_eq!(step(&d), Some(Page::Model));
        d.act(Action::Back).expect("back");
        assert_eq!(step(&d), Some(Page::Permissions));
        // Changed in System Settings meanwhile, without a click here.
        seen(
            &d,
            Seen::Grants(grants_of(&perms(Allowed, Allowed, Allowed))),
        );
        *d.outside.looks.lock().expect("looks") = vec![Some(perms(Denied, Denied, Denied))];
        d.act(Action::Next).expect("next");
        d.act(Action::Back).expect("back");
        seen(&d, Seen::Grants(grants_of(&perms(Denied, Denied, Denied))));
    }

    #[test]
    fn closing_the_window_stops_the_download_and_setup_offers_it_again() {
        let (_dir, mut d) = new_mac(all());
        at_the_model(&mut d);
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = silent.local_addr().expect("addr").port();
        d.base = Some(format!("http://127.0.0.1:{port}"));
        d.act(Action::Accept(true)).expect("ticked");
        d.act(Action::Download("m-small")).expect("started");
        let home = d.home.clone();
        let before = Instant::now();
        drop(d);
        assert!(before.elapsed() < Duration::from_secs(10), "stopped");
        let mut d = open(home, all(), false);
        let setup = d.setup_state().expect("setup");
        assert_eq!(setup.progress.step, Page::Model);
        assert!(!setup.ready && !setup.found);
        assert!(setup.progress.accepted, "the licences stay accepted");
        d.base = Some(server());
        d.act(Action::Download("m-small")).expect("again");
        wait_until(&d, |s| s.setup.is_some_and(|s| s.ready));
    }

    #[test]
    fn a_model_that_is_here_is_checked_and_not_downloaded() {
        let (_dir, mut d) = new_mac(all());
        at_the_model(&mut d);
        std::fs::write(d.home.models_dir().join("m-small.gguf"), SPEECH).expect("model");
        assert!(d.setup_state().is_some_and(|s| s.found && !s.ready));
        d.act(Action::Accept(true)).expect("ticked");
        // Only the silence detector is missing, and nothing answers at the test's address:
        // the model itself is there without it.
        d.act(Action::Download("m-small")).expect("started");
        wait_until(&d, |_| lock(&d.now).getting.is_none());
        let speech = setup_cmd::default_model(d.list).expect("model");
        assert!(download::is_verified(&d.home, speech), "taken as it is");
        let state = d.setup_state().expect("setup");
        assert!(!state.ready && state.found, "not without all its files");
        d.base = Some(server());
        d.act(Action::Download("m-small")).expect("started");
        wait_until(&d, |s| s.setup.is_some_and(|s| s.ready));
    }

    /// As in `utter setup`: a utter that runs already learns about new permissions only
    /// when it starts again.
    #[test]
    fn a_running_utter_is_restarted_only_for_new_permissions() {
        for (told, commands) in [(false, vec!["Restart"]), (true, vec![])] {
            let (_dir, mut d) = new_mac(all());
            at_the_model(&mut d);
            d.base = Some(server());
            d.act(Action::Accept(true)).expect("ticked");
            d.act(Action::Download("m-small")).expect("started");
            wait_until(&d, |s| s.setup.is_some_and(|s| s.ready));
            answering(&d.home, ready(), serde_json::json!({}));
            if told {
                lock(&d.now).look.seen = None;
            }
            d.state();
            d.act(Action::Next).expect("model");
            wait_until(&d, |s| !matches!(s.run, Run::Changing(_)));
            assert_eq!(log(&d), commands);
        }
    }

    #[test]
    fn without_the_tick_utter_does_not_start_at_login() {
        let (_dir, mut d) = new_mac(all());
        d.home.ensure().expect("home");
        let mut progress = Progress::default();
        progress.step = Page::TryIt;
        progress.save(&d.home.state_dir()).expect("saved");
        d = open(d.home.clone(), all(), false);
        d.act(Action::AtLoginLater(false)).expect("noted");
        d.act(Action::Next).expect("done");
        assert_eq!(d.state().setup, None);
        assert!(log(&d).is_empty(), "{:?}", log(&d));
    }

    #[test]
    fn the_box_for_login_keeps_what_the_user_chose() {
        // Unticked, closed and opened again.
        let (_dir, mut d) = new_mac(all());
        d.home.ensure().expect("home");
        d.act(Action::AtLoginLater(false)).expect("noted");
        let d = open(d.home.clone(), all(), false);
        assert!(!d.setup.as_ref().expect("setup").progress.login);
        // Setup once more, on a Mac where utter does not start at login.
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        setup_cmd::prepare(&home).expect("folders and token");
        std::fs::write(home.config_file(), "model = \"m-small\"\n").expect("config");
        let d = open(home, all(), true);
        assert!(!d.setup.as_ref().expect("setup").progress.login);
    }

    #[test]
    fn setup_opens_by_itself_only_when_it_was_never_done() {
        let dir = tempfile::tempdir().expect("dir");
        let home = UtterHome::at(dir.path().join("h"));
        assert!(!was_set_up(&home));
        setup_cmd::prepare(&home).expect("folders and token");
        assert!(!was_set_up(&home), "no model was chosen");
        std::fs::write(home.config_file(), "model = \"m-small\"\n").expect("config");
        assert!(was_set_up(&home));
        std::fs::write(home.config_file(), "sounds = maybe\n").expect("config");
        assert!(was_set_up(&home), "a mistake is for the settings pages");
    }

    /// Text the user pasted themselves does not show that utter works.
    #[test]
    fn it_works_only_after_utter_finished_a_dictation() {
        let secs = Duration::from_secs;
        for (last_job, worked) in [
            (serde_json::Value::Null, false),
            (serde_json::json!({"age_s": 60}), false),
            (serde_json::json!({"age_s": 2}), true),
        ] {
            let (_dir, mut d) = new_mac(all());
            d.act(Action::Next).expect("welcome");
            let guide = d.setup.as_mut().expect("setup");
            guide.progress.step = Page::TryIt;
            let first = guide.first.get();
            guide.first.set(First {
                since: Instant::now().checked_sub(secs(30)).expect("uptime"),
                ..first
            });
            let status = serde_json::json!({"last_job": last_job});
            answering(&d.home, ready(), status);
            let tried = |d: &RealDaemon<Stub>| d.setup_state().map(|s| s.progress.tried);
            assert_eq!(tried(&d), Some(false), "no words arrived yet");
            d.act(Action::Tried).expect("noted");
            assert_eq!(tried(&d), Some(worked), "{last_job}");
        }
        let job = serde_json::json!({"age_s": 3});
        assert!(
            !ended_within(&job, secs(3)),
            "it may have ended just before"
        );
        assert!(ended_within(&job, secs(4)));
    }

    /// Its file would open setup again on a Mac that is set up.
    #[test]
    fn a_setup_finished_elsewhere_is_not_brought_back() {
        let (_dir, mut first) = new_mac(all());
        let mut other = open(first.home.clone(), all(), false);
        at_the_model(&mut other);
        let mut later = open(first.home.clone(), all(), false);
        assert_eq!(step(&later), Some(Page::Model));

        // As the last step does, here or in `utter setup`.
        let state_dir = other.home.state_dir();
        std::fs::write(other.home.config_file(), "model = \"m-small\"\n").expect("config");
        Progress::forget(&state_dir).expect("done");
        for (d, action) in [(&mut first, Action::Next), (&mut later, Action::Back)] {
            assert_eq!(step(d), None, "the settings");
            d.act(action).expect("nothing to do");
            assert!(!Progress::is_kept(&state_dir), "{action:?}");
        }
        // Somebody who wants to go through it again still can.
        let mut again = open(first.home.clone(), all(), true);
        at_the_model(&mut again);
        assert!(Progress::is_kept(&state_dir));
    }

    #[test]
    fn the_time_left_follows_the_speed() {
        let secs = Duration::from_secs;
        assert_eq!(minutes_left(secs(2), 50, 100), None, "too early");
        assert_eq!(minutes_left(secs(60), 0, 100), None);
        assert_eq!(minutes_left(secs(60), 100, 250), Some(3));
        assert_eq!(minutes_left(secs(60), 100, 1), Some(1));
        assert_eq!(minutes_left(secs(4000), 1, 700), None, "days");
    }
}
