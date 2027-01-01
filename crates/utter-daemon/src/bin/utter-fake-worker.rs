//! A worker with a fake engine, for tests only. It is never installed: `just install`
//! installs the `utter` binary alone, which contains no fake code.
//!
//! Behaviour is chosen by the test:
//! - the model file name: `fail-load`, `crash-load`, `hang-load`, `slow-load-<ms>`,
//!   `cpu-backend` (reports the CPU; otherwise the GPU), `gpu-<mb>` (reports that much
//!   graphics memory);
//! - the audio: when the first sample is `0x7FAE`, the second picks a command
//!   (1 exit, 2 hang, 3 sleep `arg * 10` ms, 4 bad audio, 5 print to stdout,
//!   6 allocate and keep `arg` MB, 7 start a `sleep` helper process and answer its pid,
//!   8 answer the names of its environment variables, 9 answer text marked incomplete,
//!   10 sleep `arg * 10` ms, then answer "word" once per second of audio, 11 answer the
//!   wrong words),
//!   where `arg` is the third sample;
//! - live jobs: the text is "N samples", N growing with the audio fed so far, and the
//!   final transcript is the same. A fed chunk that starts with `0x7FAE` runs a command
//!   like the audio does: 1 exit, 2 hang, 3 sleep `arg * 10` ms (then go on), 4 fail the
//!   job with bad audio. A model file name containing `streaming` reports that it
//!   supports streaming (the fake runs live jobs with any model);
//! - a load spec with a `vad_path` acts as if a silence detector were installed;
//! - `--hello-proto N` announces another protocol version, `--hello-build B` another build;
//! - `--print-on-start` prints to stdout while the engine is constructed;
//! - `--garbage-hello` sends bytes that are not a frame before anything else.

use std::process::ExitCode;
use std::time::Duration;

use utter_daemon::worker::{PROTO_VERSION, worker_main_as};
use utter_engine::{
    Engine, EngineError, EngineInfo, JobOptions, LiveEnd, LiveInput, LiveIo, LoadSpec, Transcript,
    WorkerText,
};

/// First sample of an audio command.
const MAGIC: i16 = 0x7FAE;
/// How long "hang" lasts, so a failed test leaves no process behind for long.
const HANG: Duration = Duration::from_secs(600);
/// The exit code of a simulated crash.
const CRASH_EXIT: i32 = 70;

/// The graphics memory the model holds (`gpu-<mb>` in its name), in bytes.
static GPU: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn gpu_now() -> Option<u64> {
    match GPU.load(std::sync::atomic::Ordering::SeqCst) {
        0 => None,
        bytes => Some(bytes),
    }
}

#[derive(Debug, Default)]
struct FakeEngine {
    model: Option<utter_engine::ModelId>,
    vad: bool,
    held: Vec<Vec<u8>>,
}

impl FakeEngine {
    fn new(print_on_start: bool) -> FakeEngine {
        if print_on_start {
            println!("engine banner printed while starting");
        }
        FakeEngine::default()
    }
}

