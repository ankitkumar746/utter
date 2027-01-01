//! Messages on the pipe between the daemon and the worker.
//!
//! Each frame is a u32 little-endian header length, a JSON header, then exactly the
//! number of payload bytes the header announces. Audio travels as raw little-endian i16
//! samples. Sizes are checked before any buffer is allocated, so a corrupt or hostile
//! stream cannot make the reader allocate huge amounts of memory.

use std::fmt;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ids::TranscriptionId;
pub use crate::types::{EngineInfo, ErrorCode, JobOptions, ModelId, Transcript};

/// The pipe protocol's version. The worker sends it first; the daemon refuses a worker
/// with a different one (it is a different build of utter). Version 2 added the live
/// (streaming) frames, version 4 `Cancel`.
pub const PROTO_VERSION: u32 = 4;

/// Largest JSON header accepted, in bytes. A job with 200 hints of 64 characters that
/// all need escaping comes to about 77 KB.
pub const MAX_HEADER_BYTES: u32 = 262_144;

/// What the worker needs to load a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadSpec {
    /// The model's ID.
    pub model_id: ModelId,
    /// The model file.
    pub model_path: PathBuf,
    /// The voice-activity model used for silence trimming, if installed.
    pub vad_path: Option<PathBuf>,
    /// What the model file looked like when utter verified it; the engine opens it only
    /// if it still matches (M5 review). `None` in tests of the pipe.
    #[serde(default)]
    pub model_check: Option<crate::verified::FileCheck>,
    /// The same for the silence detector.
    #[serde(default)]
    pub vad_check: Option<crate::verified::FileCheck>,
    /// The model is made for the processor. Any other one there means that the graphics
    /// processor could not be used.
    #[serde(default)]
    pub on_cpu: bool,
}

/// Text that comes from the worker or the engine. It may contain anything, so its
/// `Debug` shows only its length; it is never shown on health or written to the log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkerText(String);

impl WorkerText {
    /// Wraps a string.
    pub fn new(s: impl Into<String>) -> WorkerText {
        WorkerText(s.into())
    }

    /// The text, for a person debugging by hand.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for WorkerText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WorkerText([{} chars])", self.0.chars().count())
    }
}
/// Largest payload accepted, in bytes (above the 10 MiB request cap, with margin).
pub const MAX_PAYLOAD_BYTES: u64 = 16_777_216;

/// Messages from the daemon to the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToWorker {
    /// Load a model.
    Load(LoadSpec),
    /// Transcribe the audio in the payload (raw little-endian i16 samples).
    Transcribe {
        /// The job's ID.
        job_id: TranscriptionId,
        /// The client's options.
        opts: JobOptions,
        /// Payload length in bytes.
        payload_len: u64,
    },
    /// Nobody waits for this `Transcribe` job any more: stop it soon and answer `Failed`
    /// with `cancelled` (or `Done`, if it was as good as finished). The only frame sent
    /// while such a job runs. For a job that is over it means nothing.
    Cancel {
        /// The job's ID.
        job_id: TranscriptionId,
    },
    /// Exit cleanly.
    Shutdown,
    /// Start a live (streaming) job. Audio follows in `LiveFeed` frames; the job ends
    /// with `LiveFinish` (answered by `Done`) or `LiveCancel` (answered by
    /// `LiveCancelled`). While it runs, the worker serves nothing else: a `Load`,
    /// `Transcribe`, `Shutdown` or another `LiveBegin` ends it as a cancel.
    LiveBegin {
        /// The job's ID.
        job_id: TranscriptionId,
        /// The options (the language; hints and silence trimming are not used live).
        opts: JobOptions,
    },
    /// More audio for the live job, as the payload (raw little-endian i16 samples).
    LiveFeed {
        /// The job's ID.
        job_id: TranscriptionId,
        /// Payload length in bytes.
        payload_len: u64,
    },
    /// No more audio: finish the live job and answer `Done`.
    LiveFinish {
        /// The job's ID.
        job_id: TranscriptionId,
    },
    /// Drop the live job; the worker answers `LiveCancelled`.
    LiveCancel {
        /// The job's ID.
        job_id: TranscriptionId,
    },
}

/// A message header that announces how many payload bytes follow it.
pub trait Frame {
    /// Payload length in bytes.
    fn payload_len(&self) -> u64;
}

