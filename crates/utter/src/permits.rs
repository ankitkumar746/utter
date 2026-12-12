//! `utter setup`'s way to ask macOS for dictation's permissions: it opens utter.app (a
//! new, short-lived process each time) with `permissions-helper`, so macOS shows its
//! windows for utter and reports what a freshly started utter would have.

use std::path::PathBuf;
use std::process::Command;

use utter_app::permissions::Permissions;

use crate::setup_cmd::{Perm, PermissionHelper};

/// Opens `app` with fixed arguments and a per-run nonce.
pub struct AppHelper {
    app: PathBuf,
    state_dir: PathBuf,
    nonce: String,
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
        })
    }

    /// `open -n [-W] -a <app> --args permissions-helper --ask <what> --nonce <n>`.
    fn open(&self, what: &str, wait: bool) {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-n");
        if wait {
            cmd.arg("-W");
        }
        cmd.arg("-a")
            .arg(&self.app)
            .args(["--args", "permissions-helper", "--ask", what, "--nonce"])
            .arg(&self.nonce);
        let _ = cmd.status();
    }
}

impl PermissionHelper for AppHelper {
    fn request(&mut self, p: Perm) {
        match p {
            Perm::InputMonitoring => self.open("input-monitoring", false),
            Perm::Accessibility => self.open("accessibility", false),
            // The helper keeps the microphone open only until macOS's window is answered.
            Perm::Microphone => self.open("microphone", false),
        }
    }

    fn check(&mut self) -> Option<Permissions> {
        self.open("check", true);
        utter_app::permissions::read_check(&self.state_dir, &self.nonce)
    }
}
