//! Messages on the pipe between the daemon and the worker.
//!
//! Each frame is a u32 little-endian header length, a JSON header, then exactly the
//! number of payload bytes the header announces. Audio travels as raw little-endian i16
//! samples. Sizes are checked before any buffer is allocated, so a corrupt or hostile
//! stream cannot make the reader allocate huge amounts of memory.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ids::TranscriptionId;
pub use crate::types::{EngineInfo, ErrorCode, JobOptions, Transcript};

/// Largest JSON header accepted, in bytes.
pub const MAX_HEADER_BYTES: u32 = 65_536;
/// Largest payload accepted, in bytes (above the 10 MiB request cap, with margin).
pub const MAX_PAYLOAD_BYTES: u64 = 16_777_216;

/// Messages from the daemon to the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToWorker {
    /// Load a model file.
    Load {
        /// Path to the model file.
        model_path: PathBuf,
    },
    /// Transcribe the audio in the payload (raw little-endian i16 samples).
    Transcribe {
        /// The job's ID.
        job_id: TranscriptionId,
        /// The client's options.
        opts: JobOptions,
        /// Payload length in bytes.
        payload_len: u64,
    },
    /// Exit cleanly.
    Shutdown,
}

/// A message header that announces how many payload bytes follow it.
pub trait Frame {
    /// Payload length in bytes.
    fn payload_len(&self) -> u64;
}

impl Frame for ToWorker {
    fn payload_len(&self) -> u64 {
        match self {
            ToWorker::Transcribe { payload_len, .. } => *payload_len,
            ToWorker::Load { .. } | ToWorker::Shutdown => 0,
        }
    }
}

impl Frame for FromWorker {
    fn payload_len(&self) -> u64 {
        0
    }
}

/// Messages from the worker to the daemon. None carries a payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromWorker {
    /// The model is loaded.
    Loaded {
        /// What the model can do.
        info: EngineInfo,
        /// How long loading took.
        load_ms: u64,
    },
    /// A job finished.
    Done {
        /// The job's ID.
        job_id: TranscriptionId,
        /// The result.
        transcript: Transcript,
        /// Time spent transcribing.
        compute_ms: u64,
    },
    /// A job or a load failed.
    Failed {
        /// The job's ID, or `None` for a failed load.
        job_id: Option<TranscriptionId>,
        /// What kind of failure.
        code: ErrorCode,
        /// A description for logs and errors. Never contains audio or transcript text.
        message: String,
    },
}

/// Why a frame could not be read.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The stream ended cleanly before a new frame.
    #[error("end of stream")]
    Eof,
    /// The header or payload is larger than allowed.
    #[error("frame too large")]
    TooLarge,
    /// The header is not valid JSON for the expected message. Only the kind of error
    /// and its position are kept, never the header's text.
    #[error("bad frame header: {0}")]
    BadHeader(String),
    /// A read error, including a stream that ended inside a frame.
    #[error("pipe read failed: {0}")]
    Io(#[from] io::Error),
}

/// Writes one frame and flushes. Refuses, writing nothing, if the payload's length is
/// not what the header announces or is over the limit.
pub fn write_frame<W: Write, H: Serialize + Frame>(
    w: &mut W,
    header: &H,
    payload: &[u8],
) -> io::Result<()> {
    let announced = header.payload_len();
    if payload.len() as u64 != announced || announced > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "payload length does not match the frame header",
        ));
    }
    let json = serde_json::to_vec(header).map_err(io::Error::other)?;
    let len = u32::try_from(json.len())
        .ok()
        .filter(|l| *l <= MAX_HEADER_BYTES)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame header too large"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&json)?;
    w.write_all(payload)?;
    w.flush()
}

/// Reads one frame.
pub fn read_frame<R: Read, H: DeserializeOwned + Frame>(
    r: &mut R,
) -> Result<(H, Vec<u8>), FrameError> {
    let mut len_bytes = [0u8; 4];
    if !read_exact_or_eof(r, &mut len_bytes)? {
        return Err(FrameError::Eof);
    }
    let header_len = u32::from_le_bytes(len_bytes);
    if header_len > MAX_HEADER_BYTES {
        return Err(FrameError::TooLarge);
    }
    let mut json = vec![0u8; header_len as usize];
    r.read_exact(&mut json)?;
    let header: H = serde_json::from_slice(&json).map_err(|e| {
        FrameError::BadHeader(format!(
            "{:?} error at line {} column {}",
            e.classify(),
            e.line(),
            e.column()
        ))
    })?;
    let payload_len = header.payload_len();
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(FrameError::TooLarge);
    }
    let mut payload = vec![0u8; payload_len as usize];
    r.read_exact(&mut payload)?;
    Ok((header, payload))
}

