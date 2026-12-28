# Using utter from your app

utter is a local speech-to-text service for the Mac. Your app sends it a WAV recording
over a unix socket and gets text back. Nothing leaves the machine.

This guide covers API v1. The contract it describes is stable: utter may add new
optional fields and options, but never removes or renames one, or changes what one
means, without a new version (`/v2`). The same API in machine-readable form, for tools
and code generators, is [`openapi.json`](openapi.json) (OpenAPI 3.1).

## Checklist for your app

What every app **must** do (or it will break) and **should** do (or it will behave
worse than it could). Each line links to the section that explains it.

**Must**

1. Connect over the unix socket `~/.utter/utter.sock`, as the same macOS user; there is
   no TCP port, and sandboxed apps cannot reach it. ([Connecting](#connecting))
2. Read your token from `~/.utter/clients/<name>.token`, trim whitespace, and send
   `Authorization: Bearer <token>` on every request but health. ([Connecting](#connecting))
3. On 401, read the token file again once (it may have been rotated); if it still fails,
   ask the user to run `utter clients add <name>`. ([Errors](#errors))
4. Send WAV, 16-bit PCM, 16 kHz, mono, at most 5 minutes and 10 MB, as the `audio` part of
   a `multipart/form-data` body. ([Transcribing](#transcribing))
5. Set your read timeout to **your wait limit plus 4 minutes** (for example 4 min 10 s
   with the default 10 s wait). ([Waiting your turn](#waiting-your-turn))
6. **Never resend the same audio automatically** after 500 or 504, or after the
   connection closed with no reply once your upload was sent. ([Errors](#errors))
7. Ignore JSON fields you don't know, and treat an error code you don't know by its HTTP
   status. ([Errors](#errors))

**Should**

1. Show utter as offline only after two failed health checks in a row, checking about
   every 5 seconds while your indicator is visible. ([Checking whether utter is
   available](#checking-whether-utter-is-available))
2. After 429, wait `Retry-After` seconds before trying again; give up after about 2
   minutes and tell the user utter is busy. ([Waiting your turn](#waiting-your-turn))
3. Send `wait_ms: 0` only when your user would rather see "busy" at once than wait (and
   then don't also call `POST /v1/warm`). ([Waiting your turn](#waiting-your-turn))
4. Call `POST /v1/warm` when the user starts recording, so the model is loaded by the
   time the audio arrives. ([Loading ahead](#loading-ahead-post-v1warm))
5. Send `Content-Length` (and ideally `Expect: 100-continue`), so a refusal reaches you
   before you upload. ([Early errors](#early-errors-and-large-uploads))
6. Let the user cancel a long transcription: closing the connection cancels it.
   ([Transcribing](#transcribing))
7. Show `detail` from health when utter is in `error`; don't parse it.

## Connecting

- **Socket:** `~/.utter/utter.sock` (or `$UTTER_HOME/utter.sock`). Plain HTTP/1.1 over a
  unix domain socket. There is no TCP port. macOS limits a socket path to 103 bytes, so a
  very long `UTTER_HOME` cannot be used.
- **Who can connect:** only processes running as the same macOS user as utter. Other
  users' connections are closed without a reply.
- **Token:** every request except health needs `Authorization: Bearer <token>`. Each app
  has its own token, in `~/.utter/clients/<name>.token` (or
  `$UTTER_HOME/clients/<name>.token`). Your app reads its token from that file, removes
  any whitespace around it (a file made by hand may end in a newline), and sends the 64
  hex characters.

The user creates your app's token with:

```sh
utter clients add myapp
```

The name is 1 to 32 characters of `a-z`, `0-9` and `-`, not starting with `-`. utter
picks up new, rotated and revoked tokens within about 2 seconds (`utter clients add`,
`rotate` and `revoke` wait until it has). `utter clients rotate myapp` replaces the token,
so read the file again when you get 401. A token file made by hand works too: 64 hex
characters, owned by the user, mode 0600, for example
`(umask 077; openssl rand -hex 32 > ~/.utter/clients/myapp.token)`. Deleting the file
revokes the token.

If the token file does not exist, utter is not set up for your app yet: tell the user to
run `utter clients add <your app's name>` (or `utter setup`, which makes the `cli` token
for the `utter` command itself).

The token identifies your app and lets the user revoke it. It does not protect against
other software already running as the same user, since that software could read the file
too.

**Sandboxed apps** (Mac App Store, App Sandbox) cannot reach `~/.utter` at all: neither
the socket nor the token file. utter works with apps that are not sandboxed.

## Checking whether utter is available

```sh
curl --unix-socket ~/.utter/utter.sock http://utter/v1/health
```

```json
{"api": ["v1"], "version": "1.2.0", "build": "3f2c1ab9e0d4", "state": "ready",
 "models": [{"id": "parakeet-unified-en-0.6b-Q8_0", "loaded": true,
             "languages": ["en"], "hints": false}],
 "busy": false, "queued": 0,
 "limits": {"max_audio_ms": 300000, "max_bytes": 10485760}}
```

- No token is needed, so your app can show utter's status before it is set up.
- Health always answers within 100 ms, even while a model loads or a job runs. Use it
  for an online/offline indicator.
- `state` is one of `starting`, `loading`, `ready`, `error`. Treat anything other than
  `ready`, or `"v1"` missing from `api`, as offline: don't send work. How you word it
  for the user is up to you; for example `starting` and `loading` as "getting ready" (a
  first start or a model test takes about half a minute) and `error` with its `detail`.
- A **failed check** is when the socket file is missing, the connection is
  refused or closed without an answer, no answer came within 1 second, or the answer was
  not a 200 with JSON. Show utter as offline for that reason only after **two
  failed checks in a row**, so a restart (`utter restart` takes a few seconds) does not
  flicker. Checking every 5 seconds while your app's utter indicator is visible is
  plenty; health costs utter almost nothing.
- In `error`, health also has `detail`: a short sentence for a person ("no model
  chosen; see `utter models list`, then ..."). Show it; don't parse it.
- `busy: true` means a job is running; `queued` is how many requests are waiting for
  their turn. A request sent now waits in line rather than failing (see
  [Waiting your turn](#waiting-your-turn)).
- `loaded: false` is normal: utter unloads the model after a few idle minutes (5 by
  default) and loads it again on the next request, which then takes up to a second
  longer. To hide that, call `POST /v1/warm` when the user starts recording.
- `languages` and `hints` appear once the model has been loaded: the languages it knows,
  and whether your `hints` will be used (only when the model supports them and the user
  has turned them on).
- `version` is utter's version (`x.y.z`); `build` identifies the exact build. Show them; don't parse `build`.
- The host part of the URL (`utter` above) is ignored.

## Transcribing

```sh
curl --unix-socket ~/.utter/utter.sock \
  -H @<(printf 'Authorization: Bearer %s\n' "$(cat ~/.utter/clients/myapp.token)") \
  -F audio=@clip.wav \
  -F 'options={"lang": "en", "hints": ["htmx", "Kubernetes"]};type=application/json' \
  http://utter/v1/transcribe
```

(The header is read from a file so the token does not appear in the process list.)

Without curl, this is the whole request on the socket. Send a `Content-Length` (a
chunked body is accepted too, but then an early refusal cannot wait for your upload):

```text
POST /v1/transcribe HTTP/1.1
Host: utter
Authorization: Bearer 3f9c...(64 hex characters)
Content-Type: multipart/form-data; boundary=XyZ
Content-Length: 213470

--XyZ
Content-Disposition: form-data; name="audio"; filename="clip.wav"
Content-Type: audio/wav

<the WAV file's bytes>
--XyZ
Content-Disposition: form-data; name="options"
Content-Type: application/json

{"lang": "en"}
--XyZ--
```

Lines end in `\r\n`. utter answers with a `Content-Length` and closes the connection.

**Timeouts on your side.** A transcription answers in about a tenth of the recording's
length on an Apple-silicon Mac, plus up to a second (or a few) if the model has to load,
plus any time spent waiting for its turn. utter limits jobs itself and answers 504 when
one runs too long (`GET /v1/status` shows the limit for a 1-minute clip), so give your
read a generous timeout: **your wait limit plus 4 minutes** (a model load may take up to
a minute, and a 5-minute clip's limit on a slow Mac up to about 3), and let the user
cancel instead.

The body is `multipart/form-data` with:

- part **`audio`** (required): WAV, PCM signed 16-bit little-endian, 16 kHz, mono. At
  most 5 minutes and 10 MB (10,485,760 bytes) for the audio part itself; the whole body
  may be up to 256 KiB more, for the options and multipart framing. Read the limits from
  health's `limits` (`max_audio_ms`, `max_bytes`) rather than hard-coding them.
- part **`options`** (optional): JSON, at most 64 KiB.
  - `lang`: a language code such as `"en"` or `"pt-BR"`. Leave it out to let the model
    decide.
  - `hints`: up to 200 words or phrases of up to 64 characters each, used as vocabulary
    hints when the model supports them and the user has turned hints on (`use_hints`;
    off by default). `hints_used` in the reply says whether they were.
  - `trim_silence`: `true` or `false` to override the user's setting for this request.
    Trimming cuts silence at the start and end and shortens long pauses (over half a
    second) inside the recording; the words are not changed.
  - `keep` (default `true`): accepted and has no effect. utter keeps only the user's own
    dictations in its history, never a recording sent by an app, so `keep` only ever
    said a recording *may* be kept.
  - `wait_ms`: the longest this request waits for its turn, in milliseconds (a whole
    number, 0 or more). Never longer than the limit the user set for your app. `0` means
    "don't wait": 429 at once if another job is running or the model is being loaded
    for someone else (including your own `POST /v1/warm`). Leave it out to wait up to
    your app's limit.
  - `correct` (default `false`): `true` applies the user's own word list to `text` ("cube
    control" becomes `kubectl`). Ask for it when the text is for the user to read, not when
    your app matches it against fixed phrases: the list can change any word.
  - Unknown options are ignored.

Other parts are ignored. Sending `audio` or `options` twice is an error.

A success is 200:

```json
{"id": "01M8MYTE34SA05AQSX5CVGARA5", "raw": "the text", "text": "the text",
 "model": "parakeet-unified-en-0.6b-Q8_0", "lang": "en", "ms": 812,
 "audio_ms": 14230, "hints_used": false,
 "trimmed": true, "speech_ms": 11040, "incomplete": false,
 "gaps": [{"start_ms": 6200, "end_ms": 9100}]}
```

- `id`: unique and opaque; it names this transcription in utter's log.
- `text`: the text to use. `raw` is the engine's own output. They differ only when you sent
  `"correct": true` and something on the user's word list was in the text. No request returns
  the list itself, but an app can find out what is on it by sending speech and comparing the
  two.
- `ms`: wall time from utter having your whole upload to the text being ready: the time
  waiting for its turn, any model load, and the transcription, as one number.
- `hints_used`: whether the hints were applied.
- `trimmed`: whether silence was trimmed. `false` when trimming was off, or when it was
  asked for but utter's silence detector is not installed; the recording is then
  transcribed whole.
- `speech_ms`: how much audio was left after trimming (`null` when not trimmed). `0`
  means utter found no speech, and `text` is empty.
- `incomplete`: `true` when the engine stopped early (for example it found itself
  repeating). `text` is what it had so far; you may want to tell the user.
- `gaps`: where text may be missing, in ms from the start of the recording and in order;
  `[]` when nothing seems to be missing. A stretch is listed when there is speech in it but
  the engine wrote nothing (needs the silence detector), or when the engine stopped early
  somewhere in it (`incomplete` is then `true`, and there may be some text). A stretch under
  1 second is not listed, unless the engine stopped early in it. Stretches less than 1 second
  apart are listed as one. It is a hint, not a promise: other sounds can pass for speech, and
  words lost inside a passage that otherwise has text are not noticed, even several seconds
  of them.

Silence and noise give empty or near-empty text, not an error.

**One job at a time**, across all apps and the user's own dictation. A request that
arrives while another job runs waits for its turn; see
[Waiting your turn](#waiting-your-turn).

If the connection closes **after your whole upload was sent** and no reply came, treat it
like a 500: something went wrong inside utter, and the same audio should not be sent
again automatically.

**Closing the connection cancels the job.** utter notices and frees itself for the next
request. Closing only your sending side (a "half-close", `shutdown(SHUT_WR)`) counts as
closing: the job is cancelled and no reply is sent.

## Waiting your turn

utter runs one transcription at a time on the Mac, for every app and for the user's own
push-to-talk dictation. A request that arrives while another job runs **waits in line**,
after its upload has been read, then runs:

```text
job running (any app, or the user dictating)  ───────────► done
your request   ──upload──► waits (≤ your limit) ──────────► runs ──► 200
another app    ──upload──► waits 10 s, still not its turn ─────────► 429 busy, Retry-After
```

- **How long:** up to your app's wait limit, which the user sets
  (`utter clients set <name> --wait <seconds>`, 0 to 120; **10 s** unless set). A request
  may ask for less with the `wait_ms` option, never more. `GET /v1/status` tells you your
  limit (`wait_ms`), so you don't have to hard-code it.
- **Who goes first:** the user's dictation goes ahead of apps (the user is watching the
  screen). Apps go in the order they arrived. A running job is never interrupted.
- **Everything counts** toward the wait, including waiting behind a model load another
  request started. A load your own request starts (utter idle, model unloaded) is part
  of its job, not its wait.
- **When the wait runs out:** 429 `busy` with `Retry-After`: the seconds until the jobs
  still ahead of you are expected to finish. Wait that long, then try again; give up after
  about 2 minutes of 429 or 503 answers and tell the user.
- **Limits:** each app may have **one** request waiting, and at most 10 requests wait in
  all (the user's `max_queued` setting, 1 to 10). A request over either limit gets 429 at
  once, before its upload is read.
- **If you give up:** closing the connection while waiting takes your request out of
  line, frees its recording, and runs nothing for it.
- **Turned away:** `utter cancel` (the user stopping utter's work) and utter stopping
  answer every waiting request 503 `not_ready` at once. A token revoked while its request
  waits gets 401 when its turn comes.
- `ms` in the reply includes the wait. utter's own log records the wait and load
  separately; the API does not.

## Errors

Every error from utter is JSON: `{"error": "<code>", "message": "<text>"}`. The message
is for people. Decide what to do from the HTTP status; treat a code you don't know by its
status.

| Status | `error` | Meaning | What your app should do |
|---|---|---|---|
| 400 | `bad_audio` | The audio can't be used, the body isn't multipart, there is no `audio` part, or the upload didn't finish in time | Don't retry the same request; check the recording |
| 400 | `bad_options` | `options` isn't valid JSON, an option has the wrong type or a bad value, or the hints are over their limits | Fix the options |
| 401 | `unauthorized` | Missing, wrong or revoked token (has `WWW-Authenticate: Bearer`) | Re-read the token file; ask the user to set the app up again |
| 404 | `not_found` | No such endpoint | Check the URL |
| 405 | `method_not_allowed` | Wrong method (has `Allow`) | Use the method in `Allow` |
| 413 | `too_large` | Over 10 MB or 5 minutes | Send a shorter recording |
| 415 | `bad_format` | Not 16-bit PCM, 16 kHz, mono WAV (including MP3, M4A, Ogg, FLAC or AIFF files) | Convert first |
| 429 | `busy` | It waited its limit and another job still had the turn, or your app already has a request waiting, or 10 requests are waiting (has `Retry-After`) | Wait `Retry-After` seconds, then retry |
| 500 | `internal` | utter failed during the request (for example its speech worker crashed), or the user stopped the job with `utter cancel` | **Never retry automatically with the same audio**; let the user try again |
| 503 | `not_ready` | utter is starting, testing its model (health says `loading`), in `error`, or stopping; or the request was waiting and the user ran `utter cancel`. A model load after an idle unload does not cause it: that request waits and is served | Check health; retry when it says `ready` |
| 504 | `timeout` | The job took longer than utter's limit for this machine (never under 30 s) | **Never retry automatically with the same audio**; try a shorter recording |

**A recording that fails twice is refused.** If the same audio crashes, times out or runs
out of memory twice, utter answers it at once with the same error instead of trying a
third time. A different recording is unaffected; restarting utter forgets this.

Two replies come from the HTTP layer rather than utter, and have **no JSON body**: 400
for a request that isn't valid HTTP, and 431 for headers over 64 KiB.

## Connection timing

- One request per connection; utter closes the connection after answering.
- After connecting you have **1 second** to start sending your request (its first
  bytes); utter never drops you within that time.
- utter closes a connection that has sent nothing at all for **2 seconds**, and when many
  connections are waiting it may close one that has been silent for over 1 second. This
  is only about the start: once your request has arrived, waiting for the reply has no
  such limit.
- The whole upload must arrive within **30 seconds** of the request starting.

## Early errors and large uploads

utter decides on 401, 503, and a 429 for a full line (or your app already having a
request waiting), as soon as it has read your headers. A 429 after waiting comes after
your upload, so `Expect: 100-continue` cannot save that upload. Before answering,
it reads and throws away the upload you are still sending (for up to 2 seconds), so your
HTTP library finishes writing and sees the reply. This happens for one refused request
at a time; if several are refused at once, the others are answered straight away and
may see "broken pipe". A 413 is always answered straight away.

Better still, send `Expect: 100-continue` and wait for utter's go-ahead (`HTTP/1.1 100
Continue`) before sending the body. utter then answers an error at once and you never
send the audio. curl does this by itself for bodies over 1 MB, waiting up to a second for
the go-ahead before sending anyway; many HTTP libraries have an option for it.

If you still see a broken pipe or a reset connection during upload, treat it as "utter
refused this request". Health cannot tell you which refusal it was (a 401, or a 429 that
has ended): wait until health says `ready` with `queued` at 0, then resend once. If that
fails the same way, re-read your token file and tell the user.

## Loading ahead: `POST /v1/warm`

```sh
curl --unix-socket ~/.utter/utter.sock -X POST \
  -H @<(printf 'Authorization: Bearer %s\n' "$(cat ~/.utter/clients/myapp.token)") \
  http://utter/v1/warm
```

Starts loading the model so your next transcription does not wait for it; needs a
token, no body. `202 {"state": "loading"}` when a load was started (or is already under
way), `200 {"state": "ready"}` when the model is already loaded, 503 `not_ready` in
`error`. It returns at once; it never waits for the load.

While a warm-up loads, health stays `ready` (`loaded: false`). A transcription sent
meanwhile waits in line for the load (the time counts toward its wait) and is then
served; one sent with `wait_ms: 0` gets 429, so don't combine the two. A warm-up never jumps the line: it is skipped when requests are already waiting.

## Live numbers: `GET /v1/status`

Needs a token. Gives what `utter status` shows: state, model, memory (utter's and the
speech worker's, now and peak, the worker's graphics memory `graphics_mb`, the target and
limit in force (the user's settings plus the model's size), macOS's memory pressure),
the speed utter has learned on this Mac, the time limit for a 1-minute clip, your app's
own last job (`last_job`, null before the first), the seconds until an idle unload, how many requests are waiting (`queued`), and
your own app's wait limit (`wait_ms`). It is for people and tools; its fields may grow,
so read only what you need.

## When utter is stopped

The user can stop utter (menu bar → Quit, or `utter stop`); it also stops at logout.
The socket file is then removed, so health checks fail and you should show utter as
**offline**, not as an error. It comes back at the next login, from the menu bar app, or
with `utter start`; `utter restart` takes a few seconds. When utter stops, requests
waiting in line get 503 at once, and a running job has about 15 seconds to finish
(then 503).

## Cold starts

- The first time utter runs after it is installed or updated, or after the model file
  changes, it tests the model on two built-in clips. This takes about half a minute,
  during which health says `loading` and transcriptions get 503. Retry when health says
  `ready`.
- After an idle unload, the next request loads the model again first (under a second
  normally, a few seconds if macOS dropped the model file from its cache).

## What utter protects, and what it does not

- Only your macOS user can connect, and each app needs its own token. Recordings and
  text never leave the Mac; utter goes online only when the user asks: to download a model, or to look for a new
  version.
- utter does not protect against software already running as the same user (it can read
  token files and the recording history), or against the administrator (root).
- utter's speech worker runs as the same user; if a crafted recording ever took it over,
  it could do what that user can.
- utter never keeps recordings sent by apps. It keeps the user's last 3 dictations
  (`keep_recordings`) in `~/.utter/history/`. Time Machine and other backups copy `~/.utter` like any folder, including
  tokens and kept recordings.
- utter's log (`~/.utter/logs/utter.log`) records when and how long each job ran, its
  length, the app's name and errors, never audio or text. If utter or its worker
  crashes, macOS may write a crash report (in `~/Library/Logs/DiagnosticReports/`);
  it does not contain the recording, but can contain file paths and a few raw values
  from memory.

## Changes

- 2026-11-30: first version of this guide.
- 2026-12-06: `trimmed`, `speech_ms` and `incomplete` in replies; the `trim_silence`
  option; `languages` and `hints` per model in health; `POST /v1/warm` and
  `GET /v1/status`; hints only with the user's `use_hints`; refused uploads are drained;
  recordings that fail twice are refused; cold starts.
- 2026-12-07: guide only, no API change: when to show utter as offline, timeouts, a raw
  request, sandboxed apps, missing token files, what utter protects; `utter cancel`
  answers the cancelled request with 500.
- 2026-12-13: requests wait for their turn instead of getting 429 at once: up to the
  app's limit set by the user (default 10 s, `utter clients set <name> --wait N`) or the
  new `wait_ms` option; the user's dictation goes first; one waiting request per app, 10
  in all (`max_queued`). `ms` now includes the wait. Health and status gain `queued`;
  health's `busy` now means "a job is running" (it used to mean "a request now would get
  429"); status gains your `wait_ms`. `utter cancel` and utter stopping answer waiting
  requests 503. New: the client checklist, "When utter is stopped", and `openapi.json`.
- 2026-12-27: `gaps` in replies: where text may be missing.
- 2026-12-28: status's `last_job` is your app's own last job, no longer anyone's.
