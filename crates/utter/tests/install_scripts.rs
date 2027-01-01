//! `install.sh`, `scripts/*.sh` and `utter uninstall`, run in a folder of their own: a
//! temporary HOME, Applications and Homebrew, and `stand_in.sh` for every tool that would
//! change this Mac. `UTTER_TEST_DIR` makes the scripts use only those.

use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The tools the scripts may run. `cargo` and `cmake` too: nothing is built here.
const TOOLS: [&str; 14] = [
    "git",
    "launchctl",
    "lsregister",
    "tccutil",
    "security",
    "codesign",
    "getconf",
    "defaults",
    "sysctl",
    "uname",
    "xcode-select",
    "cargo",
    "open",
    "cmake",
];
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const KEYCHAIN: &str = "Library/Keychains/utter-signing.keychain-db";
const EXE: &str = "Contents/MacOS/utter";

/// A pretend Mac in a temporary folder.
struct Mac {
    dir: tempfile::TempDir,
    /// What the user's shell has on PATH before macOS's own folders.
    path: Vec<PathBuf>,
    shell: &'static str,
    /// CDPATH in the user's shell; the scripts are then started by a relative path.
    cdpath: Option<PathBuf>,
    /// The user is connected over SSH.
    ssh: bool,
}

/// How a run ended, and everything it printed.
struct Ran {
    code: Option<i32>,
    text: String,
}

impl Ran {
    fn ok(self) -> String {
        assert_eq!(self.code, Some(0), "{}", self.text);
        self.text
    }
    fn failed(self) -> String {
        assert!(self.code.is_some_and(|c| c != 0), "{}", self.text);
        self.text
    }
}

impl Mac {
    /// A Mac with the build tools and a signing identity, and nothing of utter's.
    fn new() -> Mac {
        Mac::in_folder("mac")
    }

    /// The same, in a folder whose name starts with `prefix`.
    fn in_folder(prefix: &str) -> Mac {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .expect("dir");
        let mac = Mac {
            path: vec![dir.path().join("homebrew/bin")],
            dir,
            shell: "/bin/zsh",
            cdpath: None,
            ssh: false,
        };
        for d in ["bin", "home", "Applications", "homebrew/bin", "fail"] {
            std::fs::create_dir_all(mac.at(d)).expect("folder");
        }
        for tool in TOOLS {
            mac.add_tool(&format!("bin/{tool}"));
        }
        mac.add_tool("homebrew/bin/brew");
        mac.write(&format!("home/{KEYCHAIN}"), "identity");
        mac.write("version", "1.0.0");
        mac
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }
    fn home(&self, path: &str) -> PathBuf {
        self.at("home").join(path)
    }
    fn write(&self, path: &str, text: &str) {
        let path = self.at(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(path, text).expect("write");
    }
    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.at(path)).unwrap_or_default()
    }
    fn add_tool(&self, path: &str) {
        let to = self.at(path);
        std::fs::create_dir_all(to.parent().expect("parent")).expect("folder");
        std::fs::write(&to, include_str!("stand_in.sh")).expect("stand-in");
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    /// Makes `tool` (or `tool-argument`) fail.
    fn fail(&self, tool: &str) {
        self.write(&format!("fail/{tool}"), "");
    }
    fn calls(&self) -> String {
        self.read("calls")
    }

    /// An installed utter.app, with `mark` as its version.
    fn app(&self, apps: &str, mark: &str) -> PathBuf {
        let app = format!("{apps}/utter.app");
        self.add_tool(&format!("{app}/{EXE}"));
        let exe = self.at(&app).join(EXE);
        let text = std::fs::read_to_string(&exe).expect("exe");
        std::fs::write(&exe, format!("{text}# {mark}\n")).expect("exe");
        self.write(
            &format!("{app}/Contents/Info.plist"),
            &format!(
                "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>local.utter</string>\
                 <key>CFBundleShortVersionString</key><string>{mark}</string></dict></plist>"
            ),
        );
        self.at(&app)
    }
    /// The version `app` was given, or `None` without an app.
    fn version(&self, app: &Path) -> Option<String> {
        let text = std::fs::read_to_string(app.join(EXE)).ok()?;
        text.lines()
            .last()
            .map(|l| l.trim_start_matches("# ").to_owned())
    }
    fn link(&self, at: &str, to: &Path) -> PathBuf {
        let at = self.at(at);
        std::fs::create_dir_all(at.parent().expect("parent")).expect("folder");
        symlink(to, &at).expect("link");
        at
    }
    /// utter set up and starting at login from `app`.
    fn set_up(&self, app: &Path) {
        self.write("home/.utter/config.toml", "model = \"some-model\"\n");
        self.write("home/.utter/clients/cli.token", "");
        self.write(
            "home/Library/LaunchAgents/local.utter.plist",
            &format!("<string>{}</string>", entry_path(app)),
        );
    }
    /// Makes every removal that names `path` fail.
    fn rm_fails_for(&self, path: &str) {
        self.add_tool("bin/rm");
        self.write("rm-fails", path);
    }
    /// Every file and link here with its contents, to compare before and after.
    fn everything(&self) -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).expect("dir") {
                let p = e.expect("entry").path();
                if p.ends_with("calls") {
                    continue;
                }
                if p.is_symlink() {
                    out.push(format!("{p:?} -> {:?}", std::fs::read_link(&p)));
                } else if p.is_dir() {
                    out.push(format!("{p:?}"));
                    walk(&p, out);
                } else {
                    out.push(format!("{p:?} {:?}", std::fs::read(&p)));
                }
            }
        }
        let mut out = Vec::new();
        walk(self.dir.path(), &mut out);
        out.sort();
        out
    }

    /// The one place that starts anything: always inside this folder.
    fn run(&self, mut cmd: Command, answers: &str) -> Ran {
        let system = SYSTEM_PATH.split(':').map(PathBuf::from);
        let path = std::env::join_paths(self.path.iter().cloned().chain(system)).expect("PATH");
        // Output in one stream, in order, as in a terminal.
        let out_path = self.at("output");
        let out = std::fs::File::create(&out_path).expect("output");
        cmd.env_clear();
        if let Some(cdpath) = &self.cdpath {
            cmd.env("CDPATH", cdpath);
        }
        if self.ssh {
            cmd.env("SSH_CONNECTION", "192.0.2.1 50000 192.0.2.2 22");
        }
        let mut child = cmd
            .env("UTTER_TEST_DIR", self.dir.path())
            .env("HOME", self.at("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("SHELL", self.shell)
            // As in Terminal: macOS's bash reads some characters differently with it.
            .env("LANG", "en_US.UTF-8")
            .env("PATH", path)
            .stdin(Stdio::piped())
            .stderr(out.try_clone().expect("output"))
            .stdout(out)
            .spawn()
            .expect("run");
        // A script that stopped early does not read its answers.
        let _ = child
            .stdin
            .take()
            .expect("stdin")
            .write_all(answers.as_bytes());
        let code = child.wait().expect("wait").code();
        let text = std::fs::read_to_string(&out_path).expect("output");
        std::fs::remove_file(&out_path).expect("output");
        Ran { code, text }
    }
    fn script(&self, name: &str, args: &[&str], answers: &str) -> Ran {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut cmd = Command::new("/bin/bash");
        if self.cdpath.is_some() {
            cmd.current_dir(root).arg(name).args(args);
        } else {
            cmd.arg(root.join(name)).args(args);
        }
        self.run(cmd, answers)
    }
    fn bundle(&self) -> Ran {
        self.script("scripts/bundle.sh", &[], "")
    }
    fn uninstall(&self, args: &[&str], answers: &str) -> Ran {
        self.script("scripts/uninstall.sh", args, answers)
    }
}

/// The path of `app`'s program as utter writes it into its login entry.
fn entry_path(app: &Path) -> String {
    let exe = std::fs::canonicalize(app.join(EXE)).expect("program");
    exe.display()
        .to_string()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('\'', "&apos;")
}

fn there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

// ---- scripts/bundle.sh ----

#[test]
fn the_scripts_refuse_a_test_folder_without_its_own_home() {
    let mac = Mac::new();
    for name in [
        "scripts/bundle.sh",
        "scripts/uninstall.sh",
        "scripts/signing-setup.sh",
        "install.sh",
    ] {
        let mut cmd = Command::new("/bin/bash");
        cmd.arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(name),
        );
        cmd.env_clear()
            .env("PATH", SYSTEM_PATH)
            .env("UTTER_TEST_DIR", mac.at("Applications"))
            .env("HOME", mac.at("home"));
        let out = cmd.stdin(Stdio::null()).output().expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains("HOME is not inside"),
            "{name}: {err}"
        );
    }
    assert_eq!(mac.calls(), "");
}

