//! The worker loop. It runs in a child process started by the daemon, reads requests
//! from stdin and writes replies to stdout as frames (see `utter_core::proto`).

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use utter_core::ids::TranscriptionId;
pub use utter_core::proto::PROTO_VERSION;
use utter_core::proto::{
    FrameError, FromWorker, ToWorker, WorkerText, bytes_to_samples, read_frame, write_frame,
};
use utter_engine::{Engine, EngineError, ErrorCode, LiveEnd, LiveInput, LiveIo};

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
///
/// Live (streaming) jobs: `LiveBegin` runs the whole job inside one engine call that
/// reads `LiveFeed`, `LiveFinish` and `LiveCancel` frames for its job as it goes. Live
/// frames for any other job, or outside a live job (for example the leftovers of one
/// that failed), are read and ignored without a reply. While a live job runs the worker
/// serves nothing else: a `Load`, `Transcribe`, `Shutdown` or another `LiveBegin`
/// arriving then cancels the live job (`LiveCancelled`) and is served right after. The
/// daemon is expected to hold the worker for the whole recording, so this is a safety
/// net, not a feature. The end of the input mid-stream ends the worker cleanly, with no
/// reply; a broken frame is an error as at any other time.
pub fn run_worker<E: Engine, R: Read, W: Write + Send>(
    engine: E,
    input: R,
    output: W,
) -> Result<(), WorkerError> {
    run_worker_as(
        engine,
        input,
        &|| false,
        output,
        PROTO_VERSION,
        utter_core::BUILD_ID,
    )
}

/// [`run_worker`] announcing a chosen protocol version and build (for tests of version
/// mismatch). `more`: whether `input` has something to read now, or has ended.
#[doc(hidden)]
pub fn run_worker_as<E: Engine, R: Read, W: Write + Send>(
    mut engine: E,
    input: R,
    more: &dyn Fn() -> bool,
    output: W,
    proto: u32,
    build: &str,
) -> Result<(), WorkerError> {
    let gpu = engine.gpu_reader();
    let output = Mutex::new(output);
    let busy = AtomicBool::new(false);
    let ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let reporter = scope.spawn(|| report_memory(&output, &busy, &ended, gpu));
        let wake = || reporter.thread().unpark();
        let worker = Serve {
            output: &output,
            busy: &busy,
            wake: &wake,
            gpu,
        };
        // Stops the reporter however `run` ends, a panic included, so the scope can end.
        let _stop = EndReporter(&ended, &wake);
        worker.run(&mut engine, input, more, proto, build)
    })
}

/// Ends the memory reporter when dropped.
struct EndReporter<'a>(&'a AtomicBool, &'a dyn Fn());

impl Drop for EndReporter<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        (self.1)();
    }
}

/// How often the graphics memory is reported while busy.
const MEMORY_EVERY: Duration = Duration::from_millis(250);

/// Sends [`FromWorker::Memory`] every [`MEMORY_EVERY`] while `busy`, on a thread of its
/// own so a long engine call still reports. Asleep (parked) while idle.
fn report_memory<W: Write>(
    output: &Mutex<W>,
    busy: &AtomicBool,
    ended: &AtomicBool,
    gpu: fn() -> Option<u64>,
) {
    loop {
        if ended.load(Ordering::SeqCst) {
            return;
        }
        if !busy.load(Ordering::SeqCst) {
            std::thread::park();
            continue;
        }
        std::thread::park_timeout(MEMORY_EVERY);
        // Checked while holding the pipe: the main thread marks the job over before it
        // writes the reply and the report after it, so a reading from the job can never
        // land after them.
        let mut out = output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if busy.load(Ordering::SeqCst)
            && !ended.load(Ordering::SeqCst)
            && let Some(gpu_bytes) = gpu()
        {
            // A broken pipe is the main thread's to notice.
            let _ = write_frame(&mut *out, &FromWorker::Memory { gpu_bytes }, &[]);
        }
    }
}

/// The worker's side of the pipe, shared with the memory reporter.
struct Serve<'a, W: Write> {
    output: &'a Mutex<W>,
    busy: &'a AtomicBool,
    wake: &'a dyn Fn(),
    gpu: fn() -> Option<u64>,
}

