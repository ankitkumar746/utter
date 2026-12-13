# utter

Local speech-to-text for the Mac, with a small local API for other apps.

utter runs a speech model on your own Mac. Nothing is sent to a cloud service. Other apps
on the same Mac talk to it over a private socket that only your user account can reach.

**Status: second stage under way.** utter works from the command line, as a login
service with a local API, shows its state in the menu bar, and types what you say while
you hold Right Option.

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

## Installing

```sh
git clone https://github.com/ankitkumar746/utter.git && cd utter
brew bundle          # build tools (see Requirements)
just signing-setup   # once: makes utter's own code-signing identity
just install         # builds and signs ~/Applications/utter.app
utter setup          # checks the Mac, gets the model, starts utter at every login
```

utter runs as a small signed app, `~/Applications/utter.app`, so that macOS remembers the
permissions you give it (microphone, and later typing into other apps) across updates.
`just signing-setup` makes a code-signing identity that never leaves your Mac, kept in
its own keychain (`~/Library/Keychains/utter-signing.keychain-db`) with a password you
choose; nothing else uses it. `just install` asks macOS for that password each time it
signs a new build, then locks the keychain again. The `utter` command
(`~/.cargo/bin/utter`) is a link to the app, so both are always the same build.

`utter setup` asks before each step. It creates `~/.utter` (private to you) and a client
token for the `utter` command itself, offers the default model's download (you accept
its licence there; a correct file already in `~/.utter/models` is used without
downloading), makes it the active model, and starts utter as a login service. macOS then
shows a one-time "Background Activity" notice for utter: that is the login service.
Before starting utter it gets dictation's three permissions, one at a time: it has
utter.app ask macOS (Input Monitoring, Microphone, Accessibility); you allow the
microphone in macOS's window, switch utter on in System Settings for the other two, and
setup checks each worked. The utter it then starts has them all, so dictation works right
away (a utter that was already running is offered one restart). Over SSH or with
`--yes` it asks nothing and tells you to run `utter setup` at the Mac.
`utter setup --yes` answers every step except the licence: setup asks for that at a
terminal, and without one tells you to run `utter models download <model>`.

To update: `git pull`, then `just install` (it restarts utter if it is running).

### The menu bar icon

While utter runs, its icon sits in the menu bar. Click it for:

- a status line: `utter: ready`, `utter: loading model…`, `utter: busy with another app`,
  `utter: starting…`, `utter: stopping…`, or `utter: error — …` with a short reason
  (`utter status` and `utter doctor` give the details); `— sandbox OFF` is added while
  the worker sandbox is turned off;
- a dictation line: `Hold right ⌥ to dictate`, `Listening…`, `Transcribing…`, or why
  the last dictation failed (until the next one);
- when a permission dictation needs is missing, a line that opens the right page of
  System Settings;
- **Copy last transcript**: copies your last dictation (greyed out until there is one);
- **Quit utter**: stops utter, the same as `utter stop`. It starts again at your next
  login (if login start is on), with `utter start`, or by opening utter.app.

There is only ever one utter. Opening utter.app from Finder, or typing `utter daemon`,
does what `utter start` does. Only `utter daemon --headless` (for debugging) runs inside the
terminal, without the icon, and only when no other utter is running. The icon never
appears over SSH, or for a development home (`UTTER_HOME`).

To remove utter: `just uninstall`. It removes the login service, the permissions macOS
gave utter, the app, the `utter` link and `~/.utter` (models, tokens, settings and kept
recordings), then asks whether to also delete the signing keychain.

### Dictation

Hold **Right Option** and speak; let go and utter types the text where your cursor is.

- A quick tap (under a quarter second) does nothing, and Right Option with another key in
  the first second (a shortcut such as ⌥←) is left to that shortcut. Left Option never
  starts dictation.
- utter records from the moment the key goes down. A short sound (Tink) says it is
  listening; if the model is not loaded yet the sound waits for it, but nothing you say
  is lost. Pop when you let go; Basso when something went wrong, and the menu says what.
