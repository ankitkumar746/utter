//! Tests of the `utter` binary as a user (or the daemon) runs it.

use std::process::Command;

fn utter() -> Command {
    Command::new(env!("CARGO_BIN_EXE_utter"))
}

#[test]
fn worker_says_hello_and_exits_when_its_input_ends() {
    let out = utter()
        .arg("worker")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run");
    assert!(out.status.success(), "{:?}", out.status);
    let len = u32::from_le_bytes(out.stdout[..4].try_into().expect("length")) as usize;
    let header = String::from_utf8_lossy(&out.stdout[4..4 + len]);
    assert!(header.contains(r#""type":"hello""#), "{header}");
    assert!(header.contains(utter_core::BUILD_ID), "{header}");
}

#[test]
fn version_prints_the_version() {
    let out = utter().arg("--version").output().expect("run");
    assert!(out.status.success());
    // scripts/bundle.sh takes the second word for the version.
    let says = format!(
        "utter {} (build {})\n",
        utter_core::VERSION,
        utter_core::BUILD_ID
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), says);
}

#[test]
fn worker_is_hidden_from_help() {
    let out = utter().arg("--help").output().expect("run");
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(
        !help.lines().any(|l| l.trim_start().starts_with("worker")),
        "{help}"
    );
}

#[test]
fn doctor_reports_an_unsafe_home_instead_of_refusing_to_run() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .prefix("uc")
        .tempdir_in("/tmp")
        .expect("dir");
    let home = dir.path().join("h");
    std::fs::create_dir(&home).expect("home");
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).expect("open");
    let out = utter()
        .arg("doctor")
        .env("UTTER_HOME", &home)
        .output()
        .expect("run");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("PROBLEM  folder"),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success());
}

#[test]
fn doctor_engine_and_json_do_not_mix() {
    let out = utter()
        .args(["doctor", "--json", "--engine"])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2), "a usage error");
}

#[test]
fn service_refresh_has_nothing_to_do_on_a_new_mac() {
    let home = tempfile::tempdir().expect("home");
    let out = utter()
        .args(["service", "refresh"])
        .env("HOME", home.path())
        .env_remove("UTTER_HOME")
        .output()
        .expect("run");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let left = std::fs::read_dir(home.path()).expect("home").count();
    assert_eq!(left, 0, "it makes nothing");
}
