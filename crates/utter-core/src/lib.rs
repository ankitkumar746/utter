//! Shared rules and types for utter.
//!
//! This crate has no async runtime and no speech engine, so everything in it can be
//! tested quickly and in isolation.

pub mod clients;
pub mod config;
pub mod download;
pub mod ids;
pub mod licences;
pub mod limits;
pub mod lock;
pub mod logfile;
pub mod models;
pub mod newest;
pub mod options;
pub mod paths;
pub mod proto;
pub mod statefile;
pub mod text;
pub mod types;
pub mod verified;
pub mod wav;
pub mod wer;

/// The version of utter, as set in the workspace manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Which build of utter this is: the git commit, plus a hash of uncommitted changes when
/// there are any, so two different builds never share an ID. Set by `build.rs`.
pub const BUILD_ID: &str = env!("UTTER_BUILD_ID");

/// The version shown to people and clients: `<version>+<build id>`.
pub const FULL_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("UTTER_BUILD_ID"));

/// What `utter --version` says: `<version> (build <build id>)`, as `utter status` has it.
pub const VERSION_LINE: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (build ",
    env!("UTTER_BUILD_ID"),
    ")"
);

/// A build ID for people: the commit as GitHub shows it (7 digits), and whether the code was
/// changed after it.
pub fn short_build(id: &str) -> String {
    let (commit, changed) = match id.split_once(".dirty.") {
        Some((commit, _)) => (commit, ", changed"),
        None => (id, ""),
    };
    match commit.get(..7) {
        Some(short) => format!("{short}{changed}"),
        None => "unknown build".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }

    #[test]
    fn people_see_the_commit_as_github_shows_it() {
        assert_eq!(short_build("e149377a22c6"), "e149377");
        assert_eq!(
            short_build("e149377a22c6.dirty.0a1b2c3d"),
            "e149377, changed"
        );
        assert_eq!(short_build("nogit"), "unknown build");
    }

    #[test]
    fn full_version_carries_the_build_id() {
        assert!(!BUILD_ID.is_empty());
        assert_eq!(FULL_VERSION, format!("{VERSION}+{BUILD_ID}"));
    }
}
