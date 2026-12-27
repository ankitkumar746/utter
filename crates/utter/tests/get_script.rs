//! `get.sh`, the one-line install, with a pretend home, GitHub and release: a local
//! repository whose `install.sh` only says which version it is.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Net {
    dir: tempfile::TempDir,
}

impl Net {
    /// A pretend GitHub whose newest release is 1.0.0.
    fn new() -> Net {
        let net = Net {
            dir: tempfile::tempdir().expect("dir"),
        };
        for d in ["bin", "home", "repo"] {
            std::fs::create_dir(net.at(d)).expect("folder");
        }
        net.script("bin/xcode-select", "[ ! -e \"$UTTER_TEST_DIR/no-tools\" ]");
        net.script(
            "bin/curl",
            "[ -e \"$UTTER_TEST_DIR/offline\" ] && exit 6\n\
             for a; do url=$a; done\n\
             printf %s \"${url%/latest}/tag/$(cat \"$UTTER_TEST_DIR/newest\")\"",
        );
        net.git("repo", &["init", "-q"]);
        net.release("v1.0.0");
        net
    }

    /// The folder's real path, as the scripts see it.
    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().expect("path")
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root().join(path)
    }

    fn script(&self, path: &str, body: &str) {
        let path = self.at(path);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn git(&self, folder: &str, args: &[&str]) {
        let out = Command::new("/usr/bin/git")
            .current_dir(self.at(folder))
            .env_clear()
            .env("HOME", self.at("home"))
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    fn release(&self, tag: &str) {
        self.script(
            "repo/install.sh",
            &format!("echo \"installer {tag} in $PWD\""),
        );
        self.git("repo", &["add", "-A"]);
        self.git("repo", &["commit", "-qm", tag]);
        self.git("repo", &["tag", "-m", tag, tag]);
        std::fs::write(self.at("newest"), tag).expect("newest");
    }

    /// Runs `script` as the one-line command does; whether it worked, and what it printed.
    fn run_text(&self, script: &str, folder: Option<&Path>) -> (bool, String) {
        let mut cmd = Command::new("/bin/bash");
        cmd.arg("-c")
            .arg(script)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.at("home"))
            .env("UTTER_TEST_DIR", self.root())
            .current_dir(self.at("home"));
        if let Some(folder) = folder {
            cmd.env("UTTER_SRC", folder);
        }
        let out = cmd.output().expect("bash");
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    }

    fn run(&self) -> (bool, String) {
        self.run_text(&get_sh(), None)
    }
}

fn get_sh() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../get.sh");
    std::fs::read_to_string(path).expect("get.sh")
}

#[test]
fn downloads_the_newest_release_and_starts_its_installer() {
    let net = Net::new();
    let (ok, text) = net.run();
    assert!(ok, "{text}");
    let home = net.at("home/utter");
    let line = format!("installer v1.0.0 in {}", home.display());
    assert!(text.contains(&line), "{text}");
}

#[test]
fn a_second_run_updates_to_the_newest_release() {
    let net = Net::new();
    assert!(net.run().0);
    net.release("v1.1.0");
    let (ok, text) = net.run();
    assert!(ok, "{text}");
    assert!(text.contains("installer v1.1.0"), "{text}");
    let (ok, text) = net.run();
    assert!(ok && text.contains("installer v1.1.0"), "{text}");
}

#[test]
fn a_failed_download_can_be_tried_again() {
    let net = Net::new();
    std::fs::rename(net.at("repo/.git"), net.at("repo/away")).expect("break");
    let (ok, text) = net.run();
    assert!(!ok && text.contains("The download failed"), "{text}");
    std::fs::rename(net.at("repo/away"), net.at("repo/.git")).expect("mend");
    let (ok, text) = net.run();
    assert!(ok && text.contains("installer v1.0.0"), "{text}");
}

#[test]
fn another_folder_may_have_spaces() {
    let net = Net::new();
    let folder = net.at("home/my apps");
    let (ok, text) = net.run_text(&get_sh(), Some(&folder));
    assert!(ok, "{text}");
    assert!(folder.join("install.sh").exists());
    assert!(!net.at("home/utter").exists());
}

