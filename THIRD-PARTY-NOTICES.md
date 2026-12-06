# Third-party notices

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
- Changes: utterances joined (with 0.3 s of silence between them) into one clip;
  transcripts kept as published.

## Silero VAD (not shipped; downloaded by the user)

The silence detector `ggml-silero-v6.2.0.bin` is not part of this repository. It is the
Silero VAD model (MIT licence, <https://github.com/snakers4/silero-vad>), converted by
the ggml project (`ggml-org/whisper-vad`).
