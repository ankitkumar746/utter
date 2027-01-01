# utter

**Speech-to-text that never leaves your Mac.** Hold Right Option, speak, let go: utter
types what you said wherever your cursor is. Other apps on your Mac can use it too,
through a small private API.

<p align="center"><img src="https://raw.githubusercontent.com/ankitkumar746/media/294ede7bc73ce6783301f146b90f8a3473abc274/utter/svg/dictation-desktop.svg" width="860" alt="Hold Right Option and speak: utter pastes a prompt into a coding agent in Terminal, then a message into a chat app"></p>

- **Private.** The speech model runs on your Mac. No account, no cloud; utter goes online
  only when you ask: to download a model, or to look for a new version.
- **Fast.** A short sentence is typed about a second after you let go: 0.1 to
  0.2 s of work per second of speech on an 8 GB Apple Silicon MacBook, with 1.3% of
  words wrong on the public test clips (with the recommended model).
- **Your choice of model.** The setup offers four, from 33 MB to 731 MB to download and from
  about 400 MB to 1 GB of memory while in use. You can switch at any time.
- **For your apps too.** A local API over a socket only your user can reach, with a token
  per app you can revoke ([integration guide](docs/integration.md)).
- **Careful with your Mac.** The model is unloaded when idle, the part that runs it is
  sandboxed with no network or file access, and your clipboard is put back after typing.

## What it does not do (yet)

- Runs only on Macs with Apple Silicon; no Intel, Windows or Linux.
- English only for now. Some of the speech models utter offers know more languages, but
  utter cannot use them yet.
- No prebuilt download: you build it from source (one command, below).
- `utter transcribe` does not read WMA files, nor WebM and MKV files whose sound is not Opus,
  and does not tell who is speaking.
- Best with one person near the mic. Recordings of meetings come out with many more
  mistakes, most of all when the mic is far away or people talk at once.

## Requirements

- A Mac with Apple Silicon, 8 GB of memory or more. Tested on macOS 27; the oldest
  supported version is not established yet.
- About 1.5 GB of disk for a speech model, plus about 1 GB for building utter.
- Apple's command line tools (`xcode-select --install`) and [Homebrew](https://brew.sh).
  The installer offers to add the other two build tools, cmake and Rust.

## Install

```sh
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/ankitkumar746/utter/main/get.sh)"
```

This downloads the newest release into `~/utter` and starts the installer there. To look at
the code first, or to choose the folder yourself, do the same by hand:

```sh
git clone https://github.com/ankitkumar746/utter.git
cd utter
./install.sh
```

The installer first says what it will do, and asks before it starts. It builds utter (the
first time takes several minutes), puts it in your Applications folder, and opens its window
for the setup, which downloads the speech model and helps you allow utter in macOS. Building
also downloads the libraries utter is built from.