- To type, utter puts the text on the clipboard, presses ⌘V, and puts your clipboard
  back half a second later (only if nothing else was copied in between). The text is
  marked so clipboard managers skip it, and stays on this Mac (no Universal Clipboard).
  If your clipboard held a password from a password manager, utter empties it instead
  of putting the password back. ⌘V uses the key that types "v" in your keyboard layout.
- New lines become spaces, and a dictation can be up to 5 minutes long.
- In a password field nothing is recorded: Basso, and the menu says so.
- Locking the screen, sleep or switching user during a hold throws that dictation away
  silently; nothing is typed afterwards.
- If utter cannot type the text, it says `Not pasted: use Copy last transcript`.
- A small capsule at the bottom of the screen (above the Dock, on the display with the
  mouse pointer) shows what is happening: grey moving bars while the model loads, bars
  that follow your voice while listening, pulsing dots while transcribing. When
  something goes wrong, it says what for 2 seconds (`indicator_message_seconds`) with a red logo. It never takes
  the keyboard or clicks, does not move while shown, and is gone (nothing running)
  between dictations. With Reduce motion on (System Settings → Accessibility → Display)
  it stands still and says `loading…` in words. utter asks macOS to leave it out of
  screenshots, recordings and screen sharing unless `indicator_in_screen_capture` is on;
  some recording apps capture it anyway. It only ever shows utter's own fixed words,
  never what you said.

Dictation needs three permissions (`utter setup` gets them; skipped ones are asked by
macOS at first use, or switched on in System Settings):

| Permission | Why | Without it |
|---|---|---|
| Input Monitoring | to notice Right Option (utter looks at nothing else, and at other keys only to see whether one was pressed in the first second of a hold) | no dictation; the menu offers to open Settings |
| Microphone | to record while you hold the key | no dictation |
| Accessibility | to press ⌘V | the text is left on the clipboard for you to paste |

Accessibility lets an app press keys and click for you: it is full control of the user
interface. utter uses it only to press ⌘V once per dictation.

After allowing Input Monitoring or Accessibility, run `utter restart`: macOS tells a
running app about these two only when it starts again.

Settings: `dictation` (on), `sounds` (on), `dictation_output` (`type`; `clipboard` to
only copy the text; `type_and_copy` to type it and leave it on the clipboard),
`dictation_indicator` (on: the capsule), `indicator_in_screen_capture` (off),
`indicator_message_seconds` (2). Dictation needs the menu bar icon: without it (`--headless`, after a
menu crash) it is off.

## Using utter

Every command has `--help`, and fails with a message saying what to do next. Commands
that print data take `--json`.

### Running

```sh
utter start                # start utter now (does not change start at login)
utter stop                 # stop it now (a job in progress gets up to 15 s); it starts again at login if login start is on
utter stop --force         # stop it at once, dropping a dictation or job in progress
utter enable               # start utter at every login from now on, and now
utter disable              # stop it starting at login (a running utter keeps running)
utter restart              # a new utter process: how a newly installed utter is put to use
utter cancel               # stop the transcription running now, and unload the model
utter status               # running or not, start at login, then state, model, memory, speed
```

`utter status` opens with two lines, coloured in a terminal (`NO_COLOR=1` turns colour
off; `--json` is never coloured and adds `running` and `start_at_login`):

```
utter      ● running (pid 85807)      green; starting…/stopping… yellow; error red
at login   ● enabled                  green; disabled grey
```

When utter is not running, `utter status` says how to start it and exits with 1.
`utter service status` is another name for `utter status`.

utter runs under launchd (like a systemd service): `stop` and `restart` let a
transcription in progress finish for up to 15 seconds. The app whose transcription
`cancel` stops gets an error saying it was stopped from the command line; the model loads
again on the next request.

### Transcribing a file

```sh
utter transcribe recording.wav            # prints the text
utter transcribe recording.wav --json     # the full reply
```