impl Engine for FakeEngine {
    fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError> {
        let name = spec
            .model_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.contains("fail-load") {
            return Err(EngineError::Load(WorkerText::new("fake load failure")));
        }
        if name.contains("crash-load") {
            std::process::exit(CRASH_EXIT);
        }
        if name.contains("hang-load") {
            std::thread::sleep(HANG);
        }
        if let Some(ms) = name
            .split("slow-load-")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|digits| digits.parse::<u64>().ok())
        {
            std::thread::sleep(Duration::from_millis(ms));
        }
        self.model = Some(spec.model_id.clone());
        self.vad = spec.vad_path.is_some();
        let gpu_mb = name
            .split("gpu-")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|digits| digits.parse::<u64>().ok())
            .unwrap_or(0);
        GPU.store(gpu_mb << 20, std::sync::atomic::Ordering::SeqCst);
        Ok(EngineInfo {
            model_id: spec.model_id.clone(),
            languages: vec!["en".into()],
            supports_hints: true,
            supports_streaming: name.contains("streaming"),
            backend: if name.contains("no-backend") {
                None
            } else if name.contains("cpu-backend") {
                Some(utter_core::types::Backend::Cpu)
            } else {
                Some(utter_core::types::Backend::Gpu)
            },
        })
    }

    fn transcribe_until(
        &mut self,
        samples: &[i16],
        opts: &JobOptions,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Transcript, EngineError> {
        if let [MAGIC, command, rest @ ..] = samples {
            let arg = u64::try_from(rest.first().copied().unwrap_or(0)).unwrap_or(0);
            match command {
                1 => std::process::exit(CRASH_EXIT),
                2 => std::thread::sleep(HANG),
                3 => {
                    let until = std::time::Instant::now() + Duration::from_millis(arg * 10);
                    while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
                        if stopped() {
                            return Err(EngineError::Stopped(WorkerText::new("stopped")));
                        }
                        std::thread::sleep(left.min(Duration::from_millis(20)));
                    }
                }
                4 => return Err(EngineError::BadAudio(WorkerText::new("fake bad audio"))),
                5 => println!("noise the engine prints on stdout"),
                7 => {
                    let helper = std::process::Command::new("/bin/sleep")
                        .arg("600")
                        .spawn()
                        .map_err(|e| EngineError::Internal(WorkerText::new(e.to_string())))?;
                    return Ok(text(format!("helper {}", helper.id())));
                }
                10 => {
                    std::thread::sleep(Duration::from_millis(arg * 10));
                    let seconds = samples.len() / 16_000;
                    return Ok(text(vec!["word"; seconds].join(" ")));
                }
                11 => return Ok(text("nothing like the clip".into())),
                9 => {
                    return Ok(Transcript {
                        incomplete: true,
                        // Of a 100 ms recording. Only the second and the last make sense.
                        gaps: [
                            (9, 3),
                            (20, 50),
                            (40, 60),
                            (70, 101),
                            (0, u64::MAX),
                            (50, 100),
                        ]
                        .map(|(start_ms, end_ms)| utter_core::types::Gap { start_ms, end_ms })
                        .to_vec(),
                        ..text("the first part only".into())
                    });
                }
                8 => {
                    let mut names: Vec<String> = std::env::vars_os()
                        .map(|(k, _)| k.to_string_lossy().into_owned())
                        .collect();
                    names.sort();
                    return Ok(text(names.join(",")));
                }
                6 => {
                    let mut block = vec![0u8; usize::try_from(arg).unwrap_or(0) * 1_048_576];
                    for byte in block.iter_mut().step_by(4096) {
                        *byte = 1;
                    }
                    self.held.push(block);
                }
                _ => {}
            }
        }
        let ms = samples.len() as u64 * 1000 / 16_000;
        Ok(Transcript {
            hints_used: !opts.hints.is_empty(),
            speech_ms: (opts.trim_silence && self.vad).then_some(ms),
            ..text(format!("fake transcript of {ms} ms"))
        })
    }

    fn live(&mut self, _: &JobOptions, io: &mut dyn LiveIo) -> Result<LiveEnd, EngineError> {
        let mut fed = 0usize;
        loop {
            match io.next()? {
                LiveInput::Audio(samples) => {
                    if let [MAGIC, command, rest @ ..] = samples.as_slice() {
                        let arg = u64::try_from(rest.first().copied().unwrap_or(0)).unwrap_or(0);
                        match command {
                            1 => std::process::exit(CRASH_EXIT),
                            2 => std::thread::sleep(HANG),
                            3 => std::thread::sleep(Duration::from_millis(arg * 10)),
                            4 => {
                                return Err(EngineError::BadAudio(WorkerText::new(
                                    "fake live failure",
                                )));
                            }
                            _ => {}
                        }
                    }
                    fed += samples.len();
                    io.text(&format!("{fed} samples"));
                }
                LiveInput::Finish => return Ok(LiveEnd::Finished(text(format!("{fed} samples")))),
                LiveInput::Cancel => return Ok(LiveEnd::Cancelled),
            }
        }
    }

    fn gpu_reader(&self) -> fn() -> Option<u64> {
        gpu_now
    }
    fn unload(&mut self) {
        self.model = None;
        self.held.clear();
    }
}

