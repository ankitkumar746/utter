# utter

Local speech-to-text for the Mac, with a small local API for other apps.

utter runs a speech model on your own Mac. Nothing is sent to a cloud service. Other apps
on the same Mac talk to it over a private socket that only your user account can reach.

**Status: under development.** Not ready for use yet.

## Requirements

- A Mac with Apple Silicon (M-series or A-series chip).
- A recent macOS. Tested on macOS 27; the oldest supported version is not established yet.
- About 1.5 GB of free disk space for one speech model, plus about 3 GB for building.
- 8 GB of memory or more.

To build from source you also need:

- Xcode command line tools: `xcode-select --install`
- [Homebrew](https://brew.sh), then the build tools listed in `Brewfile`:
  ```sh
  brew bundle
  ```
  This installs `cmake`, `just`, `cargo-deny` and `cargo-about`.
- Rust, through rustup:
  ```sh
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  ```
  The exact Rust version is pinned in `rust-toolchain.toml` and installed automatically
  on the first build.

## Building and checking

```sh
just hooks   # once after cloning: run the checks before every push
just check   # formatting, lints, tests, dependency licences and advisories
```

Builds use at most three parallel jobs (set in `.cargo/config.toml`) so they stay
comfortable on an 8 GB Mac.

## Licence

utter is licensed under the GNU Affero General Public License v3.0 or later. See `LICENSE`.
If you run a modified version of utter for others over a network, you must offer them
its source code.