The file must be a WAV, 16 kHz, mono, 16-bit, at most 10 MB (about 5 minutes).
`--lang` and `--no-trim` change one request. utter never keeps recordings sent by
`utter transcribe` or other apps (`--no-keep` is still accepted and changes nothing).

### Settings

```sh
utter config list                  # every setting and its value ("(default)" when unchanged)
utter config get keep_recordings
utter config set keep_recordings 5
```

Settings live in `~/.utter/config.toml`; you can also edit it by hand. The running utter
applies changes within 2 seconds. While the file has a mistake, utter refuses
transcriptions and `utter status` says what is wrong.

| Setting | Default | What it does |
|---|---|---|
| `idle_unload_minutes` | 5 | Minutes without use before the model is unloaded; 0 = never (keeps about 1 GB in use) |
| `keep_recordings` | 3 | Recent dictations kept, with their text (0 to 10) |
| `trim_silence` | true | Cut silence before transcribing |
| `use_hints` | false | Pass apps' vocabulary hints to the model |
| `dictation` | true | Push-to-talk dictation with Right Option |
| `sounds` | true | Sounds when dictation starts, stops and fails |
| `dictation_output` | type | `type` types the text (your clipboard is put back); `clipboard` only copies it; `type_and_copy` types it and leaves it on the clipboard as a normal copy (replacing what was there; it can sync to your other devices) |
| `dictation_indicator` | true | The capsule at the bottom of the screen while you dictate |
| `indicator_in_screen_capture` | false | Let screenshots, recordings and screen sharing show the capsule |
| `indicator_message_seconds` | 2 | Seconds the capsule shows a problem (1 to 30) |
| `notifications` | true | A macOS notification when utter has a problem |
| `log_level` | info | Lowest level written to the log |
| `log_max_files`, `log_max_size_mb` | 5, 5 | Log files kept, and the size of each |
| `memory_target_mb`, `memory_limit_mb` | 450, 1536 | The speech worker's normal ceiling, and the limit above which it is ended |
| `max_connections` | 3 | Connections that may wait to send their request at once |
| `max_queued` | 10 | App requests that may wait for their turn at once (1 to 10) |
| `worker_sandbox` | true | Run the speech worker in its sandbox (see Privacy and security); keep it on |

The model is chosen with `utter models use`, not `config set`.

### Apps

Each app that uses utter has its own token (see [docs/integration.md](docs/integration.md)).

```sh
utter clients add myapp      # creates ~/.utter/clients/myapp.token; the app reads it from there
utter clients list           # each app and how long its requests may wait
utter clients set myapp --wait 30   # its requests wait up to 30 s for their turn
utter clients rotate myapp   # a new token; the old one stops working
utter clients revoke myapp   # the app can no longer use utter
```

