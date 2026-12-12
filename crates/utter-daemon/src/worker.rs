//! The worker loop. It runs in a child process started by the daemon, reads requests
//! from stdin and writes replies to stdout as frames (see `utter_core::proto`).

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub use utter_core::proto::PROTO_VERSION;
use utter_core::proto::{
    FrameError, FromWorker, ToWorker, WorkerText, bytes_to_samples, read_frame, write_frame,
};
use utter_engine::{Engine, ErrorCode};

/// Why the worker loop stopped with an error. The process then exits non-zero and the
/// daemon treats it as a crash.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// A request frame could not be read.
    #[error("bad request frame: {0}")]
    Frame(#[from] FrameError),
    /// A reply could not be written.
    #[error("cannot write a reply: {0}")]
    Write(#[source] io::Error),
}

/// Serves requests until `Shutdown` or the end of the input.
pub fn run_worker<E: Engine, R: Read, W: Write>(
    engine: E,
    input: R,
    output: W,
) -> Result<(), WorkerError> {
    run_worker_as(engine, input, output, PROTO_VERSION, utter_core::BUILD_ID)
}

/// [`run_worker`] announcing a chosen protocol version and build (for tests of version
/// mismatch).
#[doc(hidden)]
pub fn run_worker_as<E: Engine, R: Read, W: Write>(
    mut engine: E,
    input: R,
    mut output: W,
    proto: u32,
    build: &str,
) -> Result<(), WorkerError> {
    let mut input = BufReader::new(input);
    send(
        &mut output,
        &FromWorker::Hello {
            proto,
            build: build.to_owned(),
        },
    )?;
    let mut loaded = false;
    loop {
        let (request, payload) = match read_frame::<_, ToWorker>(&mut input) {
            Ok(frame) => frame,
            Err(FrameError::Eof) => break,
            Err(e) => {
                engine.unload();
                return Err(e.into());
            }
        };
        let reply = match request {
            ToWorker::Load(spec) => {
                let start = Instant::now();
                match engine.load(&spec) {
                    Ok(info) => {
                        loaded = true;
                        FromWorker::Loaded {
                            info,
                            load_ms: elapsed_ms(start),
                        }
                    }
                    Err(e) => {
                        loaded = false;
                        FromWorker::Failed {
                            job_id: None,
                            code: e.code(),
                            message: e.text().clone(),
                        }
                    }
                }
            }
            ToWorker::Transcribe { job_id, opts, .. } => {
                let failed = |code, text: &str| FromWorker::Failed {
                    job_id: Some(job_id.clone()),
                    code,
                    message: WorkerText::new(text),
                };
                match (loaded, bytes_to_samples(&payload)) {
                    (false, _) => failed(ErrorCode::NotReady, "no model loaded"),
                    (true, None) => failed(ErrorCode::BadAudio, "odd number of audio bytes"),
                    (true, Some(samples)) => {
                        let start = Instant::now();
                        match engine.transcribe(&samples, &opts) {
                            Ok(transcript) => FromWorker::Done {
                                job_id: job_id.clone(),
                                transcript,
                                compute_ms: elapsed_ms(start),
                            },
                            Err(e) => FromWorker::Failed {
                                job_id: Some(job_id.clone()),
                                code: e.code(),
                                message: e.text().clone(),
                            },
                        }
                    }
                }
            }
            ToWorker::Shutdown => break,
        };
        send(&mut output, &reply)?;
    }
    engine.unload();
    Ok(())
}

/// The worker process's entry point.
///
/// The engine (C and C++ code) may print to stdout, which would corrupt the frames. So
/// stdout is first moved to a private descriptor that carries frames only, and
/// descriptor 1 is pointed at stderr; only then is the engine built (`make_engine`), so
/// nothing it prints while starting can reach the frames. A watchdog ends the process if
/// the daemon dies, so a hung engine never outlives it.
pub fn worker_main<E: Engine>(make_engine: impl FnOnce() -> E) -> ExitCode {
    worker_main_as(make_engine, PROTO_VERSION, utter_core::BUILD_ID)
}

/// [`worker_main`] announcing a chosen protocol version and build (for tests of version
/// mismatch).
#[doc(hidden)]
pub fn worker_main_as<E: Engine>(
    make_engine: impl FnOnce() -> E,
    proto: u32,
    build: &str,
) -> ExitCode {
    let Ok(frames) = rustix::io::fcntl_dupfd_cloexec(io::stdout(), 3) else {
        return ExitCode::from(1);
    };
    if rustix::stdio::dup2_stdout(io::stderr()).is_err() {
        return ExitCode::from(1);
    }
    start_parent_watchdog();
    let output = BufWriter::new(std::fs::File::from(frames));
    let engine = make_engine();
    match run_worker_as(engine, io::stdin().lock(), output, proto, build) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(1),
    }
}

/// Ends the process once its parent changes (the daemon died and the worker was handed
/// to launchd), checking every 2 seconds. It ends with SIGKILL rather than `exit`, so no
/// C++ destructor runs while the engine thread may be stuck.
fn start_parent_watchdog() {
    let parent = rustix::process::getppid();
    if parent.is_none_or(|p| p == rustix::process::Pid::INIT) {
        kill_self();
    }
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(2));
            if rustix::process::getppid() != parent {
                kill_self();
            }
        }
    });
}

fn kill_self() {
    let _ = rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL);
    std::process::exit(1);
}

