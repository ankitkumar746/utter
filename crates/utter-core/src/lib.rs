//! Shared rules and types for utter.
//!
//! This crate has no async runtime and no speech engine, so everything in it can be
//! tested quickly and in isolation.

pub mod clients;
pub mod config;
pub mod ids;
pub mod limits;
pub mod lock;
pub mod logfile;
pub mod options;
pub mod paths;
pub mod proto;
pub mod types;
pub mod wav;

/// The version of utter, as set in the workspace manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }
}
