//! The strict WAV check. The contract accepts exactly one format: PCM, 16-bit
//! little-endian, 16 kHz, mono. A malformed file is `BadAudio` (400); a valid WAV in
//! another format is `BadFormat` (415).
//!
//! Every read is bounds-checked, so no input can make this code panic. The file's
//! duration is not limited here; the caller compares it with the contract's limit.

const SAMPLE_RATE: u32 = 16_000;
const TAG_PCM: u16 = 1;
const TAG_EXTENSIBLE: u16 = 0xFFFE;
/// The sub-format GUID of PCM audio, after its first two bytes (the format tag).
const GUID_TAIL: [u8; 14] = [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71];

/// Decoded audio: 16 kHz mono samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Audio {
    /// The samples.
    pub samples: Vec<i16>,
    /// Length in milliseconds.
    pub duration_ms: u64,
}

/// Where the samples are in a WAV file, and how long they last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavInfo {
    /// Byte range of the samples within the file.
    pub pcm: std::ops::Range<usize>,
    /// Length in milliseconds.
    pub duration_ms: u64,
}

/// Why a WAV file was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WavError {
    /// The file is not a well-formed WAV file (HTTP 400 `bad_audio`).
    #[error("not a valid WAV file: {0}")]
    BadAudio(&'static str),
    /// A valid WAV file in a format other than PCM 16-bit 16 kHz mono (HTTP 415).
    #[error(
        "unsupported WAV format: tag {tag}, {channels} channel(s), {rate} Hz, {bits}-bit; need PCM 16-bit 16000 Hz mono"
    )]
    BadFormat {
        /// Format tag (for extensible files, the sub-format's tag).
        tag: u16,
        /// Channels.
        channels: u16,
        /// Sample rate.
        rate: u32,
        /// Bits per sample.
        bits: u16,
    },
}

/// A 16 kHz mono 16-bit WAV file of `samples` (utter's own recordings), the format
/// [`parse_wav_range`] accepts.
pub fn wav_bytes(samples: &[i16]) -> Vec<u8> {
    let data_len = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX - 36);
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Checks a WAV file and returns its samples.
pub fn parse_wav(bytes: &[u8]) -> Result<Audio, WavError> {
    let info = parse_wav_range(bytes)?;
    decode(&bytes[info.pcm])
}

/// Checks a WAV file like [`parse_wav`] and returns where its samples are, without
/// copying them.
pub fn parse_wav_range(bytes: &[u8]) -> Result<WavInfo, WavError> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(WavError::BadAudio("missing RIFF/WAVE header"));
    }
    let mut format_seen = false;
    let mut pos = 12usize;
    while let Some(header) = bytes.get(pos..pos.saturating_add(8)) {
        let id = header.get(0..4).unwrap_or_default();
        let size = u32_at(header, 4).ok_or(WavError::BadAudio("truncated chunk header"))? as usize;
        let body_start = pos + 8;
        let body = bytes.get(body_start..body_start.saturating_add(size));
        match (id, body) {
            (b"data", None) => {
                return Err(WavError::BadAudio(
                    "data size goes beyond the end of the file",
                ));
            }
            (_, None) => return Err(WavError::BadAudio("truncated chunk")),
            (b"fmt ", Some(body)) => {
                check_format(body)?;
                format_seen = true;
            }
            (b"data", Some(body)) => {
                if !format_seen {
                    return Err(WavError::BadAudio("data chunk before fmt chunk"));
                }
                check_data(body)?;
                return Ok(WavInfo {
                    pcm: body_start..body_start + body.len(),
                    duration_ms: (body.len() / 2) as u64 * 1000 / u64::from(SAMPLE_RATE),
                });
            }
            _ => {}
        }
        pos = body_start + size + (size & 1);
    }
    Err(WavError::BadAudio("no data chunk"))
}

