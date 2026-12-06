# Developing utter

## Checks

`just check` runs everything a push needs: formatting, lints, the unit, integration and
contract tests (with a fake speech engine), dependency checks, and the real-model tests.
The pre-push hook runs it (`just hooks` once after cloning).

## Real-model tests

`just test-model` runs the real speech engine against the installed model, one test at a
time, since each loads a 731 MB model. They need these files:

| File | What |
|---|---|
| `~/.utter/models/parakeet-unified-en-0.6b-Q8_0.gguf` | the default speech model |
| `~/.utter/models/ggml-silero-v6.2.0.bin` | the silence detector (Silero VAD, MIT) |

`UTTER_TEST_MODEL` and `UTTER_TEST_VAD` point the engine tests at other files. The
last test runs the real `utter daemon` in a temporary home with both files linked in: it
waits for the self-test (about half a minute), transcribes speech with trimming, then a
4.6-minute recording, and prints the worker's memory peak. Until
`utter models download` exists, place the files there by hand. The tests make their
speech with macOS `say` at run time; that audio is never stored in the repo.

Avoid running the real-model tests while the installed utter has a model loaded: on an
8 GB Mac two loaded models at once push the machine into swap.

## Self-test clips

`crates/utter/assets/selftest/` holds the two clips the daemon's self-test transcribes
(LibriSpeech dev-clean, CC BY 4.0; see `THIRD-PARTY-NOTICES.md`) with their transcripts.
They are built into the `utter` program. `.gitignore` keeps every other WAV file out of
the repository.
