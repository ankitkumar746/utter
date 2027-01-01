//! Unsafe code is allowed only in the files listed in `ALLOWED` (Stage A's two audited
//! system calls; Stage B M4 adds the keyboard layout lookup for ⌘V; v1.1.2 the per-app
//! permission check; after v1.2.0 reading sound files, in two). Anywhere else, unsafe blocks,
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
    // Carbon UCKeyTranslate: which key types "v" with ⌘ in the current layout (user call).
    "crates/utter-app/src/macos/keyboard_layout.rs",
    // AppKit glue of `utter window`: clicks arrive through an Objective-C method. Runs only in
    // the window's own process, never beside the key listener and the microphone, but for one
    // call: a notification without content that asks the window to paste.
    "crates/utter-app/src/macos/window.rs",
    // AppKit tells the running utter that utter.app was opened: one method that takes nothing
    // from outside and opens the window.
    "crates/utter-app/src/macos/reopen.rs",
    // AXIsProcessTrustedWithOptions: may utter press ⌘V in this app (macOS 27.3; user call).
    "crates/utter-app/src/macos/app_access.rs",
    // AudioToolbox: reads a sound file of any format. Runs only in the programs the user started
    // (`utter transcribe`, and the window's Recordings page), never in the daemon.
    "crates/utter/src/audio_file.rs",
    // AudioToolbox again: decodes the Opus sound of a WebM file. In the same programs only.
    "crates/utter/src/webm.rs",
];

/// Words that count as unsafe code wherever they appear outside comments and strings:
/// `unsafe` itself (blocks, functions, impls, `#[unsafe(...)]`, in any spacing), the lint
/// name (any attribute that changes it), the objc2 macros that hide unsafe code, and the
/// ways of pulling in code this scan would not see.
const WORDS: &[&str] = &[
    "unsafe",
    "unsafe_code",
    "define_class",
    "msg_send",
    "extern_methods",
    "include",
];

/// `source` with comments removed and string and character literals blanked, so only
/// code is left (`"unsafe permissions"` in a message is not code).
fn code_only(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            out.push(' ');
        } else if c == '"' || (c == 'r' && matches!(next, Some('"' | '#'))) {
            // A string, raw or not: skipped to its end.
            let mut hashes = 0;
            if c == 'r' {
                i += 1;
                while chars.get(i) == Some(&'#') {
                    hashes += 1;
                    i += 1;
                }
                if chars.get(i) != Some(&'"') {
                    out.push('r');
                    continue;
                }
            }
            i += 1;
            while i < chars.len() {
                if c != 'r' && chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == '"' && (0..hashes).all(|k| chars.get(i + 1 + k) == Some(&'#')) {
                    i += 1 + hashes;
                    break;
                }
                i += 1;
            }
            out.push_str("\"\"");
        } else if c == '\'' && (chars.get(i + 2) == Some(&'\'') || next == Some('\\')) {
            // A character literal (not a lifetime).
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                i += if chars[i] == '\\' { 2 } else { 1 };
            }
            i += 1;
            out.push(' ');
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// The words of [`WORDS`] found in `source`'s code, and `#[path`.
fn offences(source: &str) -> Vec<String> {
    let code = code_only(source);
    let mut found: Vec<String> = code
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| WORDS.contains(w))
        .map(str::to_owned)
        .collect();
    if code.replace(char::is_whitespace, "").contains("#[path") {
        found.push("#[path".into());
    }
    found
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_form_is_caught_and_comments_and_strings_are_not() {
    let u = "unsafe";
    let caught = [
        format!("let x = {u} {{ f() }};"),
        format!("let x = {u}{{ f() }};"),
        format!("let x = {u}\n{{ f() }};"),
        format!("{u} fn g() {{}}"),
        format!("#[{u}(no_mangle)]"),
        format!("#[cfg_attr(all(), {u}(no_mangle))]"),
        format!("#![allow({u}_code)]"),
        format!("#[expect({u}_code)]"),
        format!("#[allow(dead_code, {u}_code, reason = \"x\")]"),
        "msg_send![a, b];".into(),
        format!("f(\"http://x\", {u} {{ g() }});"),
        "include!(\"x.inc\");".into(),
        "#[path = \"x.inc\"]\nmod m;".into(),
    ];
    for code in &caught {
        assert!(!offences(code).is_empty(), "missed: {code}");
    }
    let fine = [
        format!("// {u} {{ in a comment }}"),
        format!("/* {u} {{ }} */ let a = 1;"),
        format!("if home_{u} {{}}"),
        format!("let s = \"{u} permissions\";"),
        format!("let s = r#\"{u} {{ }}\"#;"),
        format!("let c = '\"'; let s = \"{u}\";"),
        "fn f<'a>(x: &'a str) {}".into(),
    ];
    for code in &fine {
        assert!(
            offences(code).is_empty(),
            "wrongly caught: {code}: {:?}",
            offences(code)
        );
    }
}

#[test]
fn every_crate_uses_the_workspace_lints() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for entry in std::fs::read_dir(crates).expect("crates") {
        let manifest = entry.expect("entry").path().join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest).expect("Cargo.toml");
        assert!(
            text.contains("[lints]\nworkspace = true"),
            "{} must have [lints] workspace = true",
            manifest.display()
        );
    }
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

/// Code by others that is built from a copy in `vendor/`. It is not ours to check for unsafe
/// code: like a library from crates.io, it is pinned. `SHA256SUMS` lists what it may be, as
/// `shasum -a 256` writes it, and a changed, added or missing file fails here.
#[test]
fn the_copies_of_others_code_are_unchanged() {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;

    let vendor = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor");
    let copies: Vec<_> = std::fs::read_dir(&vendor)
        .expect("vendor")
        .map(|e| e.expect("entry").file_name())
        .filter(|name| name != ".DS_Store")
        .collect();
    assert_eq!(copies, ["tinyasr"], "each copy needs a check like this one");
    let copy = vendor.join("tinyasr");
    let mut files = Vec::new();
    rust_files(&copy, &mut files);
    files.extend(["LICENSE", "Cargo.toml"].map(|name| copy.join(name)));
    files.sort();
    let mut sums = String::new();
    for file in files {
        let hash = Sha256::digest(std::fs::read(&file).expect("read"));
        let hash: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        let name = file.strip_prefix(&copy).expect("inside").display();
        writeln!(sums, "{hash}  {name}").expect("write");
    }
    let listed = std::fs::read_to_string(copy.join("SHA256SUMS")).expect("SHA256SUMS");
    assert_eq!(
        sums, listed,
        "vendor/tinyasr is not the copy utter was built with"
    );
}
