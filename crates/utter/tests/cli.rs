//! Tests of the `utter` binary as a user (or the daemon) runs it.

use std::process::Command;

fn utter() -> Command {
    Command::new(env!("CARGO_BIN_EXE_utter"))
}

#[test]
fn worker_without_engine_exits_2() {
    let out = utter().arg("worker").output().expect("run");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("without a speech engine"));
}

#[test]
fn version_prints_the_version() {
    let out = utter().arg("--version").output().expect("run");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains(env!("CARGO_PKG_VERSION")));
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
