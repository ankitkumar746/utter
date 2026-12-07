# Using utter from your app

utter is a local speech-to-text service for the Mac. Your app sends it a WAV recording
over a unix socket and gets text back. Nothing leaves the machine.

This guide covers API v1. The contract it describes is stable: utter may add new
optional fields and options, but never removes or renames one, or changes what one
means, without a new version (`/v2`).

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
{"api": ["v1"], "version": "0.1.0", "build": "3f2c1ab9e0d4", "state": "ready",
 "models": [{"id": "parakeet-unified-en-0.6b-Q8_0", "loaded": true,
             "languages": ["en"], "hints": false}],
 "busy": false, "limits": {"max_audio_ms": 300000, "max_bytes": 10485760}}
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
- `busy: true` means a request now would get 429.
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
length on an Apple-silicon Mac, plus up to a second (or a few) if the model has to load.
utter limits jobs itself and answers 504 when one runs too long (`GET /v1/status` shows
the limit for a 1-minute clip), so give your read a generous timeout, such as 4 minutes
(a model load may take up to a minute, and a 5-minute clip's limit on a slow Mac up to
about 3), and let the user cancel instead.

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
  - `keep` (default `true`): whether utter may keep this recording in its history (the
    user's "keep the last N" setting; 0 means nothing is kept, whatever you send).
  - `correct`: reserved for post-correction; accepted and ignored for now.
  - Unknown options are ignored.

Other parts are ignored. Sending `audio` or `options` twice is an error.

A success is 200:

```json
{"id": "01M8MYTE34SA05AQSX5CVGARA5", "raw": "the text", "text": "the text",
 "model": "parakeet-unified-en-0.6b-Q8_0", "lang": "en", "ms": 812,
 "audio_ms": 14230, "hints_used": false,
 "trimmed": true, "speech_ms": 11040, "incomplete": false}
```

- `id`: unique and opaque; it names this transcription in utter's history.
- `text`: the text to use. `raw` is the engine's own output; they are the same until
  post-correction exists.
- `ms`: wall time from the job starting to the text being ready, including a model load.
- `hints_used`: whether the hints were applied.
- `trimmed`: whether silence was trimmed. `false` when trimming was off, or when it was
  asked for but utter's silence detector is not installed; the recording is then
  transcribed whole.
- `speech_ms`: how much audio was left after trimming (`null` when not trimmed). `0`
  means utter found no speech, and `text` is empty.
- `incomplete`: `true` when the engine stopped early (for example it found itself
  repeating). `text` is what it had so far; you may want to tell the user.

Silence and noise give empty or near-empty text, not an error.

**One job at a time**, across all apps. If another job is running you get 429 with a
`Retry-After` header (seconds); wait that long and try again. Give up after about 2
minutes of 429 or 503 answers and tell the user utter is busy or not ready.

If the connection closes **after your whole upload was sent** and no reply came, treat it
like a 500: something went wrong inside utter, and the same audio should not be sent
again automatically.

**Closing the connection cancels the job.** utter notices and frees itself for the next
request. Closing only your sending side (a "half-close", `shutdown(SHUT_WR)`) counts as
closing: the job is cancelled and no reply is sent.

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
| 429 | `busy` | Another job is running (has `Retry-After`) | Wait `Retry-After` seconds, then retry |
| 500 | `internal` | utter failed during the request (for example its speech worker crashed), or the user stopped the job with `utter cancel` | **Never retry automatically with the same audio**; let the user try again |
| 503 | `not_ready` | utter is starting, testing its model (health says `loading`), in `error`, or stopping. A model load after an idle unload does not cause it: that request waits and is served | Check health; retry when it says `ready` |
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

utter decides on 401, 429 and 503 as soon as it has read your headers. Before answering,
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
has ended): wait until health says `ready` and not `busy`, then resend once. If that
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
meanwhile waits for the load and is then served; a second one sent at the same time
gets 429 `busy`, as usual.

## Live numbers: `GET /v1/status`

Needs a token. Gives what `utter status` shows: state, model, memory (utter's and the
speech worker's, now and peak, the user's target and limit, macOS's memory pressure),
the speed utter has learned on this Mac, the time limit for a 1-minute clip, the last
job, and the seconds until an idle unload. It is for people and tools; its fields may
grow, so read only what you need.

## Cold starts

- The first time utter runs after it is installed or updated, or after the model file
  changes, it tests the model on two built-in clips. This takes about half a minute,
  during which health says `loading` and transcriptions get 503. Retry when health says
  `ready`.
- After an idle unload, the next request loads the model again first (under a second
  normally, a few seconds if macOS dropped the model file from its cache).

## What utter protects, and what it does not

- Only your macOS user can connect, and each app needs its own token. Recordings and
  text never leave the Mac; utter's only network use is a model download the user starts.
- utter does not protect against software already running as the same user (it can read
  token files and the recording history), or against the administrator (root).
- utter's speech worker runs as the same user; if a crafted recording ever took it over,
  it could do what that user can.
- By default utter keeps the last 3 recordings and their text in `~/.utter/history/`
  (`keep_recordings`, 0 to keep none; send `"keep": false` for a recording that must not
  be kept). Time Machine and other backups copy `~/.utter` like any folder, including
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
