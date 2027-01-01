# Developing utter

## Checks

| | runs | when |
|---|---|---|
| `just check-ci` | formatting, lints, the unit, integration and contract tests (with a fake speech engine), dependency checks, and whether `THIRD-PARTY-LICENSES.md` is current (`just notices` rewrites it; needs `cargo-about` from the Brewfile) | GitHub, on every pull request and on `main` |
| `just check-mac` | the real-model tests and the golden run | on a Mac with the model: before a release, and before merging a change to the engine, the worker, the audio or a dependency |

`just check` runs both. The pre-push hook checks only the formatting (`just hooks` once after
cloning).

## The app bundle and signing

Developers need `brew bundle` once (just, cargo-deny, cargo-about, cmake) and Rust. New users
run `./install.sh`, which needs none of the developer tools: it checks the build tools, then
runs `scripts/signing-setup.sh` (if there is no identity), `scripts/bundle.sh` and
`utter setup`.

`just install` runs only `scripts/bundle.sh`, which:

1. picks `/Applications`, or `~/Applications` when you cannot write there or its `utter.app`
   is another app or another user's. It refuses a folder that other users can change (and
   offers the `chmod`); the `admin` group may change it, since its members can become root
   anyway;
2. finds the `utter-dev` identity in `~/Library/Keychains/utter-signing.keychain-db`
   (made by `just signing-setup`, `scripts/signing-setup.sh`);
3. builds the release program. If `utter.app` already holds this build (its
   `Resources/build-id`) and is signed with this identity, it skips to step 7;
4. lays out `.utter.app.new` beside the old app, from `packaging/` (`Info.plist.in`,
   `utter.entitlements`, `AppIcon.icns`);
5. signs it with hardened runtime and the microphone entitlement only (the one moment
   the keychain is unlocked), then locks the keychain;
6. has `codesign` check that the app is intact and signed with this exact certificate, swaps
   it in, and checks it again there. A failure or Ctrl-C puts the old app back;
7. links the `utter` command to it: the first of Homebrew's `bin`, `~/.cargo/bin` and
   `~/.local/bin` that is on PATH and writable, else `~/.local/bin`. It replaces and removes
   only links to `utter.app`;
8. restarts a running utter, or points the login entry at the new app;
9. removes the copy in the other Applications folder, once no login entry names it.

The login service runs only a program inside an `utter.app` whose signature verifies
and names utter's identity (`utter daemon --launchd`); a development build in `target/`
is refused. macOS ties the permissions it grants to that identity, so they survive
rebuilds. `UTTER_SIGN_IDENTITY` and `UTTER_SIGN_KEYCHAIN` change the name and keychain.

To start over: `just uninstall` (say yes to deleting the keychain), then `./install.sh`.

`scripts/uninstall.sh` is also built into the program (`utter uninstall`), so it must not
need another file of the repo. `tccutil` resets only an app that macOS can find. When
`utter.app` is already gone, the script registers an empty app with utter's ID in
`~/Library/Caches`, resets, and removes it again. (In the temporary folder, `tccutil` does
not find it: tried on macOS 27.3 with a made-up ID.)

The tests never sign with the keychain: they lay out a bundle without signing
(`scripts/bundle.sh --assemble-only`) or sign one ad hoc.
`crates/utter/tests/install_scripts.rs` runs the scripts with `UTTER_TEST_DIR`, a temporary
folder. With it set, HOME must be inside that folder, and /Applications, Homebrew's folder and
every tool that changes the Mac (`launchctl`, `tccutil`, `lsregister`, `security`, `codesign`,
`defaults`, `getconf`, `brew`, `cargo`) come from it too. A release build of
`utter uninstall` ignores it. `crates/utter/tests/stand_in.sh` plays those tools. A new
tool in a script must go through its `tool` function.

## The menu bar app (`utter-app`)

The daemon runs on its own thread; the main thread runs AppKit (`NSApplication`,
accessory app) for the menu bar icon. `utter_app::handover::decide` picks how a start
ends in exactly one utter: launchd's copy (`daemon --launchd`) runs, with the menu only
for the default home and a window server; a typed `utter daemon`
does what `utter start` does; opening utter.app opens the window, which starts utter if it is
stopped (a running utter is told by macOS and opens the window, `macos/reopen.rs`); `--headless` or `UTTER_HOME` runs headless in the foreground.
Every test runs headless (tests use their own `UTTER_HOME`).

- The daemon sends the menu its state through `control_with_app()`: nothing until it
  holds the lock and listens on its socket, then each change (no polling), ending with
  `Stopping`. A copy that loses the lock never shows an icon.
- Menu texts are fixed per state (`menu::view`); the menu is changed only where a value
  changed (`menu::changes`). The icons are `crates/utter-app/assets/menu-*.png`, drawn by
  `python3 packaging/icon/draw.py --menu <dir>`.
