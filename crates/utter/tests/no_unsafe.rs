//! Unsafe code is allowed only in the files listed in `ALLOWED` (Stage A's two audited
//! system calls; Stage B adds `mic_permission.rs` in M4). Anywhere else, unsafe blocks,
//! unsafe functions and the objc2 macros that hide unsafe code fail this test (plan
//! C10). The workspace lint `unsafe_code = "deny"` is the first guard; this one also
//! catches a file that turns the lint off.

use std::path::{Path, PathBuf};

/// Files that may hold unsafe code, relative to the workspace root.
const ALLOWED: &[&str] = &[
    // getpeereid: who is on the other end of the socket.
    "crates/utter/src/peer.rs",
    // task_info: the worker's memory footprint.
    "crates/utter-daemon/src/memory.rs",
];

/// What counts as unsafe code. Built from pieces so this file does not match itself.
fn patterns() -> Vec<String> {
    let u = "unsafe";
    let mut p: Vec<String> = [" {", " fn", " impl", " trait", " extern"]
        .iter()
        .map(|rest| format!("{u}{rest}"))
        .collect();
    p.push(format!("#[{u}("));
    p.push(format!("allow({u}_code)"));
    for m in ["define_class", "msg_send", "extern_methods"] {
        p.push(format!("{m}!"));
    }
    p
}

/// The patterns found in `source`, ignoring `//` comments.
fn offences(source: &str) -> Vec<String> {
    let patterns = patterns();
    let mut found = Vec::new();
    for line in source.lines() {
        let code = line.split("//").next().unwrap_or("");
        for p in &patterns {
            // A whole word only: `home_unsafe {` is a field, not an unsafe block.
            let whole = code.match_indices(p.as_str()).any(|(at, _)| {
                !code[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            });
            if whole {
                found.push(p.clone());
            }
        }
    }
    found
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_patterns_catch_each_form_and_skip_comments() {
    let (u, m) = ("unsafe", "msg_send");
    let sample = format!(
        "let x = {u} {{ f() }};\n{u} fn g() {{}}\n#[{u}(no_mangle)]\n#![allow({u}_code)]\n{m}![a, b];\n// {u} {{ in a comment }}\nif home_{u} {{}}\n"
    );
    assert_eq!(offences(&sample).len(), 5, "{:?}", offences(&sample));
}

#[test]
fn no_unsafe_code_outside_the_allowed_files() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = std::fs::canonicalize(root).expect("workspace root");
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    assert!(files.len() > 20, "found the sources: {}", files.len());
    let mut bad = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&root)
            .expect("inside")
            .to_string_lossy()
            .into_owned();
        if ALLOWED.contains(&rel.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("read");
        let found = offences(&text);
        if !found.is_empty() {
            bad.push(format!("{rel}: {found:?}"));
        }
    }
    assert!(
        bad.is_empty(),
        "unsafe code outside the allowed files:\n{}",
        bad.join("\n")
    );
}