fn check_format(fmt: &[u8]) -> Result<(), WavError> {
    let short = WavError::BadAudio("fmt chunk too short");
    let tag = u16_at(fmt, 0).ok_or(short.clone())?;
    let channels = u16_at(fmt, 2).ok_or(short.clone())?;
    let rate = u32_at(fmt, 4).ok_or(short.clone())?;
    let byte_rate = u32_at(fmt, 8).ok_or(short.clone())?;
    let block_align = u16_at(fmt, 12).ok_or(short.clone())?;
    let bits = u16_at(fmt, 14).ok_or(short)?;
    let effective_tag = if tag == TAG_EXTENSIBLE {
        let sub = fmt
            .get(24..40)
            .ok_or(WavError::BadAudio("extensible fmt chunk too short"))?;
        let sub_tag = u16_at(sub, 0).unwrap_or_default();
        if sub.get(2..) != Some(&GUID_TAIL[..]) {
            return Err(WavError::BadFormat {
                tag: sub_tag,
                channels,
                rate,
                bits,
            });
        }
        sub_tag
    } else {
        tag
    };
    if effective_tag != TAG_PCM || channels != 1 || rate != SAMPLE_RATE || bits != 16 {
        return Err(WavError::BadFormat {
            tag: effective_tag,
            channels,
            rate,
            bits,
        });
    }
    if block_align != 2 || byte_rate != SAMPLE_RATE * 2 {
        return Err(WavError::BadAudio(
            "fmt chunk byte rate or block size does not match its format",
        ));
    }
    Ok(())
}

fn check_data(data: &[u8]) -> Result<(), WavError> {
    if !data.len().is_multiple_of(2) {
        return Err(WavError::BadAudio(
            "data length is not a whole number of samples",
        ));
    }
    if data.is_empty() {
        return Err(WavError::BadAudio("no samples"));
    }
    Ok(())
}