#[test]
fn a_first_install_goes_to_applications_and_says_what_is_next() {
    let mac = Mac::new();
    let text = mac.bundle().ok();
    let app = mac.at("Applications/utter.app");
    assert_eq!(mac.version(&app).as_deref(), Some("1.0.0"));
    assert!(text.contains("Installed. Next: utter setup"), "{text}");
    assert!(!there(&mac.home(".utter")), "setup makes it, not install");
    assert!(!there(&mac.home("Applications")), "not needed: {text}");
    assert_eq!(
        std::fs::read_link(mac.at("homebrew/bin/utter")).expect("link"),
        app.join(EXE)
    );
    assert!(
        !mac.calls().contains("utter restart"),
        "nothing ran before, so nothing starts"
    );
}

#[test]
fn install_uses_the_users_own_applications_folder_when_the_shared_one_is_closed() {
    let mac = Mac::new();
    let shared = mac.at("Applications");
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    let text = mac.bundle().ok();
    assert!(there(&mac.home("Applications/utter.app")), "{text}");
    assert!(
        text.contains("cannot write to") && text.contains("home/Applications"),
        "{text}"
    );
}

#[test]
fn install_never_replaces_another_app_called_utter() {
    let mac = Mac::new();
    mac.write(
        "Applications/utter.app/Contents/Info.plist",
        "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>com.example.other</string></dict></plist>",
    );
    let text = mac.bundle().ok();
    assert!(text.contains("another app"), "{text}");
    assert!(
        mac.read("Applications/utter.app/Contents/Info.plist")
            .contains("com.example.other")
    );
    assert!(there(&mac.home("Applications/utter.app")), "{text}");
}

#[test]
fn an_applications_folder_others_can_change_is_refused() {
    let mac = Mac::new();
    let apps = mac.at("Applications");
    std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    let err = mac.bundle().failed();
    assert!(err.contains("chmod go-w"), "{err}");
    let mode = std::fs::metadata(&apps).expect("apps").permissions().mode();
    assert_eq!(mode & 0o777, 0o777, "left as it was");
    assert_eq!(std::fs::read_dir(&apps).expect("apps").count(), 0);
}

#[test]
fn an_applications_folder_the_admin_group_can_change_is_fine() {
    let mac = Mac::new();
    let apps = mac.at("Applications");
    std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    if std::os::unix::fs::chown(&apps, None, Some(80)).is_err() {
        return; // this user is not an admin
    }
    mac.bundle().ok();
    let mode = std::fs::metadata(&apps).expect("apps").permissions().mode();
    assert_eq!(mode & 0o777, 0o775, "left as it was");
}

#[test]
fn install_without_a_signing_identity_says_how_to_make_one() {
    let mac = Mac::new();
    std::fs::remove_file(mac.home(KEYCHAIN)).expect("no keychain");
    let err = mac.bundle().failed();
    assert!(
        err.contains("./install.sh") && err.contains("just signing-setup"),
        "{err}"
    );
    assert!(!there(&mac.at("Applications/utter.app")));
    assert!(!there(&mac.at("homebrew/bin/utter")));
}

#[test]
fn moving_from_the_users_folder_leaves_one_copy_and_moves_the_login_entry() {
    // Characters that the login entry holds escaped.
    let mac = Mac::in_folder("a&b'c<d");
    let old = mac.app("home/Applications", "0.9.0");
    mac.set_up(&old);
    let old_link = mac.link("home/.cargo/bin/utter", &old.join(EXE));
    mac.write("loaded", "gui/501/local.utter = {\n\tpid = 42\n}\n");
    let text = mac.bundle().ok();
    let new = mac.at("Applications/utter.app");
    assert_eq!(mac.version(&new).as_deref(), Some("1.0.0"));
    assert!(!there(&old), "{text}");
    assert!(text.contains("Removed the old copy"), "{text}");
    let entry = mac.read("home/Library/LaunchAgents/local.utter.plist");
    assert!(entry.contains(&entry_path(&new)), "{entry}");
    assert!(!there(&old_link), "the old link is gone: {text}");
    assert!(there(&mac.at("homebrew/bin/utter")));
    assert!(mac.calls().contains("utter restart"), "it was running");
    assert!(
        mac.calls()
            .contains(&format!("lsregister -u {}", old.display())),
        "macOS forgets the old copy"
    );
}

#[test]
fn the_old_copy_stays_while_the_login_entry_still_needs_it() {
    let mac = Mac::new();
    let old = mac.app("home/Applications", "0.9.0");
    mac.set_up(&old);
    // `utter service refresh` fails, so the entry keeps naming the old copy.
    mac.fail("utter-service");
    let text = mac.bundle().failed();
    assert_eq!(mac.version(&old).as_deref(), Some("0.9.0"), "{text}");
    assert!(text.contains("still starts"), "{text}");
}

#[test]
fn a_failed_build_or_signature_keeps_the_old_app() {
    for (fail, bad) in [
        ("cargo-build", None),
        ("codesign---force", None),
        ("", Some("Applications/.utter.app.new")),
        // Found only after the swap: rolled back.
        ("", Some("Applications/utter.app")),
    ] {
        let mac = Mac::new();
        let app = mac.app("Applications", "0.9.0");
        let user_copy = mac.app("home/Applications", "0.8.0");
        if !fail.is_empty() {
            mac.fail(fail);
        }
        if let Some(bad) = bad {
            mac.write("bad-signature", &mac.at(bad).display().to_string());
        }
        let text = mac.bundle().failed();
        assert_eq!(
            mac.version(&app).as_deref(),
            Some("0.9.0"),
            "{fail} {bad:?}: {text}"
        );
        assert_eq!(mac.version(&user_copy).as_deref(), Some("0.8.0"), "{text}");
        assert!(!there(&mac.at("Applications/.utter.app.new")), "{text}");
        assert!(!there(&mac.at("Applications/.utter.app.old")), "{text}");
    }
}