impl<W: Write> Serve<'_, W> {
    /// Marks a load or a job as running (the reporter reports) or over.
    fn busy(&self, on: bool) {
        self.busy.store(on, Ordering::SeqCst);
        if on {
            (self.wake)();
        }
    }

    /// The graphics memory now, once (after a load or a job).
    fn report(&self) -> Result<(), WorkerError> {
        match (self.gpu)() {
            Some(gpu_bytes) => send(self.output, &FromWorker::Memory { gpu_bytes }),
            None => Ok(()),
        }
    }

    fn run<E: Engine, R: Read>(
        &self,
        engine: &mut E,
        input: R,
        more: &dyn Fn() -> bool,
        proto: u32,
        build: &str,
    ) -> Result<(), WorkerError> {
        let mut input = BufReader::new(input);
        let output = self.output;
        send(
            output,
            &FromWorker::Hello {
                proto,
                build: build.to_owned(),
            },
        )?;
        let mut loaded = false;
        // A request that interrupted a live job, to be served next.
        let mut pending: Option<(ToWorker, Vec<u8>)> = None;
        loop {
            let (request, payload) = match pending.take() {
                Some(frame) => frame,
                None => match read_frame::<_, ToWorker>(&mut input) {
                    Ok(frame) => frame,
                    Err(FrameError::Eof) => break,
                    Err(e) => {
                        engine.unload();
                        return Err(e.into());
                    }
                },
            };
            let reply = match request {
                ToWorker::Load(spec) => {
                    let start = Instant::now();
                    self.busy(true);
                    let loaded_now = engine.load(&spec);
                    self.busy(false);
                    match loaded_now {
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
                            self.busy(true);
                            // While a job runs the daemon sends nothing but its `Cancel`
                            // (read, and passed over, once this job is answered).
                            let stopped = || !input.buffer().is_empty() || more();
                            let result = engine.transcribe_until(&samples, &opts, &stopped);
                            self.busy(false);
                            match result {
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
                ToWorker::LiveBegin { job_id, opts } => {
                    if !loaded {
                        FromWorker::Failed {
                            job_id: Some(job_id),
                            code: ErrorCode::NotReady,
                            message: WorkerText::new("no model loaded"),
                        }
                    } else {
                        let mut io = WorkerLiveIo {
                            input: &mut input,
                            output,
                            job_id: job_id.clone(),
                            last_text: None,
                            finish_at: None,
                            stop: None,
                        };
                        self.busy(true);
                        let outcome = engine.live(&opts, &mut io);
                        self.busy(false);
                        let WorkerLiveIo {
                            finish_at, stop, ..
                        } = io;
                        match stop {
                            Some(Stop::Eof) => break,
                            Some(Stop::Failed(e)) => {
                                engine.unload();
                                return Err(e);
                            }
                            Some(Stop::Request(frame)) => pending = Some(frame),
                            None => {}
                        }
                        live_reply(job_id, outcome, finish_at)
                    }
                }
                // Leftovers of a job that ended (or failed), or frames for another job.
                ToWorker::Cancel { .. }
                | ToWorker::LiveFeed { .. }
                | ToWorker::LiveFinish { .. }
                | ToWorker::LiveCancel { .. } => continue,
                ToWorker::Shutdown => break,
            };
            send(output, &reply)?;
            self.report()?;
        }
        engine.unload();
        Ok(())
    }
}

/// Why a live job's input stopped before its own `LiveFinish` or `LiveCancel`.
enum Stop {
    /// The daemon closed the pipe.
    Eof,
    /// A frame could not be read or a reply could not be written.
    Failed(WorkerError),
    /// Another request arrived; it is served after the live job is cancelled.
    Request((ToWorker, Vec<u8>)),
}

/// The pipe as one live job sees it.
struct WorkerLiveIo<'a, R: Read, W: Write> {
    input: &'a mut BufReader<R>,
    output: &'a Mutex<W>,
    job_id: TranscriptionId,
    /// The last text sent, so a repeat is dropped.
    last_text: Option<String>,
    /// When `LiveFinish` arrived.
    finish_at: Option<Instant>,
    stop: Option<Stop>,
}

impl<R: Read, W: Write> LiveIo for WorkerLiveIo<'_, R, W> {
    fn next(&mut self) -> Result<LiveInput, EngineError> {
        loop {
            if self.stop.is_some() {
                return Ok(LiveInput::Cancel);
            }
            let (request, payload) = match read_frame::<_, ToWorker>(&mut *self.input) {
                Ok(frame) => frame,
                Err(FrameError::Eof) => {
                    self.stop = Some(Stop::Eof);
                    continue;
                }
                Err(e) => {
                    self.stop = Some(Stop::Failed(e.into()));
                    continue;
                }
            };
            match request {
                ToWorker::LiveFeed { job_id, .. } if job_id == self.job_id => {
                    return match bytes_to_samples(&payload) {
                        Some(samples) => Ok(LiveInput::Audio(samples)),
                        None => Err(EngineError::BadAudio(WorkerText::new(
                            "odd number of audio bytes",
                        ))),
                    };
                }
                ToWorker::LiveFinish { job_id } if job_id == self.job_id => {
                    self.finish_at = Some(Instant::now());
                    return Ok(LiveInput::Finish);
                }
                ToWorker::LiveCancel { job_id } if job_id == self.job_id => {
                    return Ok(LiveInput::Cancel);
                }
                ToWorker::Cancel { .. }
                | ToWorker::LiveFeed { .. }
                | ToWorker::LiveFinish { .. }
                | ToWorker::LiveCancel { .. } => {}
                other @ (ToWorker::Load(_)
                | ToWorker::Transcribe { .. }
                | ToWorker::LiveBegin { .. }
                | ToWorker::Shutdown) => {
                    self.stop = Some(Stop::Request((other, payload)));
                }
            }
        }
    }

    fn text(&mut self, text: &str) {
        if self.stop.is_some() || self.last_text.as_deref() == Some(text) {
            return;
        }
        let frame = FromWorker::LiveText {
            job_id: self.job_id.clone(),
            text: WorkerText::new(text),
        };
        match send(self.output, &frame) {
            Ok(()) => self.last_text = Some(text.to_owned()),
            Err(e) => self.stop = Some(Stop::Failed(e)),
        }
    }
}

