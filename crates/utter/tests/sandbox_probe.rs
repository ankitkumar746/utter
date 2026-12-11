//! The worker sandbox, for real: `utter worker --sandbox-probe` inside
//! `/usr/bin/sandbox-exec` with utter's profile, through the same self-check that
//! `utter doctor` and the daemon run. Every target is local; nothing listens on TCP.

use std::path::{Path, PathBuf};

use utter_daemon::sandbox::{SANDBOX_EXEC, Setup, self_check};

struct Home {
    _dir: tempfile::TempDir,
    home: PathBuf,
    cache: PathBuf,
}

fn home() -> Home {
    let dir = tempfile::tempdir().expect("dir");
    let root = std::fs::canonicalize(dir.path()).expect("real");
    let home = root.join("utter");
    for sub in ["clients", "history", "models", "logs", "state"] {
        std::fs::create_dir_all(home.join(sub)).expect("folders");
    }
    std::fs::write(home.join("clients/cli.token"), "x").expect("token");
    let cache = root.join("cache");
    std::fs::create_dir(&cache).expect("cache");
    Home {
        _dir: dir,
        home,
        cache,
    }
}

fn setup(h: &Home, sandbox_exec: &Path) -> Setup {
    Setup {
        exe: env!("CARGO_BIN_EXE_utter").into(),
        models: h.home.join("models"),
        cache_root: Some(h.cache.clone()),
        sandbox_exec: sandbox_exec.into(),
    }
}

#[test]
fn inside_the_sandbox_the_worker_reaches_nothing_but_its_model_and_cache() {
    assert!(
        Path::new(SANDBOX_EXEC).exists(),
        "sandbox-exec is missing: this test must not be skipped"
    );
    let h = home();
    self_check(&setup(&h, Path::new(SANDBOX_EXEC)), &h.home).expect("every try refused");
    let left: Vec<_> = std::fs::read_dir(h.home.join("models"))
        .expect("models")
        .collect();
    assert!(left.is_empty(), "the check removes its files: {left:?}");
    let state: Vec<_> = std::fs::read_dir(h.home.join("state"))
        .expect("state")
        .collect();
    assert!(state.is_empty(), "and its socket: {state:?}");
}

#[test]
fn without_a_real_sandbox_the_check_fails_and_the_probe_tries_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let h = home();
    // A stand-in that runs the program without any sandbox.
    let fake = h.cache.join("no-sandbox");
    std::fs::write(
        &fake,
        "#!/bin/sh\nshift 2\nwhile [ \"$1\" = -D ]; do shift 2; done\nexec \"$@\"\n",
    )
    .expect("fake");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let err = self_check(&setup(&h, &fake), &h.home).expect_err("not sandboxed");
    assert!(err.contains("canary"), "{err}");
    let token = std::fs::read_to_string(h.home.join("clients/cli.token")).expect("token");
    assert_eq!(token, "x", "untouched");
}