#[test]
fn ctrl_c_during_an_install_keeps_the_old_app() {
    let verify_in_place = |mac: &Mac| {
        // The end of the call: the requirement, then the app in its place.
        format!("\" {}", mac.at("Applications/utter.app").display())
    };
    for in_place in [false, true] {
        let mac = Mac::new();
        let app = mac.app("Applications", "0.9.0");
        let during = if in_place {
            verify_in_place(&mac)
        } else {
            "codesign --force".to_owned()
        };
        mac.write("interrupt", &during);
        let ran = mac.bundle();
        assert_eq!(ran.code, Some(130), "{}", ran.text);
        assert!(mac.calls().contains(&during));
        assert_eq!(mac.version(&app).as_deref(), Some("0.9.0"), "{}", ran.text);
        assert!(!there(&mac.at("Applications/.utter.app.new")));
        assert!(!there(&mac.at("Applications/.utter.app.old")));
        assert!(mac.calls().contains("security lock-keychain"));
    }
}

#[test]
fn an_install_cut_off_in_the_swap_puts_the_old_app_back() {
    let mac = Mac::new();
    let app = mac.app("Applications", "0.9.0");
    std::fs::rename(&app, mac.at("Applications/.utter.app.old")).expect("cut off");
    mac.fail("cargo-build");
    mac.bundle().failed();
    assert_eq!(mac.version(&app).as_deref(), Some("0.9.0"));
}

#[test]
fn the_same_build_is_not_signed_again() {
    let mac = Mac::new();
    mac.bundle().ok();
    let signed = |mac: &Mac| mac.calls().matches("codesign --force").count();
    assert_eq!(signed(&mac), 1);
    let text = mac.bundle().ok();
    assert_eq!(signed(&mac), 1, "{text}");
    assert!(text.contains("already installed"), "{text}");
    mac.write("version", "1.0.1");
    mac.bundle().ok();
    assert_eq!(signed(&mac), 2);
    let app = mac.at("Applications/utter.app");
    assert_eq!(mac.version(&app).as_deref(), Some("1.0.1"));
}

#[test]
fn a_same_build_with_another_signature_is_signed_again() {
    for signature in ["0000000000000000000000000000000000000000", "changed"] {
        let mac = Mac::new();
        mac.bundle().ok();
        let file = "Applications/utter.app/Contents/_CodeSignature/CodeResources";
        let good = mac.read(file);
        mac.write(file, signature);
        let text = mac.bundle().ok();
        let signed = mac.calls().matches("codesign --force").count();
        assert_eq!(signed, 2, "{signature}: {text}");
        assert_eq!(mac.read(file), good);
    }
}

#[test]
fn a_failed_signature_says_what_to_do_about_a_forgotten_password() {
    let mac = Mac::new();
    mac.fail("codesign---force");
    let text = mac.bundle().failed();
    let command = format!(
        "security delete-keychain \"{}\"",
        mac.home(KEYCHAIN).display()
    );
    for said in [
        "forgot",
        &command,
        "./install.sh",
        "allow utter in macOS again",
    ] {
        assert!(text.contains(said), "{said}: {text}");
    }
}

#[test]
fn the_old_app_comes_back_even_when_a_removal_fails() {
    // The removal that fails, what goes wrong, and the exit code.
    for (rm, ctrl_c, code) in [
        (".utter.app.new", false, 1),
        ("/utter.app", false, 1),
        (".utter.app.new", true, 130),
        ("/utter.app", true, 130),
    ] {
        let mac = Mac::new();
        let app = mac.app("Applications", "0.9.0");
        mac.rm_fails_for(rm);
        if ctrl_c {
            mac.write("interrupt", &format!("\" {}", app.display()));
        } else {
            mac.write("bad-signature", &app.display().to_string());
        }
        let ran = mac.bundle();
        assert_eq!(ran.code, Some(code), "{rm} {ctrl_c}: {}", ran.text);
        assert_eq!(
            mac.version(&app).as_deref(),
            Some("0.9.0"),
            "{rm} {ctrl_c}: {}",
            ran.text
        );
        assert!(
            !there(&mac.at("Applications/.utter.app.old")),
            "{}",
            ran.text
        );
    }
}

#[test]
fn the_old_app_is_said_to_be_back_only_when_it_is() {
    for old in [true, false] {
        let mac = Mac::new();
        let app = mac.at("Applications/utter.app");
        if old {
            mac.app("Applications", "0.9.0");
        }
        mac.write("bad-signature", &app.display().to_string());
        let text = mac.bundle().failed();
        assert_eq!(text.contains("back in place"), old, "{text}");
        assert_eq!(there(&app), old);
    }
}

#[test]
fn leftovers_that_cannot_be_removed_do_not_stop_an_install() {
    // Left by an earlier install, or by this one; or the copy in the other folder.
    for (before, rm) in [
        (Some("Applications/.utter.app.new"), ".utter.app.new"),
        (Some("Applications/.utter.app.old"), ".utter.app.old"),
        (None, ".utter.app.old"),
        (Some("home/Applications/.utter.app.old"), ".utter.app.old"),
        (None, "home/Applications/utter.app"),
    ] {
        let mac = Mac::new();
        let app = mac.app("Applications", "0.9.0");
        mac.app("home/Applications", "0.8.0");
        if let Some(before) = before {
            mac.write(&format!("{before}/x"), "");
        }
        mac.rm_fails_for(rm);
        let text = mac.bundle().ok();
        assert_eq!(mac.version(&app).as_deref(), Some("1.0.0"), "{rm}: {text}");
        assert!(text.contains("Could not remove"), "{rm}: {text}");
    }
}

#[test]
fn another_users_leftovers_are_left_alone() {
    let mac = Mac::new();
    // A link counts as its target's owner: here root.
    let theirs = [
        mac.link("Applications/.utter.app.new", Path::new("/usr/bin")),
        mac.link("Applications/.utter.app.old", Path::new("/usr/bin")),
        mac.link("home/Applications/.utter.app.old", Path::new("/usr/bin")),
    ];
    let text = mac.bundle().ok();
    for link in &theirs {
        assert!(there(link), "{}: {text}", link.display());
    }
    assert!(!there(&mac.home("Applications/utter.app")), "{text}");
    let app = mac.at("Applications/utter.app");
    assert_eq!(mac.version(&app).as_deref(), Some("1.0.0"));
    // An update beside them works too.
    mac.write("version", "1.0.1");
    mac.bundle().ok();
    assert_eq!(mac.version(&app).as_deref(), Some("1.0.1"));
}

#[test]
fn cdpath_does_not_send_the_scripts_to_another_folder() {
    let mut mac = Mac::new();
    std::fs::create_dir_all(mac.at("decoy/scripts")).expect("decoy");
    mac.cdpath = Some(mac.at("decoy"));
    mac.bundle().ok();
    mac.script("scripts/../install.sh", &[], "1\n").ok();
    for script in [
        "install.sh",
        "scripts/bundle.sh",
        "scripts/signing-setup.sh",
        "scripts/uninstall.sh",
    ] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let text = std::fs::read_to_string(root.join(script)).expect(script);
        assert!(text.contains("\nunset CDPATH\n"), "{script}");
    }
}