impl Frame for ToWorker {
    fn payload_len(&self) -> u64 {
        match self {
            ToWorker::Transcribe { payload_len, .. } | ToWorker::LiveFeed { payload_len, .. } => {
                *payload_len
            }
            ToWorker::Load(_)
            | ToWorker::Cancel { .. }
            | ToWorker::Shutdown
            | ToWorker::LiveBegin { .. }
            | ToWorker::LiveFinish { .. }
            | ToWorker::LiveCancel { .. } => 0,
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
    /// The first frame a worker sends, before reading anything.
    Hello {
        /// The worker's [`PROTO_VERSION`].
        proto: u32,
        /// The worker's build ([`crate::BUILD_ID`]). Empty from a worker that predates
        /// it, which then counts as another build.
        #[serde(default)]
        build: String,
    },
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
        /// The engine's description, for debugging only.
        message: WorkerText,
    },
    /// The live job's full text so far. Sent only when it changed; for display only.
    LiveText {
        /// The job's ID.
        job_id: TranscriptionId,
        /// All the text so far (it may be revised, not only extended).
        text: WorkerText,
    },
    /// The live job was cancelled (by `LiveCancel`, or by another request taking over).
    LiveCancelled {
        /// The job's ID.
        job_id: TranscriptionId,
    },
    /// The graphics memory the worker's engine holds now (not in its footprint). Sent
    /// every 250 ms while a load or a job runs and once after each, at any time between
    /// other frames; it answers nothing.
    Memory {
        /// Bytes in use on the graphics processor.
        gpu_bytes: u64,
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
    w.write_all(&encode_header(header)?)?;
    w.write_all(payload)?;
    w.flush()
}

/// The length prefix and JSON header of a frame, for writers that send the payload
/// themselves (the daemon's async side).
pub fn encode_header<H: Serialize + Frame>(header: &H) -> io::Result<Vec<u8>> {
    if header.payload_len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame payload too large",
        ));
    }
    let json = serde_json::to_vec(header).map_err(io::Error::other)?;
    let len = u32::try_from(json.len())
        .ok()
        .filter(|l| *l <= MAX_HEADER_BYTES)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame header too large"))?;
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

/// Checks a frame's announced header length.
pub fn check_header_len(len: u32) -> Result<usize, FrameError> {
    if len > MAX_HEADER_BYTES {
        return Err(FrameError::TooLarge);
    }
    Ok(len as usize)
}

/// Parses a frame's JSON header and checks the payload length it announces. Errors keep
/// only the kind of problem and its position, never the header's text.
pub fn parse_header<H: DeserializeOwned + Frame>(json: &[u8]) -> Result<H, FrameError> {
    let header: H = serde_json::from_slice(json).map_err(|e| {
        FrameError::BadHeader(format!(
            "{:?} error at line {} column {}",
            e.classify(),
            e.line(),
            e.column()
        ))
    })?;
    if header.payload_len() > MAX_PAYLOAD_BYTES {
        return Err(FrameError::TooLarge);
    }
    Ok(header)
}

