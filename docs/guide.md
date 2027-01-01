# utter guide

Everything about using utter, in detail. The [README](../README.md) has the short
version; app authors want [integration.md](integration.md).

- [Installing, updating, removing](#installing-updating-removing)
- [The menu bar icon](#the-menu-bar-icon)
- [utter's window](#utters-window)
- [Dictation](#dictation)
- [Running utter](#running-utter)
- [Transcribing a file](#transcribing-a-file)
- [Settings](#settings)
- [Apps](#apps)
- [Kept recordings and the log](#kept-recordings-and-the-log)
- [When something is wrong](#when-something-is-wrong)
- [Models](#models)
- [Privacy and security](#privacy-and-security)

## Installing, updating, removing

```sh
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/ankitkumar746/utter/main/get.sh)"
```

[`get.sh`](../get.sh) downloads the newest release into `~/utter` (put `UTTER_SRC=<folder>`
before the command for another folder) and starts `install.sh` there. It changes nothing
else. You can also do it by hand:

```sh
git clone https://github.com/ankitkumar746/utter.git
cd utter
./install.sh
```

**What the installer does.** It says what will happen and asks before it starts. Then it:

1. checks the build tools. If Apple's command line tools or Homebrew are missing, it stops
   and says how to get them. If cmake or Rust is missing, it asks, then installs it with
   Homebrew;
2. makes utter's signing identity (below), and asks you to choose a password for it;
3. builds utter from the source in this folder. The first time takes several minutes. What
   the compiler says goes to `target/install-build.log`, and is shown only when the build
   fails;
4. signs utter. macOS opens a window that asks for the password you just chose. Then it puts
   `utter.app` in your Applications folder, and adds the `utter` command;
5. opens utter's window, which goes through the setup, and says which version is now
   installed. If you close the window early, open utter from your Applications folder to go on.
   Over SSH, or if the window does not open, it runs `utter setup` (below) instead.

If something stops it, solve what it says and run `./install.sh` again. What is already done
is skipped.

**When utter is already installed,** the installer says which version you have, and asks what
to do before it changes anything:

| Installed version | Choices |
|---|---|
| the same as in this folder | reinstall, uninstall or quit |
| the same number, but the folder has newer code | update, uninstall or quit |
| the same number, but the folder has older code | go back to the older code, uninstall or quit |
| the same number, but the folder has different code | install the folder's code instead, uninstall or quit |
| older | update, uninstall or quit |
| newer | reinstall (this goes back to the older version), uninstall or quit |

The version number changes only with a release. In between, the installer compares the code
itself (the git commit that utter was built from), so an update is never called "the same". In
a folder without git, such as a downloaded ZIP file, it can compare only the number.

If it finds a copy in each Applications folder, installing leaves only one. If it cannot remove
the other, it says so.

**Why there is a password.** macOS remembers the permissions you give an app by the app's
signature. So utter is signed on your Mac, with an identity made only for it. The identity
never leaves your Mac. It is kept in its own keychain
(`~/Library/Keychains/utter-signing.keychain-db`), locked with the password you choose, which
must have at least 8 characters. Each new version of utter asks for it once, so keep it. If
you forget it, delete the keychain with
`security delete-keychain ~/Library/Keychains/utter-signing.keychain-db` and run
`./install.sh` again. utter then has a new identity, so you have to allow it in macOS
again.

**Where things go.**

- The app is `/Applications/utter.app`. If you cannot write to that folder, it goes to
  `~/Applications`, and the installer says so.
- The `utter` command is a link to the app, so both are always the same version. It goes to
  the first of `/opt/homebrew/bin`, `~/.cargo/bin` and `~/.local/bin` that your terminal
  searches. If it searches none of them, the installer uses `~/.local/bin` and shows the one
  line to run so that `utter` is found. It never replaces another program called `utter`.
- Older versions put the app in `~/Applications`. An update moves it, and leaves one copy.

**What the setup does.** The window and `utter setup` in the Terminal take the same steps.
Setup makes `~/.utter` (private to you) and a client token for the `utter` command itself.
Then it goes through:

1. **Permissions**, one at a time: you switch utter on in System Settings for Input
   Monitoring, allow the microphone in macOS's window, and allow [pasting](#pasting) if you
   want it. Each one can be skipped, and setup checks that it worked. In the Terminal, press
   Return for each, or `s` to skip it; it asks at most three times.
2. **Speech model.** You pick one of four [models](#models); if you are not sure, keep the
   recommended one. Then setup shows that model's licences, and asks whether you accept them
   and want the download. A correct file already in `~/.utter/models` is used without
   downloading. In the Terminal, type the model's number, or press Return for the
   recommended one. If you chose a model before, it stays.
3. **Start.** utter starts now and at every login. macOS shows a one-time "Background
   Activity" notice for that. A utter that was already running is offered one restart.

Over SSH, setup asks nothing and tells you to run `utter setup` at the Mac.
`utter setup --yes` takes the recommended model and answers every step except the licence:
setup asks for that at a
terminal, and without one tells you to run `utter models download <model>`.

**Updating:** if you installed with the one-line command, run it again. If you cloned
utter yourself, in the folder you cloned, run `git pull && ./install.sh`, and choose
**Update**. It asks for the signing password, and restarts utter if it is running. If the update fails, the utter you
had stays.

**The check of the speech model:** utter tests a model on two built-in clips when it is new on
your Mac, and once after each update. This usually takes less than half a minute, longer while
the Mac is busy. Dictation waits for the test of a new model; after an update it does not: the
test stops when you press the key, and runs later. Going back to a model that was tested does
not test it again.

**Removing:** run `utter uninstall`. It lists what goes and asks once. Then it removes the
login service, the permissions you gave utter, the app, the `utter` command, and `~/.utter`
(models, tokens, settings and kept recordings), and the caches and preferences macOS keeps
for utter. Texts of recordings that you saved stay. Last, it asks whether to delete the signing keychain too. You do not need the
cloned folder.

- `utter uninstall --yes` asks nothing, and keeps the signing keychain.
- If you already moved the app to the Trash, run `scripts/uninstall.sh` in the cloned folder.
  It removes the rest, and still resets the permissions.
- If macOS does not reset the permissions, it shows how to remove them by hand.
- It does not remove the folder you cloned (about 0.6 GB once built) or the build tools from
  Homebrew.

## The menu bar icon

While utter runs, its icon sits in the menu bar. Click it for:

- a status line: `utter: ready`, `utter: loading model…`, `utter: busy with another app`,
  `utter: starting…`, `utter: stopping…`, or `utter: error — …` with a short reason
  (`utter status` and `utter doctor` give the details); `— sandbox OFF` is added while
  the worker sandbox is turned off;
- a dictation line: `Hold right ⌥ to dictate` (or your key and mode), `Listening…`, `Transcribing…`, or why
  the last dictation failed (until the next one);
- when a permission dictation needs is missing, or your last dictation went to an app
  utter may not paste into, a line that opens the right page of System Settings;
- **Copy last transcript**: copies your last dictation (greyed out until there is one);
- **Undo last dictation**: removes the words utter just typed; only there with [Quick actions](#quick-actions)
  on, and while it can work;
- **Trigger key** and **Hold or tap**: which key starts a dictation, and how; the same as
  `dictation_key` and `dictation_mode`;
- **Live words**: see your words while you speak ([below](#live-words)); the same as
  `dictation_live`;
- **Unload after**: how long the model stays in memory after you last used it
  (5, 10, 15, 30 minutes, 1 hour, or Never); the same as `idle_unload_minutes`;
- **Hide capsule in screen sharing** (ticked by default): keeps the capsule out of
  screenshots, recordings and screen sharing; unticked is the same as
  `indicator_in_screen_capture = true`. You still see it yourself either way. Some apps capture it even when hidden;
- **Open utter…**: opens [utter's window](#utters-window);
- **About utter**: opens the window on its About page: the version, updates and problems;
- **Quit utter**: stops utter, the same as `utter stop`, and closes its window. It starts
  again at your next login (if login start is on), with `utter start`, or by opening
  utter.app. **Quit** in the menu of utter's Dock icon does the same; closing the window (the
  red button) leaves utter running.

There is only ever one utter. Opening utter.app (from Finder, Launchpad or Spotlight) opens
utter's window, and starts utter if it is set up but not running. At login, and with `utter start`,
only the menu bar icon appears. Typing `utter daemon` does what `utter start` does. Only `utter daemon --headless` (for debugging) runs inside
the terminal, without the icon, and only when no other utter is running. The icon never
appears over SSH, or for a development home (`UTTER_HOME`).

## utter's window

**Open utter…** in the menu, opening utter.app, or `utter window`, opens a window with
utter's settings and state, your models, permissions and last dictations. It is a separate, short-lived part
of utter: dictation goes on without it, and closing it stops only a model download or a
[recording](#in-the-window) that it started. While it is open, utter has an icon in the Dock.

- **General** and **Dictation**: start at login, sounds, the capsule, the trigger key.
- **Recordings**: [turns a sound or video file into text](#in-the-window).
- **Model**: which model is used, and downloading one.
- **Privacy & History**: the permissions, and your last dictations.
- **About**: the version, **Check for Updates** (asks GitHub only when you click), **Run Check** for
  problems, and uninstalling, which removes the same as `utter uninstall`.
- **Advanced**: the rarely needed settings.

The first time, before utter was set up, the window goes through the setup instead: the same
steps as `utter setup` in the Terminal. Changes take effect within 2 seconds (another model
is tested first), and `config.toml` stays the only place where settings are kept.

## Dictation

Hold **Right Option** and speak; let go and utter types the text where your cursor is.

**The key**

- Choose the key in the menu under **Trigger key**, or with `utter config set
  dictation_key right_command`: `right_option` (the default), `right_command`, `fn` or
  `left_option`. Only the key you choose starts a dictation.
- A quick tap (under a quarter second) does nothing, and the key with another key in the
  first second (a shortcut such as ⌥←) is left to that shortcut. The microphone opens as
  soon as the key goes down, so the orange dot flashes for such a shortcut; that audio is
  dropped.
- With `fn`, macOS may also open the emoji picker or switch the keyboard language: set
  System Settings > Keyboard > "Press 🌐 key to" to "Do Nothing". A tap on fn always opens
  them otherwise, so the menu offers fn only for holding; with "Do Nothing" set you can
  still choose both by command.
- When you hold the key, utter records from the moment it goes down. A short sound (Tink)
  says it is listening; if the model is not loaded yet the sound waits for it, but nothing
  you say is lost. Pop when the recording ends; Basso when something went wrong, and the menu says what.
- A dictation can be up to 5 minutes long. New lines become spaces.
- If a password field takes focus while you hold the key, the recording ends there. While
  the field has focus utter does not paste: use Copy last transcript for the text.

**Tap instead of hold.** For long dictations choose **Hold or tap** > **Tap to start, tap
to stop** in the menu (`utter config set dictation_mode tap`). Tap the key, wait for the
Tink, speak, and tap it again to have the text typed.

- A tap is under half a second, with no other key or click. An accidental tap starts a
  recording: you hear the Tink and see the capsule; another tap ends it and types what was heard.
- You can type, click and use shortcuts while it records, also with the trigger key.
- If a password field takes focus, or the microphone is unplugged, the recording ends there.
  After a password field, use Copy last transcript for the text.
- The screen stays awake while it records, so your Mac does not lock itself mid-sentence. If
  you lock it yourself, the recording is dropped.
- It stops by itself after 5 minutes and types what you said.

<a id="live-words"></a>
**Live words.** Choose **Live words** in the menu, or `utter config set dictation_live
preview`, to see your words in the capsule while you speak:

| Choice | In the capsule | Typed at the end |
|---|---|---|
| `off` (the default) | bars only | the accurate text |
| `preview` | your words as you speak | the accurate text: utter goes over the whole recording again when you stop, as with `off` |
| `paste` | your words as you speak | those live words: there almost at once, however long you spoke, but with more mistakes |

- Not every [model](#models) can do this. With one that cannot, you see the bars, and your
  dictation works as with `off`.
- In utter's own test of the recommended model (public recordings), 1.8% of live words came out wrong,
  against 1.1% for the accurate text: about 60% more mistakes. Your own speech may do better or worse. The menu says so before it turns
  `paste` on, until you tick "Don't show this again".
- The first words come after about two seconds, later if the model is still loading.
- With `paste`, if the live words fail or fall behind, utter types the accurate text.
- If they stop early, the capsule goes back to bars and the recording carries on. After two
  crashes in a row they rest for 10 minutes; dictation itself is not affected.
- `preview` needs the capsule (`dictation_indicator`). Live words need a model that can
  transcribe live; utter's own models can.
- Other apps that use utter wait until your dictation is over, as the engine is busy for
  all of it. It also uses more battery than `off`.
- The words are only shown: they are not logged, and only the text that is typed is kept in
  your history.

<a id="quick-actions"></a>
**Quick actions (beta).** For a dictation that went wrong: the Control key throws it away, or undoes
it. This is new and still being tested, so it is off until you turn it on, in the window
(Dictation > Quick actions) or with `utter config set dictation_control_undoes true`.

| To | When you hold the key to speak | When you tap to start and stop |
|---|---|---|
| throw away what you are saying | hold Control while you let go of the dictation key | hold Control while you tap the key to stop |
| undo the words just typed | hold Control and quickly tap the dictation key | the same |

- You can press Control at any time while you speak; the capsule then says "Throw away". Changed
  your mind? Let go of Control first, and your words are typed as usual (0.3 seconds of slack).
- What you throw away while speaking is written down nowhere: no text, no history.
- Undo: if utter is still writing the text, it is never typed. If it is typed already,
  utter presses ⌘Z, which each app understands in its own way. It does so once, up to a minute
  later, in the same app, and only if you pressed no key and did not click since (one key in the
  0.1 seconds after the words appear cannot be told from utter's own). Otherwise the capsule says
  why not. The words stay in your history.
- utter never presses ⌘Z in a terminal app or in Finder: it does not take text back there. It
  cannot tell a terminal inside another app, such as an editor.
- If your words never appeared, do not use undo: ⌘Z would undo the last thing you did
  yourself in that app.
- Control pressed together with another key or a click was meant for something else: your words
  are typed as usual.
- While this is on, Control no longer cancels a dictation in the first second. Shortcuts
  with an ordinary key (⌃⌥←) still do.
- VoiceOver uses Control and Option together: leave this off if you use it with an Option key
  as your dictation key.

**Typing the text**

- utter puts the text on the clipboard, presses ⌘V, and puts your clipboard back half a
  second later (only if nothing else was copied in between). The text is marked so
  clipboard managers skip it, and stays on this Mac (no Universal Clipboard).
- If your clipboard held a password from a password manager, utter empties it instead of
  putting the password back.
- ⌘V uses the key that types "v" in your keyboard layout (and ⌘Z the one that types "z").
- If utter cannot type the text, it says `Not pasted: use Copy last transcript`.

**When nothing is typed**

- In a password field nothing is recorded: Basso, and the menu says so.
- Locking the screen, sleep or switching user while recording throws that dictation away
  silently; nothing is typed afterwards.

**The capsule.** A small capsule at the bottom of the screen (above the Dock, on the
display with the mouse pointer) shows what is happening: grey moving bars while the
model loads, bars that follow your voice while listening, pulsing dots while
transcribing. When something goes wrong, it says what for 2 seconds
(`indicator_message_seconds`) with a red logo. It never takes the keyboard or clicks,
does not move while shown (it grows for live words), and is gone (nothing running) between dictations. With Reduce
motion on (System Settings → Accessibility → Display) it stands still and says
`loading…` in words. utter asks macOS to leave it out of screenshots, recordings and
screen sharing unless `indicator_in_screen_capture` is on; some recording apps capture
it anyway. It shows what you said only with [live words](#live-words) on; otherwise only
utter's own fixed words.

**Permissions.** Dictation needs three (`utter setup` gets them; skipped ones are asked
by macOS at first use, or switched on in System Settings):

| Permission | Why | Without it |
|---|---|---|
| Input Monitoring | to notice the trigger key (utter asks macOS for modifier keys only; for other keys and clicks it reads just how many there were, never which) | no dictation; the menu offers to open Settings |
| Microphone | to record while you dictate | no dictation |
| [Pasting](#pasting) (optional on macOS 27.3 and later) | to press ⌘V (and ⌘Z, only with [Quick actions](#quick-actions) on) | utter copies your words and says "Copied: press ⌘V to paste" |

When utter's window sends you to System Settings for Input Monitoring or pasting, a small box
stands beside System Settings and says what to click. It only shows text. Once it is allowed, the
steps stay with a tick below them, so you can add more apps. To follow System Settings, utter
asks macOS a few times a second where the windows on screen are and which app is in front, until
you click Done or Close, or System Settings or utter's window is closed. Once it is allowed, it
also ends when you have been away from System Settings for a minute.
It uses the place of System Settings and forgets the rest; it does not ask for the titles or
contents of windows.

### Pasting

To put your words where your cursor is, utter presses ⌘V, once per dictation. macOS must
allow that. Only if you turn on [Quick actions](#quick-actions) does it also press ⌘Z,
and only when you ask it to take your words back.

**macOS 27.3 and later:** you choose the apps utter may paste into. macOS shows no window
for this, so `utter setup` opens the page:

1. System Settings > Privacy & Security > System & App Protection Override.
2. Click +, and pick utter under Recently Requested. If it is not there, click Choose
   App… and pick utter in Applications.
3. Click **Choose Apps**. You do not need Override System Protections.
4. Add the apps you dictate into, and set each one to **Always**. With Ask First,
   utter cannot paste there: it only copies your words.

Still not pasting? Quit System Settings, remove utter from the list, and add it again.

In utter's own window, such as the box where you try it, no permission is needed: utter asks the
window to paste, and presses no key. If the cursor is in no text there, the Mac beeps. Either way
the words stay on the clipboard, so you can press ⌘V.

In an app you did not choose, utter copies your words instead, and a small window asks
whether to let utter paste there too. It never takes the keyboard, so you can press ⌘V at
once. After **Not Now** it asks once more, on your third dictation there after that, and
then never again; tick **Don't ask again** to stop it right away. *Let utter paste in …* in
the menu opens the same Settings page. Left alone, the window closes after 5 minutes. If you chose no app at all, there is only the menu
line.

If utter could paste in an app and no longer can, the same window comes back and says so, at
most twice for each app. The usual reason is that the app is in the list but set to Ask First:
set it to **Always**.

To know when to ask, utter keeps a list in `~/.utter/state/paste-offers.json`: the app's ID,
whether pasting worked there, how often it asked, and your answer, never any text.

A change in System Settings works at once, without a restart. One case it cannot see: with a floating window such as Spotlight open over an app
you chose, macOS can drop the paste without telling utter. *Copy last transcript* in the
menu gets your words back. If you allowed utter before updating to 27.3, nothing changes for you.

**Older macOS:** switch utter on under Privacy & Security > Accessibility. That lets an app
press keys and click for you in every app; utter presses only the keys named above.

After allowing Input Monitoring (or, before macOS 27.3, Accessibility), run `utter restart`: macOS tells a
running app about these two only when it starts again.

**Settings:** `dictation` (on), `dictation_key` (`right_option`), `dictation_mode`
(`hold`), `dictation_live` (`off`), `dictation_control_undoes` (off),
`sounds` (on), `dictation_output` (`type`; `clipboard` to
only copy the text; `type_and_copy` to type it and leave it on the clipboard),
`dictation_indicator` (on: the capsule), `indicator_in_screen_capture` (off),
`indicator_message_seconds` (2). Dictation needs the menu bar icon: without it
(`--headless`, after a menu crash) it is off.

## Running utter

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

Every command has `--help`, and fails with a message saying what to do next. Commands
that print data take `--json`.

`utter status` opens with two lines, coloured in a terminal (`NO_COLOR=1` turns colour
off; `--json` is never coloured and adds `running` and `start_at_login`):

```
utter      ● running (pid 85807)      green; starting…/stopping… yellow; error red
at login   ● enabled                  green; disabled grey
```

When utter is not running, `utter status` says how to start it and exits with 1.
`utter service status` is another name for `utter status`.

utter runs under launchd (macOS's service manager): `stop` and `restart` let a
transcription in progress finish for up to 15 seconds. The app whose transcription
`cancel` stops gets an error saying it was stopped from the command line; the model loads
again on the next request.

## Transcribing a file

```sh
utter transcribe talk.m4a                 # prints the text
utter transcribe talk.m4a -o notes.txt    # saves it in a new file
utter transcribe talk.m4a --json          # the full reply
```

utter reads M4A, MP3, FLAC, OGG, Opus, WAV and AIFF files, and the sound of MP4 and MOV videos,
of any length. It also reads WebM and MKV files whose sound is Opus, as browsers record it; not
those with other sound (Vorbis, AAC) or with more than two channels, and not WMA. Of several Opus
tracks it reads the first. A stereo recording is mixed to one channel, so a
voice on one side only is heard too.

The file is read a piece at a time, up to 30 seconds each, cut where it is quiet. Nothing is
written to disk but the text. The text appears as utter writes it. You can dictate meanwhile: your dictation goes in between two pieces, and so do requests from other
apps. 17 minutes of sound take about 50 seconds on a MacBook with an A18 Pro chip.

Ctrl-C stops after the piece utter is working on, a few seconds at most once the model is
loaded; a second Ctrl-C stops at once. If the work stops on the way, for this or another reason,
the text so far is kept, and utter says how far it came (with `--json`, `incomplete` is `true` and
`message` says why). A damaged file, or one that was not downloaded to its end, gives the text up
to there. utter notices most damage, not all of it: a few seconds lost in the middle of a file can
go unnoticed.

`-o` never overwrites a file that has something in it.

`--lang` and `--no-trim` change one request. utter never keeps recordings sent by
`utter transcribe` or other apps (`--no-keep` is still accepted and changes nothing).

When utter hears speech but gets no text for it, a line after the text says where:
`No text for 0:41–0:46, although there is speech.` If the speech model stopped early, it says
`Text may be missing at 0:00–0:30.` The line is not part of the text: it stays in the Terminal
when you save the text with `> notes.txt`. Words lost in the middle of a passage that has text
are not noticed.

### In the window

The **Recordings** page of utter's window does the same without the Terminal. Drop a file on the
window or click **Choose…**, then **Start**. The text appears on the page while utter works.

- **Stop** ends after the piece utter is working on; **Resume** goes on from there. **Cancel**
  gives up: nothing is saved, and the text so far stays on the page to copy.
- **When done** says what happens with the finished text: save it to a file (as set at first), copy
  it to the clipboard, or both.
- A saved text gets the recording's name (`meeting.m4a` becomes `meeting.txt`) in the folder
  **Documents/utter**, or another one that you choose. An existing file is never overwritten: the
  new one gets a number. If you let iCloud keep your Documents folder (System Settings, your name,
  iCloud, iCloud Drive), these texts go to iCloud like everything in it: choose another folder if
  you do not want that.
- The page takes one file at a time. Closing the window ends the work; utter asks first if a text
  would be lost. After **Cancel** it does not ask: copy the text first if you want it.
- The Mac does not go to sleep by itself while a recording is worked on.

The time it takes is a rough guess. utter keeps neither the recording nor its text in its own
folder or in its history.

## Settings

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
| `idle_unload_minutes` | 5 | Minutes without use before the model is unloaded if you are away from the Mac; 0 = never (keeps about 1 GB in use) |
| `idle_unload_active_percent` | 150 | While you are at the Mac (a key or pointer used in the last 2 minutes, screen unlocked), the model stays loaded this much longer: 150 = 1.5 × `idle_unload_minutes`. 100 to 400; 100 = no extra time |
| `keep_recordings` | 3 | Recent dictations kept, with their text (0 to 10) |
| `trim_silence` | true | Cut silence before transcribing |
| `use_hints` | false | Pass apps' vocabulary hints to the model |
| `dictation` | true | Dictation with the trigger key |
| `dictation_key` | right_option | The trigger key: `right_option`, `right_command`, `fn` or `left_option` |
| `dictation_mode` | hold | `hold`: hold the key while speaking; `tap`: tap to start, tap again to stop |
| `dictation_live` | off | Words shown while you speak: `off`, `preview` (the accurate text is typed) or `paste` (the live words are typed: faster, more mistakes) |
| `dictation_control_undoes` | false | Beta. Hold Control while you let go of the dictation key: nothing is typed. Hold Control and quickly tap the key: the last dictation is undone |
| `sounds` | true | Sounds when dictation starts, stops and fails |
| `dictation_output` | type | `type` types the text (your clipboard is put back); `clipboard` only copies it; `type_and_copy` types it and leaves it on the clipboard as a normal copy (replacing what was there) |
| `dictation_indicator` | true | The capsule at the bottom of the screen while you dictate |
| `indicator_in_screen_capture` | false | Let screenshots, recordings and screen sharing show the capsule |
| `indicator_message_seconds` | 2 | Seconds the capsule shows a problem (1 to 30) |
| `notifications` | true | A macOS notification when utter has a problem |
| `log_level` | info | Lowest level written to the log |
| `log_max_files`, `log_max_size_mb` | 5, 5 | Log files kept, and the size of each |
| `memory_target_mb`, `memory_limit_mb` | 600, 1300 | MB on top of the model's size: the speech worker's normal ceiling (above it, one log line), and the limit above which it is ended. Both count its graphics memory |
| `max_connections` | 3 | Connections that may wait to send their request at once |
| `max_queued` | 10 | App requests that may wait for their turn at once (1 to 10) |
| `recordings_save` | file | What the window's Recordings page does with a finished text: `file` saves it, `clipboard` copies it, `both` does both |
| `recordings_folder` | ~/Documents/utter | The folder those texts are saved in |
| `worker_sandbox` | true | Run the speech worker in its sandbox (see [Privacy and security](#privacy-and-security)); keep it on |

The model is chosen with `utter models use`, not `config set`.

**When the model is unloaded.** If you are away from the Mac (no key or pointer use for
2 minutes, or the screen is locked), the model is unloaded `idle_unload_minutes` after
utter was last used. If you are at the Mac then, it stays loaded longer, once: up to
`idle_unload_active_percent` of that time (150 % = 1.5 ×, so 7.5 minutes by default).
utter reads only how many seconds ago a key or the pointer was used, never which key or
where. When macOS is critically short of memory, the model is unloaded at once.
If the speech worker itself runs away (its own memory plus its graphics memory more than
`memory_limit_mb` above the model's size), it is ended, and utter starts a new one after a
short pause.
The count appears to pause while the Mac sleeps, so the model may still be loaded when you
wake it. `utter status` shows when the next unload is due (the later time, once it has been put off).

## Apps

Each app that uses utter has its own token (see [integration.md](integration.md)).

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

## Kept recordings and the log

```sh
utter history list     # your last few dictations, with their text
utter history clear    # delete them (asks first; --yes to skip the question)
utter log              # the last 20 log lines; --tail N for more, -f to follow
```

The log has no audio and no text from recordings.

## When something is wrong

```sh
utter doctor            # checks folders, settings, the model file's checksum, the service, dictation's permissions and memory
utter doctor --fix      # also removes leftover temporary token files
utter doctor --engine   # also loads the model here and transcribes a built-in clip
```

Each problem comes with the command that fixes it. `--engine` shows the speech engine's
own messages; it refuses while utter has its model loaded (two at once may not fit in
8 GB): `utter cancel` unloads it first.

Dictation in particular:

- **The trigger key does nothing** (utter's icon shows a warning): Input Monitoring is off, or was switched on after utter
  started. Switch utter on under System Settings > Privacy & Security > Input
  Monitoring, then `utter restart`.
- **"Copied: press ⌘V to paste":** utter may not paste into that app. Click *Let utter
  paste in …* in utter's menu, then follow [Pasting](#pasting).
- **"Not dictating into a password field" everywhere:** another app has turned on
  secure keyboard input, for example Terminal's Secure Keyboard Entry (Terminal menu);
  turn it off there.
- **Mic messages** (the menu adds the mic's name):
  - *Another app is using the mic*: an app has it to itself (some call and recording apps); quit it or switch its mic.
  - *The mic took too long to start*: usually Bluetooth; try again, or pick another input in System Settings > Sound.
  - *No sound came from the mic* or *The mic was disconnected*: check it is plugged in, or that the AirPods are in range.
  - *The mic is silent: muted?*: the mic sends pure silence; check its mute switch and the input volume in System Settings > Sound.
  - *The mic changed while recording*: macOS switched the input (for example AirPods connected); dictate again.
  - *Heard but no speech detected*: the mic works, but no words were found; speak closer or louder.
- `utter status` shows `dictation  on — Microphone ✓ · Input Monitoring ✓ ·
  pasting ✓` when all three are allowed.

**Notifications.** When utter has a problem (a broken settings file, a model that fails
to load, a worker that keeps crashing), macOS shows a notification, at most once per
problem every 10 minutes (none for "no model chosen"). macOS shows these as coming from
Script Editor, and clicking one opens an empty Script Editor window: close it and run
`utter status`. `utter config set notifications false` turns them off.

## Models

utter does not ship a speech model; you download one with utter, which also gets the
small silence detector used to trim quiet parts of a recording.

```sh
utter models list                 # every model utter knows: size, memory, licence, status
utter models download <model>     # download and check a model (asks you to accept its licence once)
utter models use <model>          # make a downloaded model the active one
utter models remove <model>       # delete a model you no longer use (not the active one)
```

| Model | Download | Memory while loaded | Words wrong on the test clips | Live words, word hints |
|---|---|---|---|---|
| **Parakeet Unified** (recommended)<br>`parakeet-unified-en-0.6b-Q8_0` | 731 MB | about 1 GB | 1.3% | yes |
| **Parakeet Unified, small**<br>`parakeet-unified-en-0.6b-Q4_K_M` | 477 MB | about 720 MB | 1.3% | yes |
| **Cohere Transcribe 2 Nano**<br>`cohere-transcribe-2.0-nano-Q8_0` | 528 MB | about 800 MB | 1.4% | no |
| **Granite Speech 5**<br>`granite-speech-5.0-470m-turboctc-Q8_0` | 506 MB | about 800 MB | 3.5% | no |
| **TinyASR**<br>`tinyasr-en-ru-uk` | 33 MB | about 400 MB | 4.1% | yes |

- utter uses all of them for English, also those that know more languages. Only an app that
  asks for another language gets it, if the model knows it; utter is not tested with those.
- Cohere Transcribe 2 Nano sets commas and full stops best. Granite Speech 5 writes none.
- TinyASR runs on the processor, not the graphics processor. It is the one for a Mac with
  little memory to spare. Of an app's word hints it uses the first 64, and none for live words.
- The test clips are short, clear public recordings (1,159 words); your own voice may do
  better or worse.

You can keep several models downloaded; one is active at a time. Switching waits for a
transcription in progress, then unloads the old model; the next request loads the new
one. Memory includes the part the graphics processor holds, which macOS counts as system
("wired") memory rather than under the utter process. While it transcribes, the graphics
processor needs about 4 MB more per second of speech, for at most 30 seconds at a time:
longer recordings are transcribed in pieces, cut where you pause, so even a 5-minute
dictation needs only about 150 MB more.

Each model comes from its maker under its own licence; utter shows the licence's name and
link and asks once per model. `--yes` accepts without asking, for scripts.

**Checked downloads.** Downloads are checked against the size and SHA-256 checksum built
into utter, from a pinned upstream version, over https only. utter loads only files it
has checked this way: a file placed by hand, or changed after the check, is refused until
`utter models download <model>` checks it again (a file that is already correct is
recorded without downloading anything). Downloads go through the proxy set in
`https_proxy` (or `HTTPS_PROXY`, `ALL_PROXY`) if your shell has one; the checksum check
is the same.

## Privacy and security

- Recordings and text stay on your Mac, except for texts you save in a folder that iCloud or
  another service copies. utter connects to the internet only when you ask:
  to download a model, or to look for a new version (one request to GitHub that says
  nothing about you or your Mac beyond what any web request does).
- Text that utter puts on the clipboard stays on this Mac: Universal Clipboard does not
  offer it to your iPhone, iPad or other Macs. When utter puts your own clipboard
  back after typing, that copy stays on this Mac, too.
- Only your macOS user account can reach utter's socket, and each app needs its own
  token (`utter clients`), which you can revoke.
- The microphone is open only while you hold the trigger key or, in tap mode, between your
  two taps (the orange dot shows it).
- Any program running as you can ask utter whether it is busy, without a token. With live
  words on, that is true from when you start speaking; it never shows what you say.
- utter never sees which keys you type. macOS tells it about modifier keys only; to tell a
  shortcut from a dictation, utter reads macOS's counts of key presses and clicks, numbers
  that say nothing about which keys or where. Modifier keys sent by other programs are ignored.
- Your clipboard is saved in memory for half a second while utter types, then put back;
  a password manager's concealed password is never saved or put back.
- utter keeps your last 3 dictations and their text in `~/.utter/history/` so you can
  look back (`utter config set keep_recordings 0` keeps none). Recordings sent by other
  apps are never kept. The log has times and lengths, never audio or text.
- **The speech worker is sandboxed.** The part that runs the model and decodes what apps send can
  read only the model files and the few system values it needs (CPU, memory and OS
  version: not the computer's name or hardware ID), and write only its own GPU cache
  (`<user cache>/local.utter.worker`). It is refused the network, your files (tokens,
  kept recordings, settings), the microphone, the keyboard, the clipboard and starting
  other programs. `utter doctor` checks this every time, and utter checks it before it
  first starts the worker. If a macOS update ever breaks the sandbox, utter stops
  transcribing and says so; `utter doctor` explains, and only when the check could not
  run does it offer `utter config set worker_sandbox false`, at the cost of that
  protection (`utter status` and `utter doctor` show it while it is off). After a worker
  crash its cache folder is emptied, so nothing it wrote is reused. A sound or video file that you
  choose yourself (`utter transcribe`, the Recordings page) is read outside that sandbox, mostly by
  macOS's own reader.

**What it cannot protect against:** other software already running as your user (it can
read the token files and kept recordings), and the administrator (root). One speech worker serves
every app and your own dictation in turn: an app able to break into the speech engine with
crafted audio would stay inside the sandbox (no network, no files), but could affect later
transcriptions until the worker restarts. Give tokens only to apps you trust. Time Machine
and other backups copy `~/.utter` like any folder, tokens and kept recordings included,
and the golden recordings in `~/Library/Application Support/utter/golden/` if you made
any (see [development.md](development.md)). A crash report from macOS can hold file
paths and a few raw values from memory, not recordings.
