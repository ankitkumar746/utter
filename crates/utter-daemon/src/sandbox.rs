//! The worker sandbox (Stage B M3): the worker runs under `/usr/bin/sandbox-exec` with
//! utter's profile (`packaging/worker.sb`), so the one part that parses audio in C and
//! C++ code has no network, no files but the model, no microphone, pasteboard or window
//! server, and cannot start programs.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::supervisor::WorkerSpawn;

/// The profile text, built into utter.
pub const PROFILE: &str = include_str!("../../../packaging/worker.sb");

/// The tool that applies a profile and then runs the program.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The profile's parameters: real paths, symlinks resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Params {
    /// The utter binary.
    pub exe: PathBuf,
    /// Its directory.
    pub exe_dir: PathBuf,
    /// utter.app when the binary is inside it, else `exe_dir`.
    pub app: PathBuf,
    /// The models directory.
    pub models: PathBuf,
    /// The per-user cache directory.
    pub cache_root: PathBuf,
}

impl Params {
    /// Resolves every path (`/var/...` becomes `/private/var/...`).
    pub fn resolve(exe: &Path, models: &Path, cache_root: &Path) -> io::Result<Params> {
        let exe = std::fs::canonicalize(exe)?;
        let exe_dir = exe
            .parent()
            .ok_or_else(|| io::Error::other("the utter binary has no directory"))?
            .to_path_buf();
        let app = app_of(&exe_dir).unwrap_or_else(|| exe_dir.clone());
        Ok(Params {
            exe,
            exe_dir,
            app,
            models: std::fs::canonicalize(models)?,
            cache_root: std::fs::canonicalize(cache_root)?,
        })
    }
}

/// `X.app` for `X.app/Contents/MacOS`.
fn app_of(exe_dir: &Path) -> Option<PathBuf> {
    if exe_dir.file_name()? != "MacOS" {
        return None;
    }
    let contents = exe_dir.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let app = contents.parent()?;
    app.extension()
        .is_some_and(|e| e == "app")
        .then(|| app.to_path_buf())
}

/// The per-user cache directory, as `getconf DARWIN_USER_CACHE_DIR` gives it (a
/// subprocess rather than an unsafe `confstr` call), resolved and checked.
pub fn user_cache_dir() -> io::Result<PathBuf> {
    let mut child = std::process::Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_CACHE_DIR")
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    // getconf answers at once; never wait on it for long.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while child.try_wait()?.is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("getconf did not answer"));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        io::Read::read_to_string(&mut stdout, &mut out)?;
    }
    checked_cache_dir(&out)
}

/// `getconf`'s output as a path: absolute, an existing directory owned by this user,
/// symlinks resolved.
fn checked_cache_dir(output: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let path = Path::new(output.trim());
    if !path.is_absolute() {
        return Err(io::Error::other(
            "the user cache directory is not an absolute path",
        ));
    }
    let real = std::fs::canonicalize(path)?;
    let meta = std::fs::metadata(&real)?;
    if !meta.is_dir() || meta.uid() != rustix::process::getuid().as_raw() {
        return Err(io::Error::other(
            "the user cache directory is not a directory of this user",
        ));
    }
    Ok(real)
}

/// What the supervisor needs to start the worker sandboxed.
#[derive(Debug, Clone)]
pub struct Setup {
    /// The utter binary run inside the sandbox.
    pub exe: PathBuf,
    /// utter's models directory.
    pub models: PathBuf,
    /// The per-user cache directory; `None` asks `getconf` (once).
    pub cache_root: Option<PathBuf>,
    /// The tool that applies the profile: [`SANDBOX_EXEC`]; tests use a stand-in.
    pub sandbox_exec: PathBuf,
}

impl Setup {
    /// The setup for the installed utter: `exe` inside the real `sandbox-exec`.
    pub fn new(exe: PathBuf, models: PathBuf) -> Setup {
        Setup {
            exe,
            models,
            cache_root: None,
            sandbox_exec: SANDBOX_EXEC.into(),
        }
    }
}

/// `path` resolved, when it is inside `models` (resolved). A path that cannot be
/// resolved is returned as it is: loading it fails the usual way.
pub fn model_path_inside(path: &Path, models: &Path) -> Result<PathBuf, ()> {
    let Ok(real) = std::fs::canonicalize(path) else {
        return Ok(path.to_path_buf());
    };
    let models = std::fs::canonicalize(models).map_err(drop)?;
    if real.starts_with(&models) {
        Ok(real)
    } else {
        Err(())
    }
}

