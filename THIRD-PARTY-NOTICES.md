# Third-party notices

The licences of the Rust libraries utter is built from (including the speech engine,
transcribe.cpp, and the C++ code it bundles) are in `THIRD-PARTY-LICENSES.md`, generated
from the dependency tree. This file covers data and models.

## LibriSpeech (self-test clips)

`crates/utter/assets/selftest/` holds excerpts of the LibriSpeech ASR corpus, built
into the `utter` program for its self-test:

- `short.wav`: dev-clean utterance 1272-128104-0003;
- `long.wav`: dev-clean utterances 1272-135031-0001 to -0009 and -0011 to -0013, in that
  order.

- Source: LibriSpeech ASR corpus by Vassil Panayotov, Guoguo Chen, Daniel Povey and
  Sanjeev Khudanpur, <https://www.openslr.org/12>, read from LibriVox public-domain
  audiobooks. Taken from the `hf-internal-testing/librispeech_asr_dummy` sample.
- Licence: Creative Commons Attribution 4.0 International (CC BY 4.0),
  <https://creativecommons.org/licenses/by/4.0/>.
- Changes: converted from FLAC to 16-bit WAV (same 16 kHz rate); `long.wav` joins its
  utterances with 0.3 s of silence between them; transcripts kept as published.
- Provided without warranties; see the licence.

## LibriSpeech (file format test clips)

`crates/utter/tests/audio/` holds 1.5 seconds of test-clean utterance 1995-1836-0004 in several
formats, used only by utter's tests (not built into the program).

- Source and licence: as above (LibriSpeech ASR corpus, <https://www.openslr.org/12>, CC BY 4.0).
- Changes: cut to 1.5 seconds; converted to AIFF, FLAC, M4A, MP3, MP4 (with a black picture), OGG
  (Vorbis and FLAC), Opus, WebM and MKV.

## LibriSpeech (golden test clips)

`tests/golden/public/` holds 27 clips from the LibriSpeech ASR corpus, test-clean
part, used only by the golden accuracy test (not built into the program):

- one clip per utterance, named by its utterance ID: 1089-134686-0004,
  1188-133604-0016, 121-127105-0000, 1221-135766-0001, 1284-1181-0007,
  1320-122612-0004, 1580-141083-0001, 1995-1836-0004, 2094-142345-0029,
  2300-131720-0034, 237-126133-0011, 260-123288-0026, 2830-3980-0075, 2961-961-0013,
  3570-5694-0014, 3575-170457-0046, 3729-6852-0011, 4077-13751-0003, 4446-2271-0017,
  4507-16021-0044, 4992-41806-0010, 5105-28241-0015, 5639-40744-0033, 61-70968-0011,
  6930-75918-0014, 672-122797-0021;
- `4992-23283-long.wav`: utterances 4992-23283-0000 to -0017, in that order.

- Source: LibriSpeech ASR corpus by Vassil Panayotov, Guoguo Chen, Daniel Povey and
  Sanjeev Khudanpur, <https://www.openslr.org/12>, read from LibriVox public-domain
  audiobooks.
- Licence: Creative Commons Attribution 4.0 International (CC BY 4.0),
  <https://creativecommons.org/licenses/by/4.0/>.
- Changes: converted from FLAC to 16-bit WAV (same 16 kHz rate); the long clip joins its
  utterances with 0.3 s of silence; transcripts as published, with `{a|b}` spelling
  alternatives added in `tests/golden/public/clips.toml`.
- Provided without warranties; see the licence.

## Parakeet (not shipped; downloaded by the user)

The speech models `parakeet-unified-en-0.6b-Q8_0.gguf` and `parakeet-unified-en-0.6b-Q4_K_M.gguf`
are not part of this repository. They are GGUF conversions by handy-computer
(<https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf>) of
`nvidia/parakeet-unified-en-0.6b`, licensed by NVIDIA Corporation under the NVIDIA Open
Model License
(<https://www.nvidia.com/en-us/agreements/enterprise-software/nvidia-open-model-license/>).
utter shows the licence and asks you to accept it before downloading.

## Cohere Transcribe 2 Nano (not shipped; downloaded by the user)

The speech model `cohere-transcribe-2.0-nano-Q8_0.gguf` is not part of this repository. It is
a converted build
(<https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf>) of Cohere's model,
under the Apache License 2.0 (<https://www.apache.org/licenses/LICENSE-2.0>). utter shows the
licence and asks you to accept it before downloading.

## Granite Speech 5 (not shipped; downloaded by the user)

The speech model `granite-speech-5.0-470m-turboctc-Q8_0.gguf` is not part of this repository.
It is a converted build
(<https://huggingface.co/handy-computer/granite-speech-5.0-470m-turboctc-gguf>) of IBM's
model, under the Apache License 2.0. utter shows the licence and asks you to accept it before
downloading.

## TinyASR (the engine is part of utter; the model is downloaded by the user)

`vendor/tinyasr` is a copy of TinyASR's source (<https://github.com/dkaraush/tinyasr>), under
the Apache License 2.0; see the files there. The speech model `tinyasr-en-ru-uk.tzf.gz` and
its silence detector `silero-vad-onnx.gz` (Silero VAD, MIT licence) are not part of this
repository; they come from <https://huggingface.co/TelegramMessenger/TinyASR>, the model
under the Apache License 2.0. utter shows the licences and asks you to accept them before
downloading.

## Silero VAD (not shipped; downloaded by the user)

The silence detector `ggml-silero-v6.2.0.bin` is not part of this repository. It is the
Silero VAD model (MIT licence, <https://github.com/snakers4/silero-vad>), converted by
the ggml project (`ggml-org/whisper-vad`).