#[test]
fn a_folder_that_is_not_utters_is_left_alone() {
    let net = Net::new();
    std::fs::create_dir(net.at("home/utter")).expect("folder");
    std::fs::write(net.at("home/utter/notes.txt"), "mine").expect("file");
    let (ok, text) = net.run();
    assert!(!ok && text.contains("not a download of utter"), "{text}");
    assert_eq!(
        std::fs::read_to_string(net.at("home/utter/notes.txt")).expect("still there"),
        "mine"
    );
}

#[test]
fn changed_files_and_own_clones_are_left_alone() {
    let net = Net::new();
    assert!(net.run().0);
    net.release("v1.1.0");
    std::fs::write(net.at("home/utter/install.sh"), "changed").expect("change");
    let (ok, text) = net.run();
    assert!(!ok && text.contains("were changed"), "{text}");
    net.git("home/utter", &["checkout", "-q", "."]);
    net.git("home/utter", &["commit", "-qm", "mine", "--allow-empty"]);
    let (ok, text) = net.run();
    assert!(!ok && text.contains("were changed"), "{text}");
    net.git("home/utter", &["switch", "-q", "-c", "mine"]);
    let (ok, text) = net.run();
    assert!(!ok && text.contains("git pull && ./install.sh"), "{text}");
}

#[test]
fn an_own_clone_at_a_release_is_left_alone() {
    let net = Net::new();
    assert!(net.run().0);
    let github = "git@github.com:ankitkumar746/utter.git";
    net.git("home/utter", &["config", "--unset", "utter.download"]);
    net.git("home/utter", &["remote", "set-url", "origin", github]);
    net.release("v1.1.0");
    let (ok, text) = net.run();
    assert!(!ok && text.contains("You cloned utter"), "{text}");
    let installer = std::fs::read_to_string(net.at("home/utter/install.sh")).expect("installer");
    assert!(installer.contains("v1.0.0"), "{installer}");
}

/// Many people have GitHub's addresses turned into SSH ones in their git settings.
#[test]
fn rewritten_addresses_do_not_matter() {
    let net = Net::new();
    let repo = net.at("repo");
    let away = net.at("");
    std::fs::rename(&repo, net.at("moved")).expect("move");
    std::fs::create_dir(&repo).expect("only its curl address is left");
    let rewrite = format!(
        "[url \"{}moved\"]\n\tinsteadOf = {}\n",
        away.display(),
        repo.display()
    );
    std::fs::write(net.at("home/.gitconfig"), rewrite).expect("git settings");
    for _ in 0..2 {
        let (ok, text) = net.run();
        assert!(ok && text.contains("installer v1.0.0"), "{text}");
    }
}

#[test]
fn a_first_download_cut_off_while_writing_files_goes_on() {
    let net = Net::new();
    assert!(net.run().0);
    // As git leaves it: files are there, but no version is checked out yet.
    std::fs::write(net.at("home/utter/.git/HEAD"), "ref: refs/heads/main\n").expect("head");
    std::fs::write(net.at("home/utter/install.sh"), "half").expect("half a file");
    let (ok, text) = net.run();
    assert!(ok && text.contains("installer v1.0.0"), "{text}");
}

#[test]
fn says_what_is_missing() {
    let net = Net::new();
    std::fs::write(net.at("newest"), "login").expect("newest");
    let (ok, text) = net.run();
    assert!(!ok && text.contains("did not say which release"), "{text}");
    std::fs::write(net.at("offline"), "").expect("offline");
    let (ok, text) = net.run();
    assert!(!ok && text.contains("Could not reach GitHub"), "{text}");
    std::fs::write(net.at("no-tools"), "").expect("no tools");
    let (ok, text) = net.run();
    assert!(!ok && text.contains("xcode-select --install"), "{text}");
    assert!(!net.at("home/utter").exists());
}

#[test]
fn a_download_cut_off_half_way_runs_nothing() {
    let net = Net::new();
    let whole = get_sh();
    let end = whole.rfind("\nmain").expect("main is called last");
    for part in [end / 2, end * 3 / 4, end] {
        net.run_text(&whole[..part], None);
        assert!(!net.at("home/utter").exists(), "{part} bytes");
    }
}
