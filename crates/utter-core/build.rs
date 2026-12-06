//! Sets `UTTER_BUILD_ID`: the git commit (12 hex digits), plus `.dirty.<hash>` when the
//! working tree has uncommitted changes (the hash covers the diff and untracked files),
//! or `nogit` when git is not available.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let root = Path::new(&manifest).join("../..");
    // Rebuild the ID whenever any source, the lock file or the git state changes.
    for path in [
        "crates",
        "Cargo.lock",
        "Cargo.toml",
        ".git/HEAD",
        ".git/index",
        ".git/refs",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(path).display());
    }
    let id = match git(&root, &["rev-parse", "--short=12", "HEAD"]) {
        None => "nogit".to_owned(),
        Some(commit) => {
            let commit = String::from_utf8_lossy(&commit).trim().to_owned();
            let status = git(&root, &["status", "--porcelain"]).unwrap_or_default();
            if status.is_empty() {
                commit
            } else {
                let mut h = DefaultHasher::new();
                git(&root, &["diff", "HEAD", "--binary"]).hash(&mut h);
                let untracked = git(&root, &["ls-files", "--others", "--exclude-standard", "-z"])
                    .unwrap_or_default();
                for name in untracked.split(|b| *b == 0).filter(|n| !n.is_empty()) {
                    name.hash(&mut h);
                    let path = root.join(String::from_utf8_lossy(name).as_ref());
                    std::fs::read(path).ok().hash(&mut h);
                }
                format!("{commit}.dirty.{:08x}", h.finish() as u32)
            }
        }
    };
    println!("cargo:rustc-env=UTTER_BUILD_ID={id}");
}
