//! The engine of the speech worker: the one that the model's file needs.

use crate::tiny_asr::{self, TinyAsr};
use crate::transcribe_cpp::TranscribeCpp;
use crate::{
    Engine, EngineError, EngineInfo, JobOptions, LiveEnd, LiveIo, LoadSpec, Transcript, WorkerText,
};

/// Both engines; at most one holds a model.
#[derive(Debug)]
pub struct Real {
    cpp: TranscribeCpp,
    tiny: TinyAsr,
    /// The model is TinyASR's.
    is_tiny: bool,
}

impl Real {
    /// Nothing loaded.
    #[expect(
        clippy::new_without_default,
        reason = "it also prepares transcribe.cpp, which a default should not"
    )]
    pub fn new() -> Real {
        Real {
            cpp: TranscribeCpp::new(),
            tiny: TinyAsr::default(),
            is_tiny: false,
        }
    }

    fn current(&mut self) -> &mut dyn Engine {
        if self.is_tiny {
            &mut self.tiny
        } else {
            &mut self.cpp
        }
    }
}

impl Engine for Real {
    fn load(&mut self, spec: &LoadSpec) -> Result<EngineInfo, EngineError> {
        self.unload();
        self.is_tiny = spec
            .model_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| EngineError::Load(WorkerText::new("no file name")))?
            .ends_with(tiny_asr::SUFFIX);
        self.current().load(spec)
    }

    fn transcribe_until(
        &mut self,
        samples: &[i16],
        opts: &JobOptions,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Transcript, EngineError> {
        self.current().transcribe_until(samples, opts, stopped)
    }

    fn live(&mut self, opts: &JobOptions, io: &mut dyn LiveIo) -> Result<LiveEnd, EngineError> {
        self.current().live(opts, io)
    }

    fn unload(&mut self) {
        self.cpp.unload();
        self.tiny.unload();
    }

    fn gpu_reader(&self) -> fn() -> Option<u64> {
        // TinyASR uses no graphics memory, and the reader then says so.
        self.cpp.gpu_reader()
    }
}
