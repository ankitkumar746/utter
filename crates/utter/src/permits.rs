//! `utter setup`'s way to ask macOS for dictation's permissions: it opens utter.app (a
//! new, short-lived process each time) with `permissions-helper`, so macOS shows its
//! windows for utter and reports what a freshly started utter would have.

use std::path::PathBuf;
use std::process::Command;

use utter_app::menu::Pane;
use utter_app::permissions::Permissions;

use crate::setup_cmd::{Perm, PermissionHelper};

/// Opens `app` with fixed arguments and a per-run nonce.
pub struct AppHelper {
    app: PathBuf,
    state_dir: PathBuf,
    nonce: String,
    /// macOS shows no window for these, so their Settings page is opened (27.3).
    open_settings: bool,
}

impl AppHelper {
    /// For the installed utter.app this command belongs to; `None` when it is not in a
    /// bundle (a development build), where macOS would not ask for utter.
    pub fn for_this_build(state_dir: PathBuf) -> Option<AppHelper> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        let app = crate::service::bundle_of(&exe)?.to_path_buf();
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).ok()?;
        let nonce = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Some(AppHelper {
            app,
            state_dir,
            nonce,
            open_settings: utter_app::macos::app_access::available(),
        })
    }

    /// `open -n [-W -g] -a <app> --args permissions-helper --ask <what> --nonce <n>`.
    fn open(&self, what: &str, wait: bool) {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-n");
        if wait {
            // In the background: the window looks every two seconds while the user is busy in
            // System Settings, which must stay in front.
            cmd.args(["-W", "-g"]);
        }
        cmd.arg("-a")
            .arg(&self.app)
            .args(["--args", "permissions-helper", "--ask", what, "--nonce"])
            .arg(&self.nonce)
            // `open -W` says "Unable to block on application" when the helper ends
            // before it is seen; the check below waits for the result itself.
            .stderr(std::process::Stdio::null());
        let _ = cmd.status();
    }
}

impl PermissionHelper for AppHelper {
    fn request(&mut self, p: Perm) {
        let mut page = None;
        match p {
            Perm::InputMonitoring => {
                self.open("input-monitoring", false);
                page = Some(Pane::InputMonitoring);
            }
            Perm::Accessibility => {
                self.open("accessibility", false);
                page = Some(Pane::Accessibility);
            }
            // The helper keeps the microphone open only until macOS's window is answered.
            Perm::Microphone => self.open("microphone", false),
        }
        if self.open_settings
            && let Some(page) = page
        {
            // The request first: it puts utter in the page's list.
            std::thread::sleep(std::time::Duration::from_secs(1));
            let _ = Command::new("/usr/bin/open").arg(page.url()).status();
        }
    }

    fn check(&mut self) -> Option<Permissions> {
        self.open("check", true);
        // `open -W` may return before the helper has written (see `open`).
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(p) = utter_app::permissions::read_check(&self.state_dir, &self.nonce) {
                return Some(p);
            }
            if std::time::Instant::now() >= until {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}
