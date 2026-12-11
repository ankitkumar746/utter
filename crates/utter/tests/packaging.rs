//! The app bundle's fixed files: what macOS reads from Info.plist, and the one
//! entitlement utter.app is signed with.

use std::path::{Path, PathBuf};
use std::process::Command;

fn packaging() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging")
}

/// A plist file as JSON, through macOS's own `plutil` (which also rejects a malformed file).
fn as_json(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    let out = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(path)
        .output()
        .expect("plutil");
    assert!(
        out.status.success(),
        "{}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    match serde_json::from_slice(&out.stdout).expect("json") {
        serde_json::Value::Object(map) => map,
        other => panic!("not a dictionary: {other}"),
    }
}

#[test]
fn info_plist_has_exactly_the_keys_utter_needs() {
    let dir = tempfile::tempdir().expect("dir");
    let template = std::fs::read_to_string(packaging().join("Info.plist.in")).expect("template");
    let rendered = dir.path().join("Info.plist");
    std::fs::write(&rendered, template.replace("@VERSION@", "1.2.3")).expect("write");
    let plist = as_json(&rendered);
    let s = |k: &str| plist.get(k).and_then(|v| v.as_str()).unwrap_or_default();
    assert_eq!(s("CFBundleIdentifier"), "local.utter");
    assert_eq!(s("CFBundleExecutable"), "utter");
    assert_eq!(s("CFBundleName"), "utter");
    assert_eq!(s("CFBundlePackageType"), "APPL");
    assert_eq!(s("CFBundleShortVersionString"), "1.2.3");
    assert_eq!(s("CFBundleVersion"), "1.2.3");
    assert_eq!(s("CFBundleIconFile"), "AppIcon");
    assert_eq!(
        s("NSMicrophoneUsageDescription"),
        "utter listens only while you hold Right Option."
    );
    assert_eq!(
        plist.get("LSUIElement"),
        Some(&serde_json::Value::Bool(true))
    );
    let mut keys: Vec<&str> = plist.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "CFBundleExecutable",
            "CFBundleIconFile",
            "CFBundleIdentifier",
            "CFBundleName",
            "CFBundlePackageType",
            "CFBundleShortVersionString",
            "CFBundleVersion",
            "LSUIElement",
            "NSMicrophoneUsageDescription",
        ]
    );
}

#[test]
fn the_only_entitlement_is_the_microphone() {
    let ent = as_json(&packaging().join("utter.entitlements"));
    assert_eq!(ent.len(), 1, "{ent:?}");
    assert_eq!(
        ent.get("com.apple.security.device.audio-input"),
        Some(&serde_json::Value::Bool(true))
    );
}

#[test]
fn the_app_icon_is_a_valid_icon_file() {
    let icns = std::fs::read(packaging().join("AppIcon.icns")).expect("icon");
    assert_eq!(&icns[..4], b"icns");
    let declared = u32::from_be_bytes(icns[4..8].try_into().expect("len"));
    assert_eq!(declared as usize, icns.len());
}

#[test]
fn the_bundle_script_assembles_a_valid_app_without_signing() {
    let dir = tempfile::tempdir().expect("dir");
    let app = dir.path().join("utter.app");
    let script = packaging().join("../scripts/bundle.sh");
    let out = Command::new("/bin/bash")
        .arg(&script)
        .arg("--assemble-only")
        .arg(&app)
        .arg("/usr/bin/true")
        .arg("1.2.3")
        .output()
        .expect("bundle.sh");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plist = as_json(&app.join("Contents/Info.plist"));
    assert_eq!(
        plist.get("CFBundleShortVersionString"),
        Some(&serde_json::Value::String("1.2.3".into()))
    );
    let exe = app.join("Contents/MacOS/utter");
    let meta = std::fs::metadata(&exe).expect("executable");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(meta.permissions().mode() & 0o777, 0o755);
    assert_eq!(
        std::fs::read(&exe).expect("exe"),
        std::fs::read("/usr/bin/true").expect("true")
    );
    assert_eq!(
        std::fs::read(app.join("Contents/Resources/AppIcon.icns")).expect("icon"),
        std::fs::read(packaging().join("AppIcon.icns")).expect("icon")
    );
    // Assembling again into an existing folder is refused, never merged.
    let again = Command::new("/bin/bash")
        .arg(&script)
        .arg("--assemble-only")
        .arg(&app)
        .arg("/usr/bin/true")
        .arg("1.2.3")
        .output()
        .expect("bundle.sh");
    assert!(!again.status.success());
}

/// Runs `bundle.sh` (a real install) with HOME in a temp folder and no terminal.
fn install_in(home: &Path) -> std::process::Output {
    Command::new("/bin/bash")
        .arg(packaging().join("../scripts/bundle.sh"))
        .env("HOME", home)
        .env_remove("UTTER_SIGN_KEYCHAIN")
        .env_remove("UTTER_SIGN_IDENTITY")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("bundle.sh")
}