#[test]
fn the_command_link_takes_folders_in_a_fixed_order_whatever_their_order_on_path() {
    for (on_path, want) in [
        (
            &["homebrew/bin", "home/.cargo/bin", "home/.local/bin"][..],
            "homebrew/bin",
        ),
        (
            &["home/.local/bin", "home/.cargo/bin"][..],
            "home/.cargo/bin",
        ),
        (&["home/.local/bin"][..], "home/.local/bin"),
    ] {
        let mut mac = Mac::new();
        for d in on_path {
            std::fs::create_dir_all(mac.at(d)).expect("bin");
        }
        mac.path = on_path.iter().map(|d| mac.at(d)).collect();
        let text = mac.bundle().ok();
        for d in ["homebrew/bin", "home/.cargo/bin", "home/.local/bin"] {
            assert_eq!(
                there(&mac.at(d).join("utter")),
                d == want,
                "{d} for {on_path:?}"
            );
        }
        assert!(!text.contains("export PATH"), "{text}");
    }
}

#[test]
fn without_a_folder_on_path_the_exact_line_to_add_is_shown() {
    for (shell, want) in [
        (
            "/bin/zsh",
            r#"echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc"#,
        ),
        (
            "/bin/bash",
            r#"echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bash_profile"#,
        ),
        ("/opt/homebrew/bin/fish", "fish_add_path ~/.local/bin"),
    ] {
        let mut mac = Mac::new();
        mac.path = Vec::new();
        mac.shell = shell;
        let text = mac.bundle().ok();
        assert!(there(&mac.home(".local/bin/utter")));
        assert!(!there(&mac.at("homebrew/bin/utter")));
        assert!(text.contains(want), "{text}");
        // `utter` alone would not be found yet.
        let next = format!("Next: {} setup", mac.home(".local/bin/utter").display());
        assert!(text.contains(&next), "{text}");
    }
}