fn decode(data: &[u8]) -> Result<Audio, WavError> {
    let samples: Vec<i16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    let duration_ms = samples.len() as u64 * 1000 / u64::from(SAMPLE_RATE);
    Ok(Audio {
        samples,
        duration_ms,
    })
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utters_own_wav_reads_back_exactly() {
        let samples: Vec<i16> = (0..16_000).map(|i| (i % 300) as i16 - 150).collect();
        let bytes = wav_bytes(&samples);
        let info = parse_wav_range(&bytes).expect("valid");
        assert_eq!(info.duration_ms, 1000);
        let back: Vec<i16> = bytes[info.pcm]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        assert_eq!(back, samples);
        assert!(
            parse_wav_range(&wav_bytes(&[])).is_err(),
            "no samples is refused"
        );
    }
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn wav_range_matches_parse_wav(n in 1usize..2000, junk in proptest::collection::vec(any::<u8>(), 0..64)) {
            let samples: Vec<i16> = (0..n).map(|i| i as i16).collect();
            let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            let mut file = riff(&[chunk(b"fmt ", &fmt_body(1, 1, 16_000, 16)), chunk(b"data", &data)]);
            file.extend_from_slice(&junk);
            let full = parse_wav(&file);
            let range = parse_wav_range(&file);
            match (full, range) {
                (Ok(a), Ok(r)) => {
                    prop_assert_eq!(a.duration_ms, r.duration_ms);
                    let bytes: Vec<u8> = a.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                    prop_assert_eq!(&file[r.pcm.clone()], &bytes[..]);
                }
                (Err(a), Err(b)) => prop_assert_eq!(a, b),
                (a, b) => prop_assert!(false, "differ: {:?} vs {:?}", a.map(|x| x.duration_ms), b),
            }
        }

        #[test]
        fn wav_range_agrees_on_any_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            prop_assert_eq!(parse_wav(&bytes).err(), parse_wav_range(&bytes).err());
        }
    }

    const PCM_GUID: [u8; 16] = [
        1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71,
    ];
    const FLOAT_GUID: [u8; 16] = [
        3, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71,
    ];

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn fmt_body(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let block = channels * bits / 8;
        let mut b = Vec::new();
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&channels.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        b.extend_from_slice(&block.to_le_bytes());
        b.extend_from_slice(&bits.to_le_bytes());
        b
    }

    fn extensible_body(sub: [u8; 16]) -> Vec<u8> {
        let mut b = fmt_body(0xFFFE, 1, 16_000, 16);
        b.extend_from_slice(&22u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&sub);
        b
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(&body);
        out
    }

    fn samples(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| ((i % 1000) as i16).to_le_bytes())
            .collect()
    }

    fn valid(n: usize) -> Vec<u8> {
        riff(&[
            chunk(b"fmt ", &fmt_body(1, 1, 16_000, 16)),
            chunk(b"data", &samples(n)),
        ])
    }

    #[test]
    fn valid_one_second() {
        let audio = parse_wav(&valid(16_000)).expect("valid");
        assert_eq!(audio.samples.len(), 16_000);
        assert_eq!(audio.duration_ms, 1000);
        assert_eq!(audio.samples[5], 5);
    }

    #[test]
    fn extra_chunk_before_data_is_skipped() {
        let bytes = riff(&[
            chunk(b"fmt ", &fmt_body(1, 1, 16_000, 16)),
            chunk(b"LIST", b"odd"),
            chunk(b"data", &samples(160)),
        ]);
        assert_eq!(parse_wav(&bytes).expect("valid").samples.len(), 160);
    }

    #[test]
    fn extensible_pcm_accepted() {
        let bytes = riff(&[
            chunk(b"fmt ", &extensible_body(PCM_GUID)),
            chunk(b"data", &samples(160)),
        ]);
        assert_eq!(parse_wav(&bytes).expect("valid").samples.len(), 160);
    }

    #[test]
    fn extensible_float_is_bad_format() {
        let bytes = riff(&[
            chunk(b"fmt ", &extensible_body(FLOAT_GUID)),
            chunk(b"data", &samples(160)),
        ]);
        assert!(matches!(
            parse_wav(&bytes),
            Err(WavError::BadFormat { tag: 3, .. })
        ));
    }

    #[test]
    fn stereo_44k_is_bad_format_with_details() {
        let bytes = riff(&[
            chunk(b"fmt ", &fmt_body(1, 2, 44_100, 16)),
            chunk(b"data", &samples(160)),
        ]);
        assert_eq!(
            parse_wav(&bytes),
            Err(WavError::BadFormat {
                tag: 1,
                channels: 2,
                rate: 44_100,
                bits: 16
            })
        );
    }

    #[test]
    fn float_tag_is_bad_format() {
        let bytes = riff(&[
            chunk(b"fmt ", &fmt_body(3, 1, 16_000, 32)),
            chunk(b"data", &samples(160)),
        ]);
        assert!(matches!(
            parse_wav(&bytes),
            Err(WavError::BadFormat { tag: 3, .. })
        ));
    }

    #[test]
    fn data_size_beyond_file_is_bad_audio() {
        let mut bytes = valid(160);
        let len = bytes.len();
        bytes.truncate(len - 10);
        assert!(matches!(parse_wav(&bytes), Err(WavError::BadAudio(_))));
    }

    #[test]
    fn zero_samples_is_bad_audio() {
        assert!(matches!(parse_wav(&valid(0)), Err(WavError::BadAudio(_))));
    }

    #[test]
    fn odd_data_length_is_bad_audio() {
        let bytes = riff(&[
            chunk(b"fmt ", &fmt_body(1, 1, 16_000, 16)),
            chunk(b"data", &[1, 2, 3]),
        ]);
        assert!(matches!(parse_wav(&bytes), Err(WavError::BadAudio(_))));
    }

    #[test]
    fn data_before_fmt_is_bad_audio() {
        let bytes = riff(&[
            chunk(b"data", &samples(160)),
            chunk(b"fmt ", &fmt_body(1, 1, 16_000, 16)),
        ]);
        assert!(matches!(parse_wav(&bytes), Err(WavError::BadAudio(_))));
    }

    #[test]
    fn missing_data_is_bad_audio() {
        let bytes = riff(&[chunk(b"fmt ", &fmt_body(1, 1, 16_000, 16))]);
        assert!(matches!(parse_wav(&bytes), Err(WavError::BadAudio(_))));
    }

    #[test]
    fn short_fmt_is_bad_audio() {
        let bytes = riff(&[chunk(b"fmt ", &[1, 0, 1, 0]), chunk(b"data", &samples(160))]);
        assert!(matches!(parse_wav(&bytes), Err(WavError::BadAudio(_))));
    }

    #[test]
    fn inconsistent_block_align_is_bad_audio() {
        let mut fmt = fmt_body(1, 1, 16_000, 16);
        fmt[12] = 4;
        let bytes = riff(&[chunk(b"fmt ", &fmt), chunk(b"data", &samples(160))]);
        assert!(matches!(parse_wav(&bytes), Err(WavError::BadAudio(_))));
    }

    #[test]
    fn not_riff_is_bad_audio() {
        assert!(matches!(
            parse_wav(b"hello world, not audio"),
            Err(WavError::BadAudio(_))
        ));
        assert!(matches!(parse_wav(b""), Err(WavError::BadAudio(_))));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        #[test]
        fn random_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
            let _ = parse_wav(&bytes);
        }

        #[test]
        fn random_bytes_after_header_never_panic(tail in proptest::collection::vec(any::<u8>(), 0..512)) {
            let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
            bytes.extend_from_slice(&tail);
            let _ = parse_wav(&bytes);
        }

        #[test]
        fn truncating_a_valid_file_never_panics(cut in 0usize..400) {
            let bytes = valid(160);
            let _ = parse_wav(&bytes[..cut.min(bytes.len())]);
        }
    }
}