- Unsafe code: `crates/utter/tests/no_unsafe.rs` allows it only in the files it lists, each
  with its reason, and bans the objc2 macros that hide it (plan C10). `vendor/` holds code by
  others, which has unsafe code of its own: the same test pins every file of it by its checksum
  (`vendor/tinyasr/SHA256SUMS`).

## Dictation

```
key tap thread ──Input──┐
watch thread ───────────┤ (Tick, KeyNotHeld, SessionLost)
mic thread ── MicFailed ┤──► main queue: dictation::Flow ──► daemon (in-process channel)
daemon reply ───────────┘                                ◄── Transcribed
```

- The decisions are plain Rust, tested without a Mac session: `ptt.rs` (hold and tap),
  `keys.rs` (what a tap event means), `dictation.rs` (the flow, over the `Env` trait),
  `output.rs` (typing and the clipboard), `menu.rs`. `macos/` only does the calls.
- Threads: `utter-keytap` runs a listen-only FlagsChanged tap for utter's whole life
  (re-created up to 20 times if macOS switches it off); there is no tap for ordinary keys:
  each event carries macOS's counts of key presses and clicks. A key count that moved in
  the first second means a shortcut; either count moving during a tap means it was not one; `utter-watch` checks every 50 ms while the key or a recording is
  on (1 s otherwise) the trigger key, the count, the screen lock and that the Mac is awake;
  `utter-mic` opens the microphone per hold through handy-recorder; `utter-clipboard`
  reads the clipboard with a 500 ms limit.
- Live words (`dictation_live`): the microphone thread cuts the recording into 100 ms pieces
  (`live.rs`) and never waits: a full queue (30 s) ends the live words, not the recording. The
  daemon runs them as one job in the dictation's place in line, from the moment the hold is
  confirmed, and hands the job slot on to the full pass. `paste` uses the live text unless it
  failed, fell behind or is empty. `LiveText` hides its words in `Debug`.