/// The reply that ends a live job. `compute_ms` is the time from `LiveFinish` arriving
/// to the final transcript (0 if the job ended without one).
fn live_reply(
    job_id: TranscriptionId,
    outcome: Result<LiveEnd, EngineError>,
    finish_at: Option<Instant>,
) -> FromWorker {
    match outcome {
        Ok(LiveEnd::Finished(transcript)) => FromWorker::Done {
            job_id,
            transcript,
            compute_ms: finish_at.map_or(0, elapsed_ms),
        },
        Ok(LiveEnd::Cancelled) => FromWorker::LiveCancelled { job_id },
        Err(e) => FromWorker::Failed {
            job_id: Some(job_id),
            code: e.code(),
            message: e.text().clone(),
        },
    }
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
    match run_worker_as(
        engine,
        io::stdin().lock(),
        &stdin_has_more,
        output,
        proto,
        build,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(1),
    }
}

/// Whether the daemon sent something not read yet, or closed the pipe.
fn stdin_has_more() -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let stdin = io::stdin();
    let at_once = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    poll(&mut [PollFd::new(&stdin, PollFlags::IN)], Some(&at_once)).is_ok_and(|ready| ready > 0)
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

/// Writes one frame, whole, while holding the pipe (the reporter writes too).
fn send<W: Write>(output: &Mutex<W>, reply: &FromWorker) -> Result<(), WorkerError> {
    let mut out = output
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    write_frame(&mut *out, reply, &[]).map_err(WorkerError::Write)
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
    use utter_engine::{
        EngineError, EngineInfo, JobOptions, LiveEnd, LiveInput, LiveIo, LoadSpec, Transcript,
        WorkerText,
    };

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
        fn transcribe_until(
            &mut self,
            samples: &[i16],
            _: &JobOptions,
            _: &dyn Fn() -> bool,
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
        /// Text "N samples" with N growing; a first sample of -1 fails the job. It
        /// reports the text after every chunk, even an empty one that changes nothing.
        fn live(&mut self, _: &JobOptions, io: &mut dyn LiveIo) -> Result<LiveEnd, EngineError> {
            let mut n = 0;
            loop {
                match io.next()? {
                    LiveInput::Audio(samples) => {
                        if samples.first() == Some(&-1) {
                            return Err(EngineError::BadAudio(WorkerText::new("nope")));
                        }
                        n += samples.len();
                        io.text(&format!("{n} samples"));
                    }
                    LiveInput::Finish => {
                        return Ok(LiveEnd::Finished(Transcript {
                            raw: format!("{n} samples"),
                            lang: "en".into(),
                            ..Default::default()
                        }));
                    }
                    LiveInput::Cancel => return Ok(LiveEnd::Cancelled),
                }
            }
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
            on_cpu: false,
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

    /// A [`TestEngine`] that holds 42 MB of graphics memory, and whose jobs with a first
    /// sample of -2 last until that was read three times more (at most 10 s).
    #[derive(Debug, Default)]
    struct GpuEngine(TestEngine);

    static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn forty_two_mb() -> Option<u64> {
        READS.fetch_add(1, Ordering::SeqCst);
        Some(42 << 20)
    }

    impl Engine for GpuEngine {
        fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError> {
            self.0.load(spec)
        }
        fn transcribe_until(
            &mut self,
            s: &[i16],
            o: &JobOptions,
            _: &dyn Fn() -> bool,
        ) -> Result<Transcript, EngineError> {
            if s.first() == Some(&-2) {
                let (enough, start) = (READS.load(Ordering::SeqCst) + 3, Instant::now());
                while READS.load(Ordering::SeqCst) < enough
                    && start.elapsed() < Duration::from_secs(10)
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            self.0.transcribe(s, o)
        }
        fn live(&mut self, o: &JobOptions, io: &mut dyn LiveIo) -> Result<LiveEnd, EngineError> {
            self.0.live(o, io)
        }
        fn unload(&mut self) {
            self.0.unload();
        }
        fn gpu_reader(&self) -> fn() -> Option<u64> {
            forty_two_mb
        }
    }

    #[test]
    fn graphics_memory_is_reported_while_busy_and_after_each_reply() {
        let mut input = Vec::new();
        for (h, p) in [(ToWorker::Load(spec()), vec![]), job(&[-2, 1, 2])] {
            write_frame(&mut input, &h, &p).expect("frame");
        }
        let mut output = Vec::new();
        run_worker(GpuEngine::default(), Cursor::new(input), &mut output).expect("run");
        let mut replies = Vec::new();
        let mut r = Cursor::new(output);
        while let Ok((h, _)) = read_frame::<_, FromWorker>(&mut r) {
            replies.push(h);
        }
        let memory = FromWorker::Memory {
            gpu_bytes: 42 << 20,
        };
        let loaded = replies
            .iter()
            .position(|f| matches!(f, FromWorker::Loaded { .. }));
        let done = replies
            .iter()
            .position(|f| matches!(f, FromWorker::Done { .. }));
        let (loaded, done) = (loaded.expect("loaded"), done.expect("done"));
        assert_eq!(replies[loaded + 1], memory, "once after the load");
        let during = replies[loaded + 2..done]
            .iter()
            .filter(|f| **f == memory)
            .count();
        assert!(during >= 3, "again and again during the job: {during}");
        assert_eq!(replies.get(done + 1), Some(&memory), "once after the job");
        assert_eq!(replies.len(), done + 2, "nothing while idle");
    }

    #[test]
    fn an_engine_panic_mid_job_does_not_leave_the_reporter_running() {
        #[derive(Debug, Default)]
        struct Panics(GpuEngine);
        impl Engine for Panics {
            fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError> {
                self.0.load(spec)
            }
            fn transcribe_until(
                &mut self,
                _: &[i16],
                _: &JobOptions,
                _: &dyn Fn() -> bool,
            ) -> Result<Transcript, EngineError> {
                panic!("engine bug");
            }
            fn live(
                &mut self,
                o: &JobOptions,
                io: &mut dyn LiveIo,
            ) -> Result<LiveEnd, EngineError> {
                self.0.live(o, io)
            }
            fn unload(&mut self) {}
            fn gpu_reader(&self) -> fn() -> Option<u64> {
                // Not `forty_two_mb`: that one's reads are counted by another test.
                || Some(1)
            }
        }
        let mut input = Vec::new();
        for (h, p) in [(ToWorker::Load(spec()), vec![]), job(&[1, 2])] {
            write_frame(&mut input, &h, &p).expect("frame");
        }
        let (done_tx, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_worker(Panics::default(), Cursor::new(input), &mut output)
            }));
            let _ = done_tx.send(r.is_err());
        });
        let panicked = done
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker ends instead of waiting for its reporter");
        assert!(panicked);
    }

    #[test]
    fn an_engine_without_a_reading_sends_no_memory_frames() {
        let (_, replies) = run(&[(ToWorker::Load(spec()), vec![]), job(&[1, 2, 3])]);
        assert!(
            !replies
                .iter()
                .any(|f| matches!(f, FromWorker::Memory { .. }))
        );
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

    /// The job may be over by the time its `Cancel` is read.
    #[test]
    fn a_cancel_for_a_job_that_is_over_changes_nothing() {
        let cancel = (
            ToWorker::Cancel {
                job_id: id_from_parts(1, [0; 10]),
            },
            vec![],
        );
        let load = (ToWorker::Load(spec()), vec![]);
        let (result, replies) = run(&[load, job(&[1]), cancel, job(&[1, 2])]);
        assert!(result.is_ok());
        let texts: Vec<_> = replies
            .iter()
            .filter_map(|r| match r {
                FromWorker::Done { transcript, .. } => Some(transcript.raw.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["1 samples", "2 samples"]);
        assert_eq!(replies.len(), 4, "no reply of its own");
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

    fn jid(n: u64) -> utter_core::ids::TranscriptionId {
        id_from_parts(n, [0; 10])
    }

    fn begin(n: u64) -> (ToWorker, Vec<u8>) {
        (
            ToWorker::LiveBegin {
                job_id: jid(n),
                opts: JobOptions::default(),
            },
            vec![],
        )
    }

    fn feed(n: u64, samples: &[i16]) -> (ToWorker, Vec<u8>) {
        let payload = samples_to_bytes(samples);
        (
            ToWorker::LiveFeed {
                job_id: jid(n),
                payload_len: payload.len() as u64,
            },
            payload,
        )
    }

    fn finish(n: u64) -> (ToWorker, Vec<u8>) {
        (ToWorker::LiveFinish { job_id: jid(n) }, vec![])
    }

    fn cancel(n: u64) -> (ToWorker, Vec<u8>) {
        (ToWorker::LiveCancel { job_id: jid(n) }, vec![])
    }

    fn live_text(n: u64, text: &str) -> FromWorker {
        FromWorker::LiveText {
            job_id: jid(n),
            text: WorkerText::new(text),
        }
    }

    fn load() -> (ToWorker, Vec<u8>) {
        (ToWorker::Load(spec()), vec![])
    }

    #[test]
    fn live_text_is_sent_only_when_it_changes_and_finish_answers_done() {
        let (result, replies) = run(&[
            load(),
            begin(1),
            feed(1, &[1, 2]),
            feed(1, &[]),
            feed(1, &[3]),
            finish(1),
        ]);
        assert!(result.is_ok());
        assert_eq!(replies[2], live_text(1, "2 samples"));
        assert_eq!(replies[3], live_text(1, "3 samples"));
        match &replies[4] {
            FromWorker::Done {
                job_id, transcript, ..
            } => {
                assert_eq!(*job_id, jid(1));
                assert_eq!(transcript.raw, "3 samples");
            }
            other => panic!("expected Done, got {other:?}"),
        }
        assert_eq!(replies.len(), 5, "{replies:?}");
    }

    #[test]
    fn live_cancel_answers_cancelled_and_the_worker_goes_on() {
        let (result, replies) = run(&[load(), begin(1), feed(1, &[1]), cancel(1), job(&[1, 2])]);
        assert!(result.is_ok());
        assert_eq!(replies[2], live_text(1, "1 samples"));
        assert_eq!(replies[3], FromWorker::LiveCancelled { job_id: jid(1) });
        assert!(
            matches!(&replies[4], FromWorker::Done { transcript, .. } if transcript.raw == "2 samples")
        );
    }

    #[test]
    fn live_failure_midway_then_leftover_frames_are_ignored_and_transcribe_works() {
        let (result, replies) = run(&[
            load(),
            begin(1),
            feed(1, &[1]),
            feed(1, &[-1]),
            feed(1, &[2, 3]),
            finish(1),
            cancel(1),
            job(&[1, 2, 3]),
        ]);
        assert!(result.is_ok());
        assert_eq!(replies[2], live_text(1, "1 samples"));
        assert!(matches!(
            &replies[3],
            FromWorker::Failed {
                job_id: Some(id),
                code: ErrorCode::BadAudio,
                ..
            } if *id == jid(1)
        ));
        assert!(
            matches!(&replies[4], FromWorker::Done { transcript, .. } if transcript.raw == "3 samples")
        );
        assert_eq!(replies.len(), 5, "{replies:?}");
    }

    #[test]
    fn odd_live_payload_is_bad_audio() {
        let (result, replies) = run(&[
            load(),
            begin(1),
            (
                ToWorker::LiveFeed {
                    job_id: jid(1),
                    payload_len: 3,
                },
                vec![1, 2, 3],
            ),
            finish(1),
        ]);
        assert!(result.is_ok());
        assert!(matches!(
            &replies[2],
            FromWorker::Failed {
                job_id: Some(_),
                code: ErrorCode::BadAudio,
                ..
            }
        ));
        assert_eq!(replies.len(), 3, "{replies:?}");
    }

    #[test]
    fn live_begin_without_a_model_is_not_ready() {
        let (result, replies) = run(&[begin(1), feed(1, &[1]), finish(1)]);
        assert!(result.is_ok());
        assert!(matches!(
            &replies[1],
            FromWorker::Failed {
                job_id: Some(id),
                code: ErrorCode::NotReady,
                ..
            } if *id == jid(1)
        ));
        assert_eq!(replies.len(), 2, "{replies:?}");
    }

    #[test]
    fn end_of_input_mid_stream_ends_cleanly() {
        let (result, replies) = run(&[load(), begin(1), feed(1, &[1, 2])]);
        assert!(result.is_ok());
        assert_eq!(
            replies.len(),
            3,
            "no reply to a daemon that is gone: {replies:?}"
        );
        assert_eq!(replies[2], live_text(1, "2 samples"));
    }

    #[test]
    fn a_broken_frame_mid_stream_is_an_error() {
        let mut input = Vec::new();
        for (h, p) in [load(), begin(1), feed(1, &[1])] {
            write_frame(&mut input, &h, &p).expect("frame");
        }
        input.extend_from_slice(&3u32.to_le_bytes());
        input.extend_from_slice(b"xyz");
        let result = run_worker(TestEngine::default(), Cursor::new(input), Vec::new());
        assert!(matches!(result, Err(WorkerError::Frame(_))));
    }

    #[test]
    fn live_frames_for_an_unknown_job_get_no_reply() {
        let (result, replies) = run(&[
            load(),
            feed(9, &[1]),
            finish(9),
            cancel(9),
            begin(1),
            feed(2, &[1, 1, 1]),
            finish(2),
            cancel(2),
            feed(1, &[1]),
            finish(1),
        ]);
        assert!(result.is_ok());
        assert_eq!(replies[2], live_text(1, "1 samples"));
        assert!(
            matches!(&replies[3], FromWorker::Done { job_id, transcript, .. }
            if *job_id == jid(1) && transcript.raw == "1 samples")
        );
        assert_eq!(replies.len(), 4, "{replies:?}");
    }

    #[test]
    fn a_transcribe_mid_stream_cancels_the_live_job_and_is_served() {
        let (result, replies) = run(&[load(), begin(1), feed(1, &[1]), job(&[1, 2, 3, 4])]);
        assert!(result.is_ok());
        assert_eq!(replies[3], FromWorker::LiveCancelled { job_id: jid(1) });
        assert!(
            matches!(&replies[4], FromWorker::Done { transcript, .. } if transcript.raw == "4 samples")
        );
    }

    #[test]
    fn a_load_mid_stream_cancels_the_live_job_and_is_served() {
        let (_, replies) = run(&[load(), begin(1), load()]);
        assert_eq!(replies[2], FromWorker::LiveCancelled { job_id: jid(1) });
        assert!(matches!(&replies[3], FromWorker::Loaded { .. }));
    }

    #[test]
    fn a_shutdown_mid_stream_cancels_the_live_job_then_stops() {
        let (result, replies) = run(&[load(), begin(1), (ToWorker::Shutdown, vec![]), job(&[1])]);
        assert!(result.is_ok());
        assert_eq!(
            replies.last(),
            Some(&FromWorker::LiveCancelled { job_id: jid(1) })
        );
        assert_eq!(replies.len(), 3, "{replies:?}");
    }

    #[test]
    fn a_second_live_begin_cancels_the_first_and_starts() {
        let (_, replies) = run(&[
            load(),
            begin(1),
            feed(1, &[1]),
            begin(2),
            feed(2, &[1, 2]),
            finish(2),
        ]);
        assert_eq!(replies[3], FromWorker::LiveCancelled { job_id: jid(1) });
        assert_eq!(replies[4], live_text(2, "2 samples"));
        assert!(matches!(&replies[5], FromWorker::Done { job_id, .. } if *job_id == jid(2)));
    }

    #[test]
    fn live_replies_never_show_text_in_debug() {
        let (_, replies) = run(&[load(), begin(1), feed(1, &[1, 2, 3]), finish(1)]);
        let shown = format!("{replies:?}");
        assert!(!shown.contains("3 samples"), "{shown}");
        assert!(shown.contains("WorkerText([9 chars])"), "{shown}");
    }
}