utter transcribes one recording at a time. When an app's request arrives while another
is being transcribed (yours or another app's), it waits for its turn: up to 10 seconds
unless you set a different time for that app (0 to 120; 0 means "answer busy at once").
Your own dictation always goes first. `utter cancel` also turns away the requests that
are waiting. The `utter` command has its own token, `cli`, made by `utter setup`;
revoking it needs `--force`.

### Kept recordings and the log

```sh
utter history list     # your last few dictations, with their text
utter history clear    # delete them (asks first; --yes to skip the question)
utter log              # the last 20 log lines; --tail N for more, -f to follow
```

The log has no audio and no text from recordings.

### When something is wrong

```sh
utter doctor            # checks folders, settings, the model file's checksum, the service, dictation's permissions and memory
utter doctor --fix      # also removes leftover temporary token files
utter doctor --engine   # also loads the model here and transcribes a built-in clip
```

Each problem comes with the command that fixes it. Dictation in particular:

- **Right Option does nothing:** Input Monitoring is off, or was switched on after utter
  started. Switch utter on under System Settings > Privacy & Security > Input
  Monitoring, then `utter restart`.
- **The text only lands on the clipboard:** the same for Accessibility (also under
  Privacy & Security, not the Accessibility item in the sidebar), then `utter restart`.
- **"Not dictating into a password field" everywhere:** another app has turned on
  secure keyboard input, for example Terminal's Secure Keyboard Entry (Terminal menu);
  turn it off there.
- `utter status` shows `dictation  on — Microphone ✓ · Input Monitoring ✓ ·
  Accessibility ✓` when all three are allowed.

`--engine` shows the speech engine's
own messages; it refuses while utter has its model loaded (two at once may not fit in 8
GB): `utter cancel` unloads it first.

When utter has a problem (a broken settings file, a model that fails to load, a worker
that keeps crashing), macOS shows a notification, at most once per problem every 10
minutes (none for "no model chosen"). macOS shows these as coming from Script Editor,
and clicking one opens an empty Script Editor window: close it and run `utter status`.
`utter config set notifications false` turns them off.

## Privacy and security

- Recordings and text stay on your Mac. utter connects to the internet only to download
  a model, and only when you ask.
- Only your macOS user account can reach utter's socket, and each app needs its own
  token (`utter clients`), which you can revoke.
- The microphone is open only while you hold Right Option (the orange dot shows it).
  utter never records which keys you type: it listens for Right Option, and only during
  the first second of a hold for whether any other key was pressed. Keys sent by other
  programs are ignored.
- Your clipboard is saved in memory for half a second while utter types, then put back;
  a password manager's concealed password is never saved or put back.
- utter keeps your last 3 dictations and their text in `~/.utter/history/` so you can
  look back (`utter config set keep_recordings 0` keeps none). Recordings sent by other
  apps are never kept. The log has times and lengths,
  never audio or text.
- What it cannot protect against: other software already running as your user (it can
  read the token files and kept recordings), and the administrator (root). Time Machine
  and other backups copy `~/.utter` like any folder, tokens and kept recordings included,
  and the golden recordings in `~/Library/Application Support/utter/golden/` if you made
  any (see `docs/development.md`).
  A crash report from macOS can hold file paths and a few raw values from memory, not
  recordings.
- The speech worker, the part that decodes audio and runs the model, runs in a macOS
  sandbox. It can read only the model files and the few system values it needs (CPU,
  memory and OS version: not the computer's name or hardware ID), write only its own GPU cache
  (`<user cache>/local.utter.worker`), and is refused the network, your files (tokens,
  kept recordings, settings), the microphone, the keyboard, the clipboard and starting
  other programs. `utter doctor` checks this every time, and utter checks it before it
  first starts the worker. If a macOS update ever breaks the sandbox, utter stops
  transcribing and says so; `utter doctor` explains, and only when the check could not
  run does it offer `utter config set worker_sandbox false`, at the cost of that
  protection (`utter status` and `utter doctor` show it while it is off). After a worker
  crash its cache folder is emptied, so nothing it wrote is reused.

App authors: `docs/integration.md` has the details.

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
| `parakeet-unified-en-0.6b-Q8_0` (default) | 731 MB | about 1 GB | English; 1.4% of words wrong on the test clips |
| `parakeet-unified-en-0.6b-Q4_K_M` | 477 MB | about 720 MB | English; smaller build; 1.3% of words wrong on the test clips (one word fewer: about the same) |

Memory includes the part the graphics processor holds, which macOS counts as system
("wired") memory rather than under the utter process. utter unloads the model after 5 idle minutes (`idle_unload_minutes`).

## Building and checking

```sh
just hooks   # once after cloning: run the checks before every push
just check   # formatting, lints, tests, dependency licences and advisories, accuracy
```

`just check` includes the real-model tests and the golden accuracy run, so it needs the
default model downloaded; see `docs/development.md`.

Builds use at most three parallel jobs (set in `.cargo/config.toml`) so they stay
comfortable on an 8 GB Mac.

## Licence

utter is licensed under the GNU Affero General Public License v3.0 or later. See `LICENSE`.
If you run a modified version of utter for others over a network, you must offer them
its source code.

utter is built from open-source libraries under their own licences: see
`THIRD-PARTY-LICENSES.md` (generated by `just notices`) and `THIRD-PARTY-NOTICES.md` (data
and models).