#[test]
fn a_folder_on_path_that_is_not_writable_is_passed_over() {
    let mut mac = Mac::new();
    std::fs::create_dir_all(mac.home(".cargo/bin")).expect("bin");
    mac.path.push(mac.home(".cargo/bin"));
    let brew = mac.at("homebrew/bin");
    std::fs::set_permissions(&brew, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    mac.bundle().ok();
    assert!(there(&mac.home(".cargo/bin/utter")));
}

#[test]
fn a_file_that_is_not_utters_link_is_never_replaced() {
    let mut mac = Mac::new();
    mac.path.push(mac.home(".cargo/bin"));
    mac.path.push(mac.home(".local/bin"));
    mac.write("homebrew/bin/utter", "someone else's");
    std::fs::set_permissions(
        mac.at("homebrew/bin/utter"),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("chmod");
    mac.link("home/.cargo/bin/utter", Path::new("/usr/bin/true"));
    mac.link("home/.local/bin/utter", Path::new("/nowhere/utter"));
    let text = mac.bundle().ok();
    assert_eq!(mac.read("homebrew/bin/utter"), "someone else's");
    for (at, to) in [
        (".cargo/bin/utter", "/usr/bin/true"),
        (".local/bin/utter", "/nowhere/utter"),
    ] {
        assert_eq!(
            std::fs::read_link(mac.home(at)).expect("link"),
            Path::new(to)
        );
    }
    assert!(text.contains("not utter's"), "{text}");
    let exe = mac.at("Applications/utter.app").join(EXE);
    assert!(
        text.contains(&format!("Next: {} setup", exe.display())),
        "{text}"
    );

    // One free folder: used, with a warning that another `utter` comes first.
    std::fs::remove_file(mac.home(".cargo/bin/utter")).expect("free");
    let text = mac.bundle().ok();
    assert!(there(&mac.home(".cargo/bin/utter")));
    assert!(text.contains("comes first"), "{text}");
}

#[test]
fn only_utters_own_cargo_install_is_removed() {
    let mac = Mac::new();
    mac.write("cargo-installed", "utter v0.3.0:\n    utter\n");
    mac.bundle().ok();
    assert!(!mac.calls().contains("cargo uninstall"), "someone else's");
    mac.write(
        "cargo-installed",
        "utter v0.3.0 (/Users/x/code/utter):\n    utter\n",
    );
    mac.bundle().ok();
    assert!(
        !mac.calls().contains("cargo uninstall"),
        "someone else's, from a folder"
    );
    mac.write(
        "cargo-installed",
        "utter v0.1.0 (/Users/x/git/utter/crates/utter):\n    utter\n",
    );
    mac.bundle().ok();
    assert!(mac.calls().contains("cargo uninstall utter"));
}

// ---- scripts/signing-setup.sh ----

#[test]
fn the_password_rule_is_said_before_the_password_is_asked() {
    let mac = Mac::new();
    std::fs::remove_file(mac.home(KEYCHAIN)).expect("no keychain");
    let text = mac
        .script(
            "scripts/signing-setup.sh",
            &[],
            "y\nlong enough\nlong enough\n",
        )
        .ok();
    let rule = text.find("at least 8 characters").expect("rule");
    let asked = text.find("Choose a password").expect("question");
    assert!(rule < asked, "{text}");
    assert!(text.contains("every update"), "{text}");
    assert!(
        mac.read("security-input")
            .contains("create-keychain -p \"long enough\"")
    );
    assert!(!mac.calls().contains("long enough"), "never an argument");
}

#[test]
fn a_short_or_mistyped_password_is_asked_again() {
    let mac = Mac::new();
    std::fs::remove_file(mac.home(KEYCHAIN)).expect("no keychain");
    let text = mac
        .script(
            "scripts/signing-setup.sh",
            &[],
            "y\nshort\nlong enough\nlong enuogh\nthird time\nthird time\n",
        )
        .ok();
    assert!(text.contains("too short"), "{text}");
    assert!(text.contains("not the same"), "{text}");
    let input = mac.read("security-input");
    assert!(
        input.contains("create-keychain -p \"third time\""),
        "{input}"
    );
}

#[test]
fn three_bad_passwords_stop_with_the_command_to_run_again() {
    for answers in [
        "y\nshort\nshort\nshort\n",
        "y\nlong enough\nlong enuogh\nlong enough\nlong enuogh\nlong enough\nlong enuogh\n",
        // The input ends (Ctrl-D).
        "y\n",
    ] {
        let mac = Mac::new();
        std::fs::remove_file(mac.home(KEYCHAIN)).expect("no keychain");
        let text = mac
            .script("scripts/signing-setup.sh", &[], answers)
            .failed();
        assert!(text.contains("just signing-setup"), "{text}");
        assert_eq!(mac.read("security-input"), "", "no keychain made");
        assert!(!there(&mac.home(KEYCHAIN)));
    }
}

#[test]
fn no_keychain_is_made_when_the_search_list_cannot_be_read() {
    for (list, exit) in [("", "1"), ("    \"/half.keychain-db\"\n", "1"), ("", "0")] {
        let mac = Mac::new();
        std::fs::remove_file(mac.home(KEYCHAIN)).expect("no keychain");
        mac.write("keychain-list", list);
        mac.write("keychain-list-exit", exit);
        let text = mac
            .script(
                "scripts/signing-setup.sh",
                &[],
                "y\nlong enough\nlong enough\n",
            )
            .failed();
        assert!(text.contains("list of keychains"), "{text}");
        assert_eq!(mac.read("security-input"), "", "no keychain made");
        assert!(!mac.calls().contains("-d user -s"), "the list is not set");
    }
}

// ---- install.sh ----

/// The answers a new user gives: continue, then a password twice.
const YES_AND_PASSWORD: &str = "y\nlong enough\nlong enough\n";

#[test]
fn install_sh_goes_from_nothing_to_setup() {
    let mac = Mac::new();
    std::fs::remove_file(mac.home(KEYCHAIN)).expect("no keychain");
    let text = mac.script("install.sh", &[], YES_AND_PASSWORD).ok();
    for said in [
        "Microphone",
        "Input Monitoring",
        "⌘V",
        "stay on this Mac",
        "opens no network port",
        "only to download",
        "open source",
        "[1/5] ",
        "[2/5] ",
        "[3/5] ",
        "[4/5] ",
        "[5/5] ",
        "at least 8 characters",
    ] {
        assert!(text.contains(said), "{said}: {text}");
    }
    assert!(there(&mac.at("Applications/utter.app")));
    let setup = text.find("WINDOW OPENS HERE").expect("setup");
    assert!(
        !text[..setup].contains("Next: utter setup"),
        "it is next anyway: {text}"
    );
    assert_eq!(text.matches("[y/N]").count(), 1, "one question: {text}");
    // The compiler's and codesign's own lines, and where the key is kept, are not shown.
    for hidden in ["Compiling", "replacing existing signature", "keychain-db"] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    assert!(mac.read("target/install-build.log").contains("Compiling"));
    assert!(!text.contains('\u{1b}'), "no colour outside a terminal");
    // (The folders of this pretend Mac have long names.)
    let folder = mac.dir.path().display().to_string();
    for line in text.lines().filter(|l| !l.contains(&folder)) {
        assert!(line.chars().count() <= 92, "{line}");
    }
}

#[test]
fn a_build_that_fails_shows_what_the_compiler_said() {
    let mac = Mac::new();
    mac.write("broken-code", "");
    let text = mac.script("install.sh", &[], "y\n").failed();
    assert!(text.contains("error: it does not compile"), "{text}");
    assert!(text.contains("install-build.log"), "{text}");
    assert!(text.contains("run ./install.sh again"), "{text}");
}

#[test]
fn install_sh_changes_nothing_after_a_no() {
    let mac = Mac::new();
    std::fs::remove_file(mac.home(KEYCHAIN)).expect("no keychain");
    let before = mac.everything();
    for answers in ["n\n", "\n", ""] {
        let text = mac.script("install.sh", &[], answers).ok();
        assert!(text.contains("Nothing was changed"), "{text}");
    }
    assert_eq!(mac.everything(), before);
}

#[test]
fn install_sh_stops_with_a_way_forward_when_something_is_missing() {
    let stop = |mac: &Mac, want: &str| {
        let text = mac.script("install.sh", &[], "y\nn\n").failed();
        assert!(text.contains(want), "{want}: {text}");
        assert!(!there(&mac.at("Applications/utter.app")), "{text}");
    };
    let mac = Mac::new();
    mac.fail("sysctl");
    stop(&mac, "Apple Silicon");
    let mac = Mac::new();
    mac.fail("xcode-select");
    stop(&mac, "xcode-select --install");
    let mac = Mac::new();
    std::fs::remove_file(mac.at("homebrew/bin/brew")).expect("no brew");
    stop(&mac, "https://brew.sh");
    // cmake and Rust: asked first, and a no installs nothing.
    for (tool, package) in [("cmake", "cmake"), ("cargo", "rustup")] {
        let mac = Mac::new();
        std::fs::remove_file(mac.at("bin").join(tool)).expect("missing");
        stop(&mac, &format!("brew install {package}"));
        assert!(!mac.calls().contains("brew install"), "{}", mac.calls());
    }
}

#[test]
fn install_sh_gets_cmake_and_rust_after_asking() {
    let mut mac = Mac::new();
    for tool in ["cmake", "cargo"] {
        std::fs::remove_file(mac.at("bin").join(tool)).expect("missing");
    }
    // Homebrew installed but not on the user's PATH: found for this run only.
    mac.path = Vec::new();
    let text = mac.script("install.sh", &[], "y\ny\ny\n").ok();
    let calls = mac.calls();
    assert!(
        calls.contains("brew install cmake") && calls.contains("brew install rustup"),
        "{calls}"
    );
    assert!(there(&mac.home(".local/bin/utter")), "{text}");
    let setup = text.find("WINDOW OPENS HERE").expect("setup");
    let note = text.find("export PATH").expect("note");
    assert!(note < setup, "{text}");
    assert_eq!(text.matches("export PATH").count(), 1, "{text}");

    // Again: everything is there, so nothing is asked or installed twice.
    let text = mac.script("install.sh", &[], "1\n").ok();
    assert_eq!(
        mac.calls().matches("brew install").count(),
        2,
        "{}",
        mac.calls()
    );
    assert!(text.contains("WINDOW OPENS HERE"), "{text}");
}

#[test]
fn install_sh_uses_rustups_own_folder() {
    let mac = Mac::new();
    std::fs::rename(mac.at("bin/cargo"), mac.at("cargo")).expect("move");
    std::fs::create_dir_all(mac.home(".cargo/bin")).expect("bin");
    std::fs::rename(mac.at("cargo"), mac.home(".cargo/bin/cargo")).expect("move");
    mac.script("install.sh", &[], "y\n").ok();
    assert!(!mac.calls().contains("brew install"), "{}", mac.calls());
}

#[test]
fn install_sh_says_how_to_go_on_after_a_failure() {
    let mac = Mac::new();
    mac.fail("cargo-build");
    let text = mac.script("install.sh", &[], "y\n").failed();
    assert!(text.contains("run ./install.sh again"), "{text}");
    assert!(!text.contains("WINDOW OPENS HERE"), "{text}");
}

#[test]
fn install_sh_offers_setup_again_when_it_was_already_done() {
    let mac = Mac::new();
    let app = mac.app("Applications", "0.9.0");
    mac.set_up(&app);
    let text = mac.script("install.sh", &[], "1\nn\n").ok();
    assert_eq!(mac.version(&app).as_deref(), Some("1.0.0"), "{text}");
    assert!(!text.contains("WINDOW OPENS HERE"), "{text}");
    let text = mac.script("install.sh", &[], "1\ny\n").ok();
    assert!(text.contains("WINDOW OPENS HERE"), "{text}");
}

#[test]
fn install_sh_ends_with_the_version_that_is_now_installed() {
    let last = |text: &str| text.trim_end().lines().last().unwrap_or("").to_owned();
    let mac = Mac::new();
    let text = mac.script("install.sh", &[], "y\n").ok();
    assert_eq!(last(&text), "✓ utter 1.0.0 is now installed", "{text}");
    // An update without setup.
    let mac = Mac::new();
    let app = mac.app("Applications", "0.9.0");
    mac.set_up(&app);
    let text = mac.script("install.sh", &[], "1\nn\n").ok();
    assert_eq!(last(&text), "✓ utter 1.0.0 is now installed", "{text}");
    // No tick when the setup failed, but what to do. (In the Terminal: the window did not open.)
    mac.fail("open");
    mac.fail("utter-setup");
    let text = mac.script("install.sh", &[], "1\ny\n").failed();
    assert!(!last(&text).contains('✓'), "{text}");
    assert!(
        last(&text).contains("utter 1.0.0 is now installed, but its setup"),
        "{text}"
    );
}

/// After an update utter checks its model; the installer does not end before that, except on
/// a busy Mac.
#[test]
fn install_sh_waits_for_the_check_of_the_model() {
    let mac = Mac::new();
    let text = mac.script("install.sh", &[], "y\n").ok();
    assert!(
        !text.contains("Checking the speech model"),
        "none yet: {text}"
    );
    let mac = Mac::new();
    let app = mac.app("Applications", "0.9.0");
    mac.set_up(&app);
    for (code, says) in [
        ("0", "✓ utter is ready to dictate"),
        ("3", "Your Mac seems busy"),
        ("4", "utter is not running"),
        ("1", "not ready to dictate"),
    ] {
        mac.write("model", code);
        let text = mac.script("install.sh", &[], "1\nn\n").ok();
        let at = |what: &str| {
            text.find(what)
                .unwrap_or_else(|| panic!("no {what}: {text}"))
        };
        assert!(at("Checking the speech model…") < at(says), "{text}");
        assert!(at(says) < at("✓ utter 1.0.0 is now installed"), "{text}");
    }
}

/// Setup is in utter's window. In the Terminal only where no window can be shown.
#[test]
fn install_sh_ends_by_opening_the_window() {
    let mac = Mac::new();
    let text = mac.script("install.sh", &[], "y\n").ok();
    let open = format!(
        "open -n -a {} --args window --page setup",
        mac.at("Applications/utter.app").display()
    );
    assert!(mac.calls().contains(&open), "{}", mac.calls());
    assert!(!text.contains("SETUP IN THE TERMINAL"), "{text}");
    // It opens by itself only for the setup.
    let mac = Mac::new();
    let app = mac.app("Applications", "0.9.0");
    mac.set_up(&app);
    mac.script("install.sh", &[], "1\nn\n").ok();
    assert!(!mac.calls().contains("open -n"), "{}", mac.calls());
    // Nor with "start at login" off, which leaves no login entry.
    std::fs::remove_file(mac.home("Library/LaunchAgents/local.utter.plist")).expect("entry");
    mac.script("install.sh", &[], "1\nn\n").ok();
    assert!(!mac.calls().contains("open -n"), "{}", mac.calls());
    // Without a model it was never finished.
    mac.write("home/.utter/config.toml", "sounds = true\n");
    mac.script("install.sh", &[], "1\n").ok();
    assert!(mac.calls().contains("open -n"), "{}", mac.calls());

    let mac = Mac::new();
    mac.fail("open");
    let text = mac.script("install.sh", &[], "y\n").ok();
    assert!(text.contains("SETUP IN THE TERMINAL"), "{text}");
    // Over SSH the window would open where nobody sees it.
    let mut mac = Mac::new();
    mac.ssh = true;
    let text = mac.script("install.sh", &[], "y\n").ok();
    let setup = text.find("SETUP IN THE TERMINAL").expect("setup");
    // Said before it: Ctrl-C there ends the installer, too.
    assert!(text[..setup].contains("utter setup"), "{text}");
    assert!(!mac.calls().contains("open -n"), "{}", mac.calls());
}

/// The version in the source folder the tests run in.
const HERE: &str = env!("CARGO_PKG_VERSION");

#[test]
fn install_sh_says_which_utter_is_installed_and_what_can_be_done() {
    let same = format!("utter {HERE} is already installed");
    let ahead = format!("newer than the {HERE} in this folder");
    for (installed, says, first) in [
        (HERE, &*same, "1) Reinstall"),
        ("0.9.10", "utter 0.9.10 is installed", "1) Update"),
        ("99.0.0", &*ahead, "1) Reinstall"),
        ("beta", "utter beta is installed", "1) Reinstall"),
    ] {
        for folder in ["Applications", "home/Applications"] {
            let mac = Mac::new();
            let app = mac.app(folder, installed);
            let before = mac.everything();
            // Return, 3 and the end of input all quit; anything else asks again.
            for answers in ["\n", "3\n", "", "x\n3\n"] {
                let text = mac.script("install.sh", &[], answers).ok();
                assert!(text.contains(says), "{installed}: {text}");
                assert!(text.contains(&app.display().to_string()), "{text}");
                assert!(text.contains(first), "{installed}: {text}");
                assert!(text.contains("2) Uninstall") && text.contains("3) Quit"));
                assert!(text.contains("Nothing was changed"), "{text}");
            }
            assert_eq!(mac.everything(), before);
        }
    }
}

#[test]
fn install_sh_tells_other_code_with_the_same_version_apart() {
    // The installed app's code (`None`: put there by an older installer), what git knows about
    // it, and what is said.
    let changed = "a1a1a1a1a1a1+0123456789ab";
    for (installed, known, says, first) in [
        (
            Some("c0c0c0c0c0c0"),
            None,
            "the same version",
            "1) Reinstall",
        ),
        (
            Some("a1a1a1a1a1a1"),
            Some("older"),
            "but newer code",
            "1) Update to the newer version",
        ),
        (
            Some(changed),
            Some("older"),
            "but newer code",
            "1) Update to the newer version",
        ),
        (
            None,
            None,
            "but newer code",
            "1) Update to the newer version",
        ),
        (
            Some("b2b2b2b2b2b2"),
            Some("newer"),
            "but older code",
            "1) Go back",
        ),
        (
            Some("d3d3d3d3d3d3"),
            None,
            "but different code",
            "1) Install",
        ),
        // Installed from a folder without git: nobody can tell which is newer.
        (Some("none"), None, "but different code", "1) Install"),
        (
            Some("not a commit; rm"),
            None,
            "but different code",
            "1) Install",
        ),
    ] {
        let mac = Mac::new();
        mac.write("commit", "c0c0c0c0c0c0\n");
        let app = mac.app("Applications", HERE);
        if let Some(code) = installed {
            mac.write(
                "Applications/utter.app/Contents/Resources/source-id",
                &format!("{code}\n"),
            );
            if let Some(file) = known {
                mac.write(file, code.split('+').next().expect("commit"));
            }
        }
        let text = mac.script("install.sh", &[], "3\n").ok();
        assert!(text.contains(says), "{installed:?}: {text}");
        assert!(text.contains(first), "{installed:?}: {text}");
        assert!(there(&app));
    }
    // Without git (a downloaded ZIP), only the version counts.
    let mac = Mac::new();
    mac.app("Applications", HERE);
    let text = mac.script("install.sh", &[], "3\n").ok();
    assert!(text.contains("the same version"), "{text}");
}

#[test]
fn an_install_writes_down_which_code_it_was_built_from() {
    let mac = Mac::new();
    let file = "Applications/utter.app/Contents/Resources/source-id";
    mac.bundle().ok();
    assert_eq!(mac.read(file), "none\n", "not a git folder");
    mac.write("commit", "c0c0c0c0c0c0\n");
    mac.write("version", "1.0.1");
    mac.bundle().ok();
    assert_eq!(mac.read(file), "c0c0c0c0c0c0\n");
    // Changes that are not committed count, too.
    mac.write("changes", " M install.sh\n");
    mac.write("version", "1.0.2");
    mac.bundle().ok();
    let changed = mac.read(file);
    assert!(changed.starts_with("c0c0c0c0c0c0+"), "{changed}");
    assert_eq!(changed.trim().len(), 25, "{changed}");
}

#[test]
fn install_sh_replaces_the_installed_utter_and_leaves_one() {
    for installed in ["0.9.10", HERE, "99.0.0"] {
        let mac = Mac::new();
        let app = mac.app("Applications", installed);
        let old = mac.app("home/Applications", "0.1.0");
        let text = mac.script("install.sh", &[], "1\n").ok();
        assert!(text.contains("two copies"), "{text}");
        assert_eq!(mac.version(&app).as_deref(), Some("1.0.0"), "{text}");
        assert!(!there(&old), "{text}");
        // Chosen already: it does not ask "Continue?" as well.
        assert!(!text.contains("Continue?"), "{text}");
    }
}

#[test]
fn install_sh_warns_before_going_back_to_an_older_version() {
    let mac = Mac::new();
    mac.app("Applications", "99.0.0");
    let text = mac.script("install.sh", &[], "3\n").ok();
    assert!(text.contains("go back to the older"), "{text}");
    assert!(text.contains("git pull"), "{text}");
}

#[test]
fn install_sh_can_uninstall_instead() {
    let mac = Mac::new();
    let app = mac.app("Applications", HERE);
    let text = mac.script("install.sh", &[], "2\nn\n").ok();
    assert!(there(&app), "uninstalling asks first: {text}");
    let text = mac.script("install.sh", &[], "2\ny\nn\n").ok();
    assert!(!there(&app), "{text}");
    assert!(!mac.calls().contains("cargo build"), "{}", mac.calls());
}

#[test]
fn install_sh_ignores_another_app_called_utter() {
    let mac = Mac::new();
    mac.write(
        "Applications/utter.app/Contents/Info.plist",
        "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>com.example.other</string></dict></plist>",
    );
    let text = mac.script("install.sh", &[], "n\n").ok();
    assert!(!text.contains("is installed"), "{text}");
    assert!(text.contains("Continue?"), "{text}");
}

// ---- scripts/uninstall.sh and `utter uninstall` ----

#[test]
fn uninstall_removes_everything_of_utters() {
    let mac = Mac::new();
    let app = mac.app("Applications", "1.0.0");
    let second = mac.app("home/Applications", "0.9.0");
    mac.set_up(&app);
    mac.write("loaded", "gui/501/local.utter = {\n\tpid = 42\n}\n");
    mac.write("home/Applications/.utter.app.new/x", "");
    mac.write("Applications/.utter.app.old/x", "");
    let links = [
        mac.link("homebrew/bin/utter", &app.join(EXE)),
        mac.link("home/.cargo/bin/utter", &second.join(EXE)),
        mac.link("home/.local/bin/utter", &app.join(EXE)),
    ];
    let text = mac.uninstall(&[], "y\nn\n").ok();
    for gone in [
        app,
        second,
        mac.home(".utter"),
        mac.home("Library/LaunchAgents/local.utter.plist"),
        mac.home("Applications/.utter.app.new"),
        mac.at("Applications/.utter.app.old"),
        mac.at("loaded"),
    ]
    .iter()
    .chain(&links)
    {
        assert!(!there(gone), "{}: {text}", gone.display());
    }
    assert!(mac.calls().contains("tccutil reset All local.utter"));
    assert!(
        there(&mac.home(KEYCHAIN)),
        "a no keeps the signing keychain"
    );
    let question = text.rfind("Also delete").expect("second question");
    assert!(
        text[question..]
            .lines()
            .next()
            .is_some_and(|l| l.contains(&mac.home(KEYCHAIN).display().to_string())),
        "{text}"
    );
    assert!(
        text.trim_end()
            .lines()
            .last()
            .is_some_and(|l| l.contains("Not removed") && l.contains("0.6 GB")),
        "{text}"
    );
    let asked = text.find("[y/N]").expect("question");
    for listed in [
        "login",
        "permissions",
        "utter.app",
        "homebrew/bin/utter",
        "~/.utter",
    ] {
        assert!(text[..asked].contains(listed), "{listed}: {text}");
    }
}

#[test]
fn uninstall_changes_nothing_without_a_yes() {
    let mac = Mac::new();
    let app = mac.app("Applications", "1.0.0");
    mac.set_up(&app);
    mac.link("homebrew/bin/utter", &app.join(EXE));
    let before = mac.everything();
    for answers in ["n\n", "\n", "", "maybe\n"] {
        let text = mac.uninstall(&[], answers).ok();
        assert!(text.contains("Nothing was removed"), "{text}");
    }
    let text = mac.uninstall(&["--all"], "y\n").failed();
    assert!(text.contains("--yes"), "{text}");
    assert_eq!(mac.everything(), before);
    let calls = mac.calls();
    for changes in ["tccutil", "lsregister", "bootout", "defaults"] {
        assert!(!calls.contains(changes), "{calls}");
    }
}

#[test]
fn uninstall_yes_asks_nothing_and_keeps_the_signing_keychain() {
    let mac = Mac::new();
    let app = mac.app("Applications", "1.0.0");
    mac.set_up(&app);
    let text = mac.uninstall(&["--yes"], "").ok();
    assert!(!text.contains("[y/N]"), "{text}");
    assert!(!there(&app) && !there(&mac.home(".utter")));
    assert!(there(&mac.home(KEYCHAIN)));
    assert!(text.contains("security delete-keychain"), "{text}");
}

#[test]
fn uninstall_deletes_the_signing_keychain_after_a_second_yes() {
    let mac = Mac::new();
    mac.app("Applications", "1.0.0");
    mac.uninstall(&[], "y\ny\n").ok();
    assert!(!there(&mac.home(KEYCHAIN)));
}

/// The window's box: there is no terminal to ask in.
#[test]
fn uninstall_deletes_the_signing_keychain_without_asking_when_told_to() {
    let mac = Mac::new();
    let app = mac.app("Applications", "1.0.0");
    mac.set_up(&app);
    let text = mac.uninstall(&["--yes", "--delete-keychain"], "").ok();
    assert!(!text.contains("[y/N]"), "{text}");
    assert!(!there(&app) && !there(&mac.home(".utter")));
    assert!(!there(&mac.home(KEYCHAIN)), "{text}");
    assert!(text.contains("Deleted the signing keychain."), "{text}");
    assert!(!text.contains("Kept"), "{text}");

    // Only together with --yes: alone it is a mistake, not half an answer.
    let mac = Mac::new();
    let before = mac.everything();
    for args in [
        &["--delete-keychain"][..],
        &["--delete-keychain", "--yes"],
        &["--yes --delete-keychain"],
        &["--yes", "--delete-keychain", "--yes"],
    ] {
        let ran = mac.uninstall(args, "y\ny\n");
        assert_eq!(ran.code, Some(2), "{args:?}: {}", ran.text);
    }
    assert_eq!(mac.everything(), before);
}

#[test]
fn uninstall_says_so_when_the_signing_keychain_cannot_be_deleted() {
    let mac = Mac::new();
    mac.fail("security-delete-keychain");
    let text = mac.uninstall(&["--yes", "--delete-keychain"], "").failed();
    assert!(
        text.contains("Could not delete utter's signing keychain"),
        "{text}"
    );
    assert!(!text.contains("utter is removed."), "{text}");
    assert!(
        text.contains("Not removed: the folder"),
        "to its end: {text}"
    );
}

#[test]
fn uninstall_resets_permissions_when_the_app_is_already_gone() {
    let mac = Mac::new();
    mac.write("home/.utter/config.toml", "");
    mac.write("home/.utter/state/local.utter.plist", "entry");
    let text = mac.uninstall(&["--yes"], "").ok();
    assert!(mac.calls().contains("tccutil reset All local.utter"));
    assert!(text.contains("permissions"), "{text}");
    assert!(!text.contains("System Settings"), "{text}");
    // Its login entry is gone although the app cannot do it.
    assert!(mac.calls().contains("bootout gui/"), "{}", mac.calls());
    assert!(!there(&mac.home(".utter")));
    // The app it made for macOS to find is gone again.
    assert_eq!(mac.read("registered"), "");
    let left = std::fs::read_dir(mac.home("Library/Caches")).map_or(0, Iterator::count);
    assert_eq!(left, 0);
}

#[test]
fn uninstall_says_what_to_do_by_hand_when_permissions_cannot_be_reset() {
    for with_app in [true, false] {
        let mac = Mac::new();
        if with_app {
            mac.app("Applications", "1.0.0");
        }
        mac.write("home/.utter/config.toml", "");
        mac.fail("tccutil");
        let text = mac.uninstall(&["--yes"], "").failed();
        assert!(
            text.contains("System Settings > Privacy & Security"),
            "{text}"
        );
        // The rest is still removed.
        assert!(!there(&mac.at("Applications/utter.app")), "{text}");
        assert!(!there(&mac.home(".utter")), "{text}");
    }
}

#[test]
fn uninstall_says_so_when_it_cannot_make_the_app_macos_must_find() {
    let mac = Mac::new();
    let caches = mac.home("Library/Caches");
    std::fs::create_dir_all(&caches).expect("caches");
    std::fs::set_permissions(&caches, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    let text = mac.uninstall(&["--yes"], "").failed();
    assert!(
        text.contains("System Settings > Privacy & Security"),
        "{text}"
    );
    // It stops at once: no try to make the app in another place.
    assert!(!text.contains("mkdir:") && !text.contains("cp:"), "{text}");
    assert!(!mac.calls().contains("lsregister -f"), "{}", mac.calls());
}

#[test]
fn uninstall_removes_utters_caches_and_preferences_by_exact_name() {
    let mac = Mac::new();
    let names = [
        "local.utter",
        "local.utter.worker",
        "local.utter.permtest",
        "other",
    ];
    for name in names {
        mac.write(&format!("cache/{name}/x"), "");
    }
    mac.uninstall(&["--yes"], "").ok();
    let left: Vec<bool> = names
        .iter()
        .map(|n| there(&mac.at("cache").join(n)))
        .collect();
    assert_eq!(left, [false, false, true, true]);
    assert!(mac.calls().contains("getconf DARWIN_USER_CACHE_DIR\n"));
    assert!(mac.calls().contains("defaults delete local.utter\n"));

    // An answer that is not a folder's full path is not used.
    for odd in ["", "\n", "cache/\n", "/\n"] {
        mac.write("cache/local.utter/x", "");
        mac.write("getconf", odd);
        let text = mac.uninstall(&["--yes"], "").ok();
        assert!(there(&mac.at("cache/local.utter")), "{odd:?}: {text}");
    }
}

#[test]
fn uninstall_deletes_only_a_keychain_with_utters_own_name() {
    let mac = Mac::new();
    mac.write("home/Library/Keychains/login.keychain-db", "passwords");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/uninstall.sh");
    for args in [&[][..], &["--yes", "--delete-keychain"]] {
        let mut cmd = Command::new("/bin/bash");
        cmd.arg("-c")
            .arg("export UTTER_SIGN_KEYCHAIN=\"$HOME/Library/Keychains/login.keychain-db\"; exec /bin/bash \"$0\" \"$@\"")
            .arg(&script)
            .args(args);
        let text = mac.run(cmd, "y\ny\ny\n").ok();
        assert!(!mac.calls().contains("delete-keychain"), "{text}");
        assert!(text.contains("security delete-keychain"), "{text}");
    }
    assert!(there(&mac.home("Library/Keychains/login.keychain-db")));
}

#[test]
fn uninstall_goes_on_when_utters_folder_cannot_be_deleted() {
    let mac = Mac::new();
    mac.write("home/.utter/config.toml", "");
    std::fs::create_dir_all(mac.at("cache/local.utter")).expect("cache");
    // Nothing in a folder without write permission can be deleted.
    let locked = mac.home(".utter/locked");
    mac.write("home/.utter/locked/file", "");
    let mode = |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m));
    mode(0o500).expect("lock");
    let ran = mac.uninstall(&["--yes"], "");
    mode(0o700).expect("unlock");
    assert_eq!(ran.code, Some(1), "{}", ran.text);
    assert!(
        ran.text.contains("Could not delete ~/.utter"),
        "{}",
        ran.text
    );
    assert!(!there(&mac.at("cache/local.utter")), "{}", ran.text);
    assert!(!ran.text.contains("utter is removed."), "{}", ran.text);
}

#[test]
fn uninstall_leaves_what_is_not_utters() {
    let mac = Mac::new();
    mac.write(
        "Applications/utter.app/Contents/Info.plist",
        "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>com.example.other</string></dict></plist>",
    );
    let cargo = mac.link("home/.cargo/bin/utter", Path::new("/usr/bin/true"));
    mac.write("homebrew/bin/utter", "someone else's");
    let text = mac.uninstall(&["--yes"], "").ok();
    assert!(there(&mac.at("Applications/utter.app")), "{text}");
    assert!(there(&cargo) && there(&mac.at("homebrew/bin/utter")));
    assert!(text.contains("cargo uninstall utter"), "{text}");
}

// Only in a debug build: a release build ignores UTTER_TEST_DIR, so this would remove the
// real utter.
#[cfg(debug_assertions)]
#[test]
fn utter_uninstall_runs_the_same_script_from_inside_the_app() {
    let mac = Mac::new();
    // The real program, inside the app that it removes.
    let app = mac.app("Applications", "1.0.0");
    std::fs::copy(env!("CARGO_BIN_EXE_utter"), app.join(EXE)).expect("program");
    mac.write("home/.utter/config.toml", "");
    let run = |args: &[&str], answers: &str| {
        let mut cmd = Command::new(app.join(EXE));
        cmd.arg("uninstall").args(args);
        mac.run(cmd, answers)
    };
    let text = run(&[], "n\n").ok();
    assert!(text.contains("Nothing was removed"), "{text}");
    assert!(there(&app) && there(&mac.home(".utter")));
    let text = run(&["--yes"], "").ok();
    assert!(!there(&app) && !there(&mac.home(".utter")), "{text}");
    assert!(mac.calls().contains("tccutil reset All local.utter"));
}