/// The worker started inside the sandbox: `sandbox-exec -p <profile> -D ... <exe> <args>`.
pub fn wrap(spawn: &WorkerSpawn, p: &Params, sandbox_exec: &Path) -> WorkerSpawn {
    let define = |name: &str, path: &Path| {
        let mut d = OsString::from(format!("{name}="));
        d.push(path);
        d
    };
    let mut args: Vec<OsString> = vec!["-p".into(), PROFILE.into()];
    for (name, path) in [
        ("EXE", &p.exe),
        ("EXE_DIR", &p.exe_dir),
        ("APP", &p.app),
        ("MODELS", &p.models),
        ("CACHE_ROOT", &p.cache_root),
    ] {
        args.push("-D".into());
        args.push(define(name, path));
    }
    // The resolved binary: the profile allows exec of exactly this path.
    args.push(p.exe.clone().into_os_string());
    args.extend(spawn.args.iter().cloned());
    WorkerSpawn {
        program: sandbox_exec.to_path_buf(),
        args,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_denies_by_default_and_allows_exactly_these() {
        let code: Vec<&str> = PROFILE
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with(";;"))
            .collect();
        assert_eq!(&code[..2], ["(version 1)", "(deny default)"]);
        let allows: Vec<&str> = code[2..].to_vec();
        assert_eq!(
            allows,
            [
                r#"(allow process-exec (literal (param "EXE")))"#,
                r#"(allow file-read-metadata (literal (param "EXE_DIR")))"#,
                r#"(allow file-read-metadata (literal (param "APP")))"#,
                r#"(allow file-read* (literal "/"))"#,
                r#"(allow file-read* (subpath "/System/Library"))"#,
                r#"(allow sysctl-read)"#,
                r#"(allow file-read* (subpath (param "MODELS")))"#,
                r#"(allow iokit-open (iokit-user-client-class "AGXDeviceUserClient"))"#,
                r#"(allow mach-lookup (xpc-service-name "com.apple.MTLCompilerService"))"#,
                r#"(allow mach-lookup (global-name "com.apple.bsd.dirhelper"))"#,
                r#"(allow file-read-metadata (literal "/var") (literal (param "CACHE_ROOT")))"#,
                r#"(allow file-read* file-write* (subpath (string-append (param "CACHE_ROOT") "/local.utter.worker")))"#,
            ],
            "every allow is reviewed: no network, fork, other exec, other services or writes"
        );
        assert!(!PROFILE.contains("(import") && !PROFILE.contains("(allow default"));
    }

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("dir");
        let root = std::fs::canonicalize(dir.path()).expect("real");
        (dir, root)
    }

    #[test]
    fn params_resolve_links_and_find_the_app() {
        let (_d, root) = tree();
        let macos = root.join("utter.app/Contents/MacOS");
        std::fs::create_dir_all(&macos).expect("app");
        std::fs::write(macos.join("utter"), b"x").expect("exe");
        std::fs::create_dir_all(root.join("models")).expect("models");
        std::fs::create_dir_all(root.join("cache")).expect("cache");
        std::os::unix::fs::symlink(&root, root.join("link")).expect("link");
        let via = root.join("link");
        let p = Params::resolve(
            &via.join("utter.app/Contents/MacOS/utter"),
            &via.join("models"),
            &via.join("cache"),
        )
        .expect("resolve");
        assert_eq!(p.exe, macos.join("utter"));
        assert_eq!(p.exe_dir, macos);
        assert_eq!(p.app, root.join("utter.app"));
        assert_eq!(p.models, root.join("models"));
        assert_eq!(p.cache_root, root.join("cache"));
    }

    #[test]
    fn a_binary_outside_an_app_uses_its_directory_as_app() {
        let (_d, root) = tree();
        std::fs::write(root.join("utter"), b"x").expect("exe");
        let p = Params::resolve(&root.join("utter"), &root, &root).expect("resolve");
        assert_eq!(p.app, root);
    }

    #[test]
    fn a_missing_path_is_an_error_not_a_guess() {
        let (_d, root) = tree();
        assert!(Params::resolve(&root.join("nope"), &root, &root).is_err());
    }

    #[test]
    fn the_cache_dir_must_be_a_real_directory_of_this_user() {
        let (_d, root) = tree();
        assert_eq!(
            checked_cache_dir(&format!("{}/\n", root.display())).expect("ok"),
            root
        );
        assert!(checked_cache_dir("relative/C/").is_err());
        assert!(checked_cache_dir("/does/not/exist/").is_err());
        assert!(checked_cache_dir("/").is_err(), "root's, not this user's");
    }

    #[test]
    fn this_macs_cache_dir_is_found() {
        let dir = user_cache_dir().expect("getconf");
        assert!(dir.is_absolute() && dir.is_dir(), "{dir:?}");
    }

    #[test]
    fn wrap_runs_the_real_binary_under_sandbox_exec() {
        let p = Params {
            exe: "/a/utter.app/Contents/MacOS/utter".into(),
            exe_dir: "/a/utter.app/Contents/MacOS".into(),
            app: "/a/utter.app".into(),
            models: "/h/.utter/models".into(),
            cache_root: "/private/var/folders/x/C".into(),
        };
        let spawn = WorkerSpawn {
            program: "/somewhere/utter".into(),
            args: vec!["worker".into()],
        };
        let w = wrap(&spawn, &p, Path::new(SANDBOX_EXEC));
        assert_eq!(w.program, PathBuf::from(SANDBOX_EXEC));
        let args: Vec<String> = w
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[0], "-p");
        assert_eq!(args[1], PROFILE);
        assert_eq!(
            args[2..],
            [
                "-D",
                "EXE=/a/utter.app/Contents/MacOS/utter",
                "-D",
                "EXE_DIR=/a/utter.app/Contents/MacOS",
                "-D",
                "APP=/a/utter.app",
                "-D",
                "MODELS=/h/.utter/models",
                "-D",
                "CACHE_ROOT=/private/var/folders/x/C",
                "/a/utter.app/Contents/MacOS/utter",
                "worker",
            ]
        );
    }
}