It also asks you to choose a password, at least 8 characters long. Keep it: each update asks
for it. [The guide](docs/guide.md#installing-updating-removing) says why, and explains each
step. If the installer stops, solve what it says and run `./install.sh` again.

## Try it

Click into any text field, **hold Right Option**, say a sentence, and let go. A small
capsule at the bottom of the screen shows utter listening, then the text appears.

Or transcribe a recording of any length: a voice memo, an MP3, a video (this clip comes with
the repo):

```sh
utter transcribe tests/golden/public/1284-1181-0007.wav
```

```
she poured into the dish a quantity from each of these bottles.
```

Prefer no Terminal? Drop the file on the **Recordings** page of utter's window.

The first request loads the model (a few seconds); after that, replies are quick.

## Using utter

<img src="https://raw.githubusercontent.com/ankitkumar746/media/d019a2e9e8c61d772f3dac0160d3247ff8449bb3/utter/svg/terminal.svg" width="760" alt="utter status, utter transcribe on a sample clip, and utter clients add, in a terminal">

| Command | What it does |
|---|---|
| `utter window` | Opens utter's window: settings, models, permissions, last dictations, and turning recordings into text |
| `utter status` | Whether utter is running, its model, memory and speed |
| `utter transcribe talk.m4a` | Prints the text of a sound or video file of any length, and says where some may be missing (`-o notes.txt` saves it) |
| `utter config list` / `utter config set <setting> <value>` | Shows or changes settings |
| `utter models list` | The speech models utter offers, and which one is active |
| `utter clients add <app>` | Lets another app use utter, with its own token |
| `utter history list` | Your last 3 dictations (kept so you can look back; `keep_recordings 0` keeps none) |
| `utter stop` / `utter start` / `utter restart` | Stops or starts utter (it also starts at every login) |
| `utter doctor` | Finds problems and says how to fix each |
| `utter uninstall` | Removes utter and everything it stored; asks first |

Every command has `--help`, and commands that print data take `--json`.

You do not need the Terminal for everyday use. While utter runs, its menu bar icon shows its
state, copies your last dictation, and quits it. **Open utter…** in that menu, or opening
utter from your Applications folder, opens [its window](docs/guide.md#utters-window) with the
settings, models, permissions and your last dictations.

[The guide](docs/guide.md) covers each command, every setting, the menu, dictation's
fine print and troubleshooting.

## Dictation

Hold **Right Option** and speak; let go and utter types the text.

- Prefer another key? Right Command, Fn or Left Option: pick it in the menu or the window. For
  long dictations, choose tap to start, tap to stop instead of holding.
- Want to see your words while you speak? Turn on **Live words** in the menu (off by default).
- Misspoke? Turn on **Quick actions (beta)** in the window. Then hold Control while you let go of
  the key, and nothing is typed. Or hold Control and quickly tap the key to undo the last dictation.
- A quick tap while in hold mode, or the key used in a shortcut (⌥←), does nothing.
- Sounds say when it is listening, when it stops, and when something went wrong.
- utter does not start recording in a password field, and stops if one takes focus.
- To type, utter pastes the text and puts your clipboard back half a second later.
  `utter config set dictation_output clipboard` only copies it instead.

Dictation needs three macOS permissions, which the setup asks for:

| Permission | Why |
|---|---|
| Microphone | to record while you dictate |
| Input Monitoring | to notice the trigger key (never which other keys you type) |
| Pasting (optional on macOS 27.3 and later) | to press ⌘V once per dictation (and ⌘Z only if you turn on Quick actions); without it your words are copied and you press ⌘V. macOS 27.3 calls it "System & App Protection Override", older versions "Accessibility" |

**The trigger key does nothing?** Switch utter on under System Settings › Privacy &
Security › Input Monitoring, then run `utter restart`. More in
[troubleshooting](docs/guide.md#when-something-is-wrong).

## For app authors

utter answers on a unix socket at `~/.utter/utter.sock`, with a token per app:

```sh
utter clients add myapp      # writes ~/.utter/clients/myapp.token for your app to read
```

```sh
curl --unix-socket ~/.utter/utter.sock http://utter/v1/health
```

Requests queue for their turn (the user's own dictation goes first). The
[integration guide](docs/integration.md) has the API, its rules and a checklist for your
app; [openapi.json](docs/openapi.json) describes it for tools.

## Privacy and security

- Recordings and text stay on your Mac, unless you save a text in a folder that iCloud copies; the log has times and lengths, never audio or text.
- The microphone is open only while you dictate.
- Only your macOS user can reach utter's socket, and each app needs a token you can revoke.
- The speech worker runs in a macOS sandbox: no network, no access to your files, the
  microphone, the keyboard or the clipboard. `utter doctor` checks it.
- utter cannot protect against other software running as your user, or the
  administrator. Details, and what backups copy:
  [the guide](docs/guide.md#privacy-and-security).

## Update and uninstall

**Check for Updates** on the About page of utter's window tells you when there is a newer
version. To update, run the install command again. If you cloned utter yourself, run this in that
folder instead. Either way, utter restarts if it is running:

```sh
git pull && ./install.sh
```

To remove utter, its permissions, and everything it stored (models, settings, recent
dictations):

```sh
utter uninstall
```

It lists what goes and asks first. You do not need the cloned folder for it. The About page
of utter's window can do the same.

## Building and checking

```sh
brew bundle  # the developer tools: just, cargo-deny, cargo-about (and cmake)
just hooks   # once after cloning: check the formatting before every push
just check   # formatting, lints, tests, dependency licences, accuracy
```

GitHub runs all but the real-model tests and the accuracy run on every pull request. Those
two need the default model downloaded (`just check-mac`). Builds use at most three parallel
jobs, to stay comfortable on 8 GB.
See [docs/development.md](docs/development.md).

## Licence

Copyright (C) 2026 Ankit Kumar

utter is free software: you can redistribute it and/or modify it under the terms of the
[GNU Affero General Public License](LICENSE) as published by the Free Software Foundation,
either version 3 of the License, or (at your option) any later version. It is distributed
in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied
warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU Affero General
Public License for more details.
If you run a modified version of utter for others over a network, you must offer them its
source code.

utter is built from open-source libraries under their own licences:
[THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md) (generated by `just notices`) and
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) (data and models). Each speech model
comes from its maker under its own licence, which utter shows and asks you to accept
before downloading.

The LibriSpeech audio clips in `tests/golden/public/`, `crates/utter/assets/selftest/` and
`crates/utter/tests/audio/` are not under the AGPL: they are CC BY 4.0 (see
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)).