/// Fills `buf` completely, or returns `Ok(false)` if the stream ends before the first
/// byte. Ending part-way is an error.
fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "stream ended inside a frame",
                ));
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Audio samples as payload bytes (little-endian).
pub fn samples_to_bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// Payload bytes back to samples, or `None` if the byte count is odd.
pub fn bytes_to_samples(bytes: &[u8]) -> Option<Vec<i16>> {
    let (chunks, rest) = bytes.as_chunks::<2>();
    rest.is_empty()
        .then(|| chunks.iter().map(|c| i16::from_le_bytes(*c)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::id_from_parts;
    use proptest::prelude::*;
    use std::io::Cursor;

    /// A frame assembled by hand, bypassing write_frame's checks, to test the reader.
    fn raw_frame(header: &impl Serialize, payload: &[u8]) -> Vec<u8> {
        let json = serde_json::to_vec(header).expect("json");
        let mut buf = (json.len() as u32).to_le_bytes().to_vec();
        buf.extend_from_slice(&json);
        buf.extend_from_slice(payload);
        buf
    }

    fn opts() -> JobOptions {
        JobOptions {
            lang: Some("en".into()),
            hints: vec!["htmx".into()],
            trim_silence: true,
        }
    }

    #[test]
    fn transcribe_frame_round_trips_with_payload() {
        let samples: Vec<i16> = vec![0, 1, -1, i16::MAX, i16::MIN];
        let payload = samples_to_bytes(&samples);
        let msg = ToWorker::Transcribe {
            job_id: id_from_parts(7, [1; 10]),
            opts: opts(),
            payload_len: payload.len() as u64,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg, &payload).expect("write");
        let (back, got): (ToWorker, Vec<u8>) = read_frame(&mut Cursor::new(buf)).expect("read");
        assert_eq!(back, msg);
        assert_eq!(bytes_to_samples(&got), Some(samples));
    }

    #[test]
    fn done_frame_round_trips() {
        let msg = FromWorker::Done {
            job_id: id_from_parts(9, [2; 10]),
            transcript: Transcript {
                raw: "hello".into(),
                lang: "en".into(),
                hints_used: false,
            },
            compute_ms: 12,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg, &[]).expect("write");
        let (back, payload): (FromWorker, Vec<u8>) =
            read_frame(&mut Cursor::new(buf)).expect("read");
        assert_eq!(back, msg);
        assert!(payload.is_empty());
    }

    #[test]
    fn two_frames_in_a_row() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &ToWorker::Shutdown, &[]).expect("one");
        write_frame(
            &mut buf,
            &ToWorker::Load {
                model_path: "/m.gguf".into(),
            },
            &[],
        )
        .expect("two");
        let mut r = Cursor::new(buf);
        let (a, _): (ToWorker, _) = read_frame(&mut r).expect("a");
        let (b, _): (ToWorker, _) = read_frame(&mut r).expect("b");
        assert_eq!(a, ToWorker::Shutdown);
        assert_eq!(
            b,
            ToWorker::Load {
                model_path: "/m.gguf".into()
            }
        );
        assert!(matches!(
            read_frame::<_, ToWorker>(&mut r),
            Err(FrameError::Eof)
        ));
    }

    #[test]
    fn clean_eof_before_a_frame_is_eof() {
        let r: Result<(ToWorker, Vec<u8>), _> = read_frame(&mut Cursor::new(Vec::new()));
        assert!(matches!(r, Err(FrameError::Eof)));
    }

    #[test]
    fn eof_inside_a_frame_is_io_error() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &ToWorker::Shutdown, &[]).expect("write");
        for cut in [2, 6] {
            let r: Result<(ToWorker, Vec<u8>), _> =
                read_frame(&mut Cursor::new(buf[..cut].to_vec()));
            assert!(matches!(r, Err(FrameError::Io(_))), "cut at {cut}");
        }
    }

    #[test]
    fn missing_payload_is_io_error() {
        let msg = ToWorker::Transcribe {
            job_id: id_from_parts(1, [0; 10]),
            opts: opts(),
            payload_len: 100,
        };
        let r: Result<(ToWorker, Vec<u8>), _> =
            read_frame(&mut Cursor::new(raw_frame(&msg, &[0; 10])));
        assert!(matches!(r, Err(FrameError::Io(_))));
    }

    #[test]
    fn header_over_limit_rejected_without_allocating() {
        let mut buf = 70_000u32.to_le_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        let r: Result<(ToWorker, Vec<u8>), _> = read_frame(&mut Cursor::new(buf));
        assert!(matches!(r, Err(FrameError::TooLarge)));
    }

    #[test]
    fn payload_over_limit_rejected() {
        let msg = ToWorker::Transcribe {
            job_id: id_from_parts(1, [0; 10]),
            opts: opts(),
            payload_len: MAX_PAYLOAD_BYTES + 1,
        };
        let r: Result<(ToWorker, Vec<u8>), _> = read_frame(&mut Cursor::new(raw_frame(&msg, &[])));
        assert!(matches!(r, Err(FrameError::TooLarge)));
    }

    #[test]
    fn garbage_header_is_bad_header() {
        let mut buf = 3u32.to_le_bytes().to_vec();
        buf.extend_from_slice(b"xyz");
        let r: Result<(ToWorker, Vec<u8>), _> = read_frame(&mut Cursor::new(buf));
        assert!(matches!(r, Err(FrameError::BadHeader(_))));
    }

    #[test]
    fn bad_header_error_never_contains_header_text() {
        let json = br#"{"type":"done","job_id":"00000000000000000000000000","transcript":{"raw":"x","lang":"en","hints_used":false},"compute_ms":"my secret dictation"}"#;
        let mut buf = (json.len() as u32).to_le_bytes().to_vec();
        buf.extend_from_slice(json);
        let err = read_frame::<_, FromWorker>(&mut Cursor::new(buf)).expect_err("bad header");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn write_refuses_payload_that_does_not_match_header() {
        let msg = ToWorker::Transcribe {
            job_id: id_from_parts(1, [0; 10]),
            opts: opts(),
            payload_len: 4,
        };
        let mut buf = Vec::new();
        assert!(write_frame(&mut buf, &msg, &[0; 8]).is_err());
        assert!(buf.is_empty(), "nothing written on refusal");
        assert!(write_frame(&mut buf, &ToWorker::Shutdown, &[1]).is_err());
    }

    #[test]
    fn odd_byte_count_is_not_samples() {
        assert_eq!(bytes_to_samples(&[1, 2, 3]), None);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1000))]

        #[test]
        fn random_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
            let mut r = Cursor::new(bytes);
            let _: Result<(ToWorker, Vec<u8>), _> = read_frame(&mut r);
            let _: Result<(FromWorker, Vec<u8>), _> = read_frame(&mut r);
        }
    }
}