#[test]
fn install_refuses_an_applications_folder_others_can_change() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().expect("home");
    let apps = home.path().join("Applications");
    std::fs::create_dir(&apps).expect("apps");
    std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    let out = install_in(home.path());
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("chmod go-w"), "{err}");
    let mode = std::fs::metadata(&apps).expect("apps").permissions().mode();
    assert_eq!(mode & 0o777, 0o775, "left as it was");
    assert_eq!(std::fs::read_dir(&apps).expect("apps").count(), 0);
}

#[test]
fn install_without_a_signing_identity_says_how_to_make_one() {
    let home = tempfile::tempdir().expect("home");
    let out = install_in(home.path());
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("just signing-setup"), "{err}");
    assert!(!home.path().join("Applications/utter.app").exists());
    assert!(!home.path().join(".cargo/bin/utter").exists());
}

/// Runs `uninstall.sh` with HOME in a temp folder and no terminal. Never with an app in
/// that folder: that would reset this Mac's real permissions for `local.utter`.
/// A stand-in for launchctl that records its arguments and reports nothing loaded, so
/// no test ever reaches the real utter service.
fn fake_launchctl(home: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = home.join("fake-launchctl");
    let log = home.join("launchctl.log");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = print ] && exit 113\nexit 0\n",
            log.display()
        ),
    )
    .expect("fake");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

fn uninstall_in(home: &Path) -> std::process::Output {
    assert!(!home.join("Applications/utter.app").exists());
    Command::new("/bin/bash")
        .arg(packaging().join("../scripts/uninstall.sh"))
        .env("HOME", home)
        .env("UTTER_TEST_LAUNCHCTL", fake_launchctl(home))
        .env_remove("UTTER_SIGN_KEYCHAIN")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("uninstall.sh")
}

#[test]
fn uninstall_removes_utters_folder_and_only_its_own_link() {
    let home = tempfile::tempdir().expect("home");
    let h = home.path();
    let bin = h.join(".cargo/bin");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(h.join(".utter/models")).expect("utter home");
    std::fs::create_dir_all(h.join("Applications/.utter.app.new")).expect("leftover");
    let ours = h.join("Applications/utter.app/Contents/MacOS/utter");
    std::os::unix::fs::symlink(&ours, bin.join("utter")).expect("link");
    let out = uninstall_in(h);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!bin.join("utter").exists() && bin.join("utter").symlink_metadata().is_err());
    assert!(!h.join("Applications/.utter.app.new").exists());
    assert!(!h.join(".utter").exists(), "uninstall removes everything");

    std::os::unix::fs::symlink("/usr/bin/true", bin.join("utter")).expect("foreign link");
    let out = uninstall_in(h);
    assert!(out.status.success());
    assert!(
        bin.join("utter").symlink_metadata().is_ok(),
        "someone else's link stays"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("cargo uninstall utter"));
}

#[test]
fn uninstall_stops_a_utter_started_for_this_session_only() {
    let home = tempfile::tempdir().expect("home");
    let h = home.path();
    std::fs::create_dir_all(h.join(".utter/state")).expect("state");
    std::fs::write(h.join(".utter/state/local.utter.plist"), "entry").expect("session plist");
    let out = uninstall_in(h);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = std::fs::read_to_string(h.join("launchctl.log")).unwrap_or_default();
    assert!(calls.contains("bootout gui/"), "{calls}");
}

#[test]
fn install_accepts_an_applications_folder_the_admin_group_can_change() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().expect("home");
    let apps = home.path().join("Applications");
    std::fs::create_dir(&apps).expect("apps");
    std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    if std::os::unix::fs::chown(&apps, None, Some(80)).is_err() {
        return; // this user is not an admin
    }
    let out = install_in(home.path());
    let err = String::from_utf8_lossy(&out.stderr);
    // Past the folder check, stopped at the next one (no signing identity here).
    assert!(err.contains("just signing-setup"), "{err}");
    let mode = std::fs::metadata(&apps).expect("apps").permissions().mode();
    assert_eq!(mode & 0o777, 0o775, "left as it was");
}

#[test]
fn the_binary_carries_the_worker_id_for_its_own_shader_cache() {
    // Inside the sandbox the worker cannot read utter.app's Info.plist, so Metal names its
    // cache folder after this embedded id (M3 call e).
    let bin = std::fs::read(env!("CARGO_BIN_EXE_utter")).expect("binary");
    let needle = b"<string>local.utter.worker</string>";
    assert!(
        bin.windows(needle.len()).any(|w| w == needle),
        "no embedded Info.plist with the worker id"
    );
}
