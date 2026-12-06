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

## Models

utter does not ship a speech model; you download one with utter, which also gets the
small silence detector used to trim quiet parts of a recording.

```sh
utter models list                 # every model utter knows: size, memory, licence, status
utter models download <model>     # download and check a model (asks you to accept its licence once)
utter models use <model>          # make a downloaded model the active one
utter models remove <model>       # delete a model you no longer use (not the active one)
```

For the default model: `utter models download parakeet-unified-en-0.6b-Q8_0`. You can
keep several models downloaded; one is active at a time. Switching waits for a
transcription in progress, then unloads the old model; the next request loads the new
one.

Each model comes from its maker under its own licence; utter shows the licence's name and
link and asks once per model. `--yes` accepts without asking, for scripts.

Downloads are checked against the size and SHA-256 checksum built into utter, from a
pinned upstream version, over https only. utter loads only files it has checked this
way: a file placed by hand, or changed after the check, is refused until
`utter models download <model>` checks it again (a file that is already correct is
recorded without downloading anything). Downloading is the only time utter connects to
the internet, and only when you ask. It goes through the proxy set in `https_proxy` (or
`HTTPS_PROXY`, `ALL_PROXY`) if your shell has one; the checksum check is the same.

| Model | Download | Memory while loaded | Notes |
|---|---|---|---|
| `parakeet-unified-en-0.6b-Q8_0` (default) | 731 MB | about 1 GB | English |
| `parakeet-unified-en-0.6b-Q4_K_M` | 477 MB | about 720 MB | English; smaller build, accuracy not yet measured on a full test set |

Memory includes the part the graphics processor holds, which macOS counts as system
("wired") memory rather than under the utter process. utter unloads the model after 5 idle minutes (`idle_unload_minutes`).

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
