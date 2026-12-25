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
        "utter listens only while you dictate."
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