/// Reads one frame.
pub fn read_frame<R: Read, H: DeserializeOwned + Frame>(
    r: &mut R,
) -> Result<(H, Vec<u8>), FrameError> {
    let mut len_bytes = [0u8; 4];
    if !read_exact_or_eof(r, &mut len_bytes)? {
        return Err(FrameError::Eof);
    }
    let header_len = check_header_len(u32::from_le_bytes(len_bytes))?;
    let mut json = vec![0u8; header_len];
    r.read_exact(&mut json)?;
    let header: H = parse_header(&json)?;
    let mut payload = vec![0u8; header.payload_len() as usize];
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

    fn spec() -> LoadSpec {
        LoadSpec {
            model_id: "m-1".parse().expect("model"),
            model_path: "/models/m-1.gguf".into(),
            vad_path: Some("/models/vad.gguf".into()),
            model_check: None,
            vad_check: None,
            on_cpu: false,
        }
    }

    #[test]
    fn hello_and_load_spec_round_trip() {
        let mut buf = Vec::new();
        write_frame(
            &mut buf,
            &FromWorker::Hello {
                proto: PROTO_VERSION,
                build: "b1".into(),
            },
            &[],
        )
        .expect("hello");
        let (h, _) = read_frame::<_, FromWorker>(&mut Cursor::new(buf)).expect("read");
        assert_eq!(
            h,
            FromWorker::Hello {
                proto: PROTO_VERSION,
                build: "b1".into(),
            }
        );
        let mut buf = Vec::new();
        write_frame(&mut buf, &ToWorker::Load(spec()), &[]).expect("load");
        let (h, _) = read_frame::<_, ToWorker>(&mut Cursor::new(buf)).expect("read");
        assert_eq!(h, ToWorker::Load(spec()));
    }

    #[test]
    fn worker_text_redacted_in_debug() {
        let f = FromWorker::Failed {
            job_id: None,
            code: ErrorCode::Internal,
            message: WorkerText::new("my secret dictation"),
        };
        let shown = format!("{f:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("19 chars"), "{shown}");
    }

    #[test]
    fn encode_header_matches_write_frame() {
        let msg = ToWorker::Transcribe {
            job_id: id_from_parts(1, [0; 10]),
            opts: opts(),
            payload_len: 4,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg, &[1, 2, 3, 4]).expect("write");
        let mut expected = encode_header(&msg).expect("encode");
        expected.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(buf, expected);
        let len = u32::from_le_bytes(buf[..4].try_into().expect("4"));
        let n = check_header_len(len).expect("len ok");
        let parsed: ToWorker = parse_header(&buf[4..4 + n]).expect("parse");
        assert_eq!(parsed, msg);
        assert!(matches!(
            check_header_len(MAX_HEADER_BYTES + 1),
            Err(FrameError::TooLarge)
        ));
    }

    #[test]
    fn header_limit_allows_200_escaped_hints() {
        let hints = vec!["\u{1}".repeat(64); 200];
        let msg = ToWorker::Transcribe {
            job_id: id_from_parts(1, [0; 10]),
            opts: JobOptions {
                lang: Some("en".into()),
                hints,
                trim_silence: true,
            },
            payload_len: 0,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg, &[]).expect("a full hint list fits in one header");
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
                ..Default::default()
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
        write_frame(&mut buf, &ToWorker::Load(spec()), &[]).expect("two");
        let mut r = Cursor::new(buf);
        let (a, _): (ToWorker, _) = read_frame(&mut r).expect("a");
        let (b, _): (ToWorker, _) = read_frame(&mut r).expect("b");
        assert_eq!(a, ToWorker::Shutdown);
        assert_eq!(b, ToWorker::Load(spec()));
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
        let mut buf = (MAX_HEADER_BYTES + 1).to_le_bytes().to_vec();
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

    #[test]
    fn proto_version_is_four() {
        assert_eq!(PROTO_VERSION, 4);
    }

    #[test]
    fn memory_frames_round_trip() {
        let msg = FromWorker::Memory {
            gpu_bytes: 731_357_568,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg, &[]).expect("write");
        let (back, payload): (FromWorker, Vec<u8>) =
            read_frame(&mut Cursor::new(buf)).expect("read");
        assert_eq!(back, msg);
        assert!(payload.is_empty());
    }

    #[test]
    fn live_frames_round_trip() {
        let id = id_from_parts(5, [3; 10]);
        let samples: Vec<i16> = vec![5, -5, i16::MAX];
        let payload = samples_to_bytes(&samples);
        let to = [
            ToWorker::LiveBegin {
                job_id: id.clone(),
                opts: opts(),
            },
            ToWorker::LiveFeed {
                job_id: id.clone(),
                payload_len: payload.len() as u64,
            },
            ToWorker::LiveFinish { job_id: id.clone() },
            ToWorker::LiveCancel { job_id: id.clone() },
            ToWorker::Cancel { job_id: id.clone() },
        ];
        let mut buf = Vec::new();
        for m in &to {
            let p: &[u8] = if m.payload_len() > 0 { &payload } else { &[] };
            write_frame(&mut buf, m, p).expect("write");
        }
        let mut r = Cursor::new(buf);
        for m in &to {
            let (back, got): (ToWorker, Vec<u8>) = read_frame(&mut r).expect("read");
            assert_eq!(&back, m);
            assert_eq!(got.len() as u64, m.payload_len());
        }
        let from = [
            FromWorker::LiveText {
                job_id: id.clone(),
                text: WorkerText::new("hello wor"),
            },
            FromWorker::LiveCancelled { job_id: id },
        ];
        let mut buf = Vec::new();
        for m in &from {
            write_frame(&mut buf, m, &[]).expect("write");
        }
        let mut r = Cursor::new(buf);
        for m in &from {
            let (back, got): (FromWorker, Vec<u8>) = read_frame(&mut r).expect("read");
            assert_eq!(&back, m);
            assert!(got.is_empty());
        }
    }

    #[test]
    fn live_feed_payload_must_match_header() {
        let msg = ToWorker::LiveFeed {
            job_id: id_from_parts(1, [0; 10]),
            payload_len: 4,
        };
        let mut buf = Vec::new();
        assert!(write_frame(&mut buf, &msg, &[0; 2]).is_err());
        let over = ToWorker::LiveFeed {
            job_id: id_from_parts(1, [0; 10]),
            payload_len: MAX_PAYLOAD_BYTES + 1,
        };
        let r: Result<(ToWorker, Vec<u8>), _> = read_frame(&mut Cursor::new(raw_frame(&over, &[])));
        assert!(matches!(r, Err(FrameError::TooLarge)));
    }

    #[test]
    fn live_text_never_shows_in_debug() {
        let id = id_from_parts(5, [3; 10]);
        let text = FromWorker::LiveText {
            job_id: id.clone(),
            text: WorkerText::new("my secret dictation"),
        };
        let shown = format!("{text:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("19 chars"), "{shown}");
        let begin = ToWorker::LiveBegin {
            job_id: id,
            opts: JobOptions {
                lang: Some("secretlang".into()),
                hints: vec!["secrethint".into()],
                trim_silence: false,
            },
        };
        let shown = format!("{begin:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn hello_without_build_reads_as_empty_build() {
        let header = br#"{"type":"hello","proto":1}"#;
        let mut buf = (header.len() as u32).to_le_bytes().to_vec();
        buf.extend_from_slice(header);
        let (h, _) = read_frame::<_, FromWorker>(&mut Cursor::new(buf)).expect("read");
        assert_eq!(
            h,
            FromWorker::Hello {
                proto: 1,
                build: String::new()
            }
        );
    }
}