fn text(raw: String) -> Transcript {
    Transcript {
        raw,
        lang: "en".into(),
        hints_used: false,
        ..Default::default()
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let proto = args
        .iter()
        .position(|a| a == "--hello-proto")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(PROTO_VERSION);
    if args.iter().any(|a| a == "--garbage-hello") {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = out.write_all(&[3, 0, 0, 0, b'x', b'y', b'z']);
        let _ = out.flush();
    }
    let build = args
        .iter()
        .position(|a| a == "--hello-build")
        .and_then(|i| args.get(i + 1))
        .map_or(utter_core::BUILD_ID, String::as_str);
    let print_on_start = args.iter().any(|a| a == "--print-on-start");
    worker_main_as(|| FakeEngine::new(print_on_start), proto, build)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn spec(file: &str) -> LoadSpec {
        LoadSpec {
            model_id: "m".parse().expect("m"),
            model_path: format!("/models/{file}").into(),
            vad_path: None,
            model_check: None,
            vad_check: None,
            on_cpu: false,
        }
    }

    fn run(engine: &mut FakeEngine, samples: &[i16]) -> Result<Transcript, EngineError> {
        engine.transcribe(samples, &JobOptions::default())
    }

    #[test]
    fn plain_audio_text() {
        let mut e = FakeEngine::default();
        e.load(&spec("ok.gguf")).expect("load");
        assert_eq!(
            run(&mut e, &[0; 16_000]).expect("ok").raw,
            "fake transcript of 1000 ms"
        );
    }

    /// Feeds the fake a fixed list of inputs; collects the texts it reports.
    struct Script {
        inputs: std::vec::IntoIter<LiveInput>,
        texts: Vec<String>,
    }

    impl LiveIo for Script {
        fn next(&mut self) -> Result<LiveInput, EngineError> {
            Ok(self.inputs.next().unwrap_or(LiveInput::Cancel))
        }
        fn text(&mut self, text: &str) {
            self.texts.push(text.to_owned());
        }
    }

    fn live(inputs: Vec<LiveInput>) -> (Result<LiveEnd, EngineError>, Vec<String>) {
        let mut io = Script {
            inputs: inputs.into_iter(),
            texts: Vec::new(),
        };
        let r = FakeEngine::default().live(&JobOptions::default(), &mut io);
        (r, io.texts)
    }

    #[test]
    fn live_text_grows_and_finish_returns_it() {
        let (r, texts) = live(vec![
            LiveInput::Audio(vec![0; 1600]),
            LiveInput::Audio(vec![0; 1600]),
            LiveInput::Finish,
        ]);
        assert_eq!(texts, ["1600 samples", "3200 samples"]);
        assert_eq!(
            r.expect("ok"),
            LiveEnd::Finished(text("3200 samples".into()))
        );
    }

    #[test]
    fn live_cancel_and_failure_command() {
        let (r, _) = live(vec![LiveInput::Audio(vec![0; 4]), LiveInput::Cancel]);
        assert_eq!(r.expect("ok"), LiveEnd::Cancelled);
        let (r, texts) = live(vec![
            LiveInput::Audio(vec![0; 4]),
            LiveInput::Audio(vec![MAGIC, 4]),
            LiveInput::Audio(vec![0; 4]),
        ]);
        assert!(matches!(r, Err(EngineError::BadAudio(_))));
        assert_eq!(texts, ["4 samples"]);
    }

    #[test]
    fn streaming_model_name_reports_streaming() {
        let mut e = FakeEngine::default();
        assert!(
            e.load(&spec("a-streaming.gguf"))
                .expect("l")
                .supports_streaming
        );
        assert!(!e.load(&spec("a.gguf")).expect("l").supports_streaming);
    }

    #[test]
    fn slow_command_sleeps() {
        let mut e = FakeEngine::default();
        let start = Instant::now();
        run(&mut e, &[MAGIC, 3, 5]).expect("ok");
        assert!(start.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn bad_audio_command() {
        let mut e = FakeEngine::default();
        assert!(matches!(
            run(&mut e, &[MAGIC, 4]),
            Err(EngineError::BadAudio(_))
        ));
    }

    #[test]
    fn leak_command_allocates() {
        let mut e = FakeEngine::default();
        run(&mut e, &[MAGIC, 6, 2]).expect("ok");
        assert_eq!(e.held.iter().map(Vec::len).sum::<usize>(), 2 * 1_048_576);
    }

    #[test]
    fn fail_load_by_name() {
        let mut e = FakeEngine::default();
        assert!(matches!(
            e.load(&spec("x-fail-load.gguf")),
            Err(EngineError::Load(_))
        ));
    }

    #[test]
    fn slow_load_by_name() {
        let mut e = FakeEngine::default();
        let start = Instant::now();
        e.load(&spec("slow-load-60.gguf")).expect("load");
        assert!(start.elapsed() >= Duration::from_millis(60));
    }
}