- Quick actions (`dictation_control_undoes`): `ptt.rs` decides from the modifier events that a
  recording is thrown away (`Throw`) or that the last one is taken back
  (`Undo`); `quick.rs` says whether ⌘Z may still be pressed (same app in front, macOS's
  counts of keys and clicks unmoved, utter's own presses allowed for). macOS may or may not count
  utter's own ⌘V, so one key within 100 ms of it cannot be told from the user's.
- The daemon side is `utter-daemon/src/dictation.rs`: the same checks and worker as an
  API request, waits up to 60 s behind another app's job, saved to history with
  `source = dictation` (client `utter`) unless nothing was heard. Quitting drops a
  running dictation.

## The worker sandbox

The worker runs as `/usr/bin/sandbox-exec -p <packaging/worker.sb> -D EXE=… -D EXE_DIR=…
-D APP=… -D MODELS=… -D CACHE_ROOT=… <utter> worker` (`crates/utter-daemon/src/sandbox.rs`).
The profile denies everything by default; each allow has its reason in the file, and
`sandbox::tests` compares its allows with a fixed list, so a new rule needs a reviewed
change to that test. Paths are passed resolved (`/var` → `/private/var`), and load paths
must be inside the models folder. The binary embeds an Info.plist with the id
`local.utter.worker` (`crates/utter/build.rs`), which names the worker's private Metal
cache, since inside the sandbox it cannot read utter.app's own Info.plist.

- `utter worker --sandbox-probe` (hidden) tries what the worker must never do and prints
  `refused`/`allowed` per try; `sandbox::self_check` runs it through the real profile
  (used by `utter doctor`, by the supervisor before the first sandboxed worker and after
  the sandbox is turned back on, and by `tests/sandbox_probe.rs`). A try allowed that
  must be refused is a leak (latched until the setting changes); anything else means the
  check could not run and counts like a crash.
- Not by the probe, checked once by hand (blueprints research 2026-12-11): event taps,
  posting key events and opening input devices are refused.
- To see what the sandbox refuses while debugging:
  `log show --last 5m --predicate 'sender=="Sandbox"' --style compact | grep 'utter('`.
  Refusals of `/System/Cryptexes`, `/etc`, the window server and `tccd` are normal.
- A model on the CPU inside the sandbox, a `sandbox-exec` that cannot start, or crashes
  before any sandboxed load are the `error` state (`ErrorReason::Sandbox`, `SandboxCpu`),
  never a silent fallback.

- sysctl reads are a named list. A refused one does not crash the worker, it silently
  falls back (a wrong CPU count, say), so after an engine or macOS update, check for
  refusals: run `just test-model`, then
  `/usr/bin/log show --last 10m --predicate 'sender == "Sandbox" AND eventMessage CONTAINS "sysctl"' | grep 'utter('`
  (`/usr/bin/log`: zsh has its own `log`). Add any name it shows to `worker.sb`.

## Real-model tests

`just test-model` runs the real speech engine against the installed model, one test at a
time, since each loads a 731 MB model. They need these files:

| File | What |
|---|---|
| `~/.utter/models/parakeet-unified-en-0.6b-Q8_0.gguf` | the default speech model |
| `~/.utter/models/ggml-silero-v6.2.0.bin` | the silence detector (Silero VAD, MIT) |

`UTTER_TEST_MODEL` and `UTTER_TEST_VAD` point the engine tests at other files. Get them
with `utter models download`. One test goes through the list's other models: it tests each
one that is in `~/.utter/models` (or the folder in `UTTER_TEST_MODELS`) and names those that
are not. The last test runs the real `utter daemon` in a temporary
home with both files hard-linked in and recorded as verified (the daemon refuses
unverified files and symbolic links; hard links need the temporary folder on the same
disk as `~/.utter`): it waits for the self-test (about half a minute), transcribes speech
with trimming, then a 4.6-minute recording, and prints the worker's memory peak. The tests make their
speech with macOS `say` at run time; that audio is never stored in the repo.

Avoid running the real-model tests while the installed utter has a model loaded: on an
8 GB Mac two loaded models at once push the machine into swap.

## The TinyASR engine

`vendor/tinyasr` is an unchanged copy of TinyASR's source with a manifest of utter's own;
its `README.md` says from which commit, and why it is a copy. The worker picks the engine by
the model's file name: `.tzf.gz` is TinyASR's, anything else transcribe.cpp's. TinyASR runs
on the processor, so its list entry has `on_cpu`: for it, the sandbox check that a model is
on the graphics processor expects the opposite. It does not load without its own silence
detector (`needs_silence`).

## Golden accuracy run

`just golden` (part of `just check`) sends every golden clip through a `utter daemon` of
its own, in a temporary home, with the default model, and scores each reply by the share
of words wrong. It keeps no recordings and refuses to start while your own utter has a
model loaded. It takes about a minute.

The clips:

- `tests/golden/public/`: LibriSpeech test-clean clips (CC BY 4.0, see
  `THIRD-PARTY-NOTICES.md`) with their published transcripts in `clips.toml`;
- made at run time: 10 s of digital silence (utter must find no speech in it), white and
  pink noise, and one clip mixed with white noise at 10 dB;
- your recordings, if `~/Library/Application Support/utter/golden/` exists (or
  `UTTER_GOLDEN_DIR`): read them from `tests/golden/script.md` and add each with
  `just golden-add <name> <file>`. The folder must be yours and closed to others (0700).

Scoring: text is compared word by word after normalising (lower case, punctuation
removed, `4:15` and `3.5` kept whole). A reference may accept alternatives, written
`{disk|disc}`; add one only after checking that the model's form is a correct spelling.
`terms` (from the script's `Hints:` lines) are sent as hints and counted: how many appear
in the reply is shown beside each clip, but not judged.

Each clip is compared with its baseline (`tests/golden/baseline.json`; yours is
`baseline.json` in the private folder). A clip fails when it gets more than 5 points
worse and has at least 2 more wrong words (fewer shows as "slightly worse"); when a clip
with no words to say gets any; when its reference or audio changed since the baseline;
when a public clip has no baseline or is over 10% wrong (with at least 2 wrong words);
when utter refuses it ("not run"); or when utter finds speech in the generated silence
(or cannot check it). A whole set fails when its total gets more than 1 point worse.
Only one golden run at a time; a run cleans up temporary homes left by one that was
killed. A baseline made with another
model does not count. Memory is shown (the worker's peak), never judged.

- `just golden-accept` runs and saves the results as the new baselines, after showing
  what changed (refused if a clip did not run). The public baseline's history is in git;
  yours keeps each previous one as `baseline-<time>.json`. Look at the table first: a clip the model gets wrong on the first run
  sets a weak baseline. Fix references that are wrong instead of accepting them.
- `just golden --compare` also runs the smaller Q4_K_M model (if downloaded) and the
  clips with terms with hints on, and prints one table to compare.

- `just golden --model <id>` runs the public clips with another downloaded model and prints
  its share of wrong words and its memory. Other models have no baseline, so each clip says
  "no baseline" and the run counts as failed; read the totals.

What utter wrote for the public clips is in `target/golden/<model>.json`. Nothing the
run prints holds the text of your recordings or what utter wrote for them; that stays in
`results-<model>.json` in the private folder.

## Self-test clips

`crates/utter/assets/selftest/` holds the two clips the daemon's self-test transcribes
(LibriSpeech dev-clean, CC BY 4.0; see `THIRD-PARTY-NOTICES.md`) with their transcripts.
They are built into the `utter` program. `crates/utter/tests/audio/` holds a short clip in
several of the formats `utter transcribe` reads, for its tests. `.gitignore` keeps every other WAV file out of
the repository.

## Downloads in tests

The download tests serve files from a local HTTP server and call
`utter_core::download::fetch_from` with its plain `http://127.0.0.1:<port>/` address
(the only non-https address it accepts). The expected size and checksum still come from
the model list. The `utter` program itself always downloads from the pinned https
address.

The daemon tests use their own small model list (`DaemonOptions::models`), whose files
hold the four bytes `fake`, and record them as verified the way `utter models download`
does.