fn send<W: Write>(output: &mut W, reply: &FromWorker) -> Result<(), WorkerError> {
    write_frame(output, reply, &[]).map_err(WorkerError::Write)
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use utter_core::ids::id_from_parts;
    use utter_core::proto::{FromWorker, ToWorker, read_frame, samples_to_bytes, write_frame};
    use utter_engine::{EngineError, EngineInfo, JobOptions, LoadSpec, Transcript, WorkerText};

    #[derive(Debug, Default)]
    struct TestEngine {
        loaded: bool,
        unloaded: bool,
    }

    impl Engine for TestEngine {
        fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError> {
            self.loaded = true;
            Ok(EngineInfo {
                model_id: spec.model_id.clone(),
                languages: vec!["en".into()],
                supports_hints: false,
                supports_streaming: false,
                backend: None,
            })
        }
        fn transcribe(
            &mut self,
            samples: &[i16],
            _: &JobOptions,
        ) -> Result<Transcript, EngineError> {
            if samples.first() == Some(&-1) {
                return Err(EngineError::BadAudio(WorkerText::new("nope")));
            }
            Ok(Transcript {
                raw: format!("{} samples", samples.len()),
                lang: "en".into(),
                hints_used: false,
                ..Default::default()
            })
        }
        fn unload(&mut self) {
            self.unloaded = true;
        }
    }

    fn spec() -> LoadSpec {
        LoadSpec {
            model_id: "m".parse().expect("m"),
            model_path: "/m.gguf".into(),
            vad_path: None,
            model_check: None,
            vad_check: None,
        }
    }

    fn job(samples: &[i16]) -> (ToWorker, Vec<u8>) {
        let payload = samples_to_bytes(samples);
        (
            ToWorker::Transcribe {
                job_id: id_from_parts(1, [0; 10]),
                opts: JobOptions::default(),
                payload_len: payload.len() as u64,
            },
            payload,
        )
    }

    /// Runs the worker over the given requests and returns its replies.
    fn run(requests: &[(ToWorker, Vec<u8>)]) -> (Result<(), WorkerError>, Vec<FromWorker>) {
        let mut input = Vec::new();
        for (h, p) in requests {
            write_frame(&mut input, h, p).expect("frame");
        }
        let mut output = Vec::new();
        let result = run_worker(TestEngine::default(), Cursor::new(input), &mut output);
        let mut replies = Vec::new();
        let mut r = Cursor::new(output);
        while let Ok((h, _)) = read_frame::<_, FromWorker>(&mut r) {
            replies.push(h);
        }
        (result, replies)
    }

    #[test]
    fn hello_comes_first() {
        let (result, replies) = run(&[]);
        assert!(result.is_ok());
        assert_eq!(
            replies,
            vec![FromWorker::Hello {
                proto: PROTO_VERSION,
                build: utter_core::BUILD_ID.into()
            }]
        );
    }

    #[test]
    fn load_then_transcribe_round_trip() {
        let (result, replies) = run(&[(ToWorker::Load(spec()), vec![]), job(&[1, 2, 3])]);
        assert!(result.is_ok());
        assert!(
            matches!(&replies[1], FromWorker::Loaded { info, .. } if info.model_id.as_str() == "m")
        );
        match &replies[2] {
            FromWorker::Done {
                job_id, transcript, ..
            } => {
                assert_eq!(*job_id, id_from_parts(1, [0; 10]));
                assert_eq!(transcript.raw, "3 samples");
            }
            other => panic!("expected Done, got {other:?}"),
        }
    }

    #[test]
    fn transcribe_before_load_is_not_ready() {
        let (_, replies) = run(&[job(&[1])]);
        assert!(matches!(
            &replies[1],
            FromWorker::Failed {
                job_id: Some(_),
                code: ErrorCode::NotReady,
                ..
            }
        ));
    }

    #[test]
    fn shutdown_and_eof_end_cleanly() {
        let (result, replies) = run(&[
            (ToWorker::Load(spec()), vec![]),
            (ToWorker::Shutdown, vec![]),
            job(&[1]),
        ]);
        assert!(result.is_ok());
        assert_eq!(
            replies.len(),
            2,
            "nothing is read after shutdown: {replies:?}"
        );
    }

    #[test]
    fn bad_frame_is_error() {
        let mut input = 3u32.to_le_bytes().to_vec();
        input.extend_from_slice(b"xyz");
        let result = run_worker(TestEngine::default(), Cursor::new(input), Vec::new());
        assert!(result.is_err());
    }

    #[test]
    fn engine_bad_audio_becomes_failed_with_code() {
        let (_, replies) = run(&[(ToWorker::Load(spec()), vec![]), job(&[-1])]);
        assert!(matches!(
            &replies[2],
            FromWorker::Failed {
                job_id: Some(_),
                code: ErrorCode::BadAudio,
                ..
            }
        ));
    }

    #[test]
    fn odd_payload_is_bad_audio() {
        let (_, replies) = run(&[
            (ToWorker::Load(spec()), vec![]),
            (
                ToWorker::Transcribe {
                    job_id: id_from_parts(1, [0; 10]),
                    opts: JobOptions::default(),
                    payload_len: 3,
                },
                vec![1, 2, 3],
            ),
        ]);
        assert!(matches!(
            &replies[2],
            FromWorker::Failed {
                code: ErrorCode::BadAudio,
                ..
            }
        ));
    }
}
