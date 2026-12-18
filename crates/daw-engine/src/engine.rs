//! The control-thread half of the engine.

use crate::arrangement::Arrangement;
use crate::decode::{self, DecodeError};
use crate::renderer::{Command, Renderer, Shared, TransportState};
use crate::{AudioData, Peaks};
use daw_model::{Asset, Project};
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

const QUEUE_DEPTH: usize = 256;
/// Source frames summarised by each waveform peak.
pub const SAMPLES_PER_PEAK: u32 = 256;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("the audio thread is not keeping up with commands")]
    QueueFull,
}

/// A decoded file ready to be inserted into the engine. Produced off the
/// engine lock because decoding a long file takes a while.
pub struct PreparedAsset {
    /// Metadata for the project document.
    pub asset: Asset,
    /// Audio resampled to the engine rate.
    pub audio: Arc<AudioData>,
    pub peaks: Peaks,
}

pub struct Engine {
    sample_rate: u32,
    commands: Producer<Command>,
    garbage: Consumer<Box<Arrangement>>,
    shared: Arc<Shared>,
    assets: HashMap<String, Arc<AudioData>>,
    /// The most recent project, so newly loaded assets can be compiled in.
    project: Option<Project>,
}

impl Engine {
    /// Creates the engine and the renderer to run on the audio thread.
    pub fn new(sample_rate: u32) -> (Self, Renderer) {
        let (cmd_tx, cmd_rx) = RingBuffer::new(QUEUE_DEPTH);
        let (gc_tx, gc_rx) = RingBuffer::new(QUEUE_DEPTH);
        let shared = Arc::new(Shared::new());
        let renderer = Renderer::new(cmd_rx, gc_tx, Arc::clone(&shared), sample_rate);
        let engine = Self {
            sample_rate,
            commands: cmd_tx,
            garbage: gc_rx,
            shared,
            assets: HashMap::new(),
            project: None,
        };
        (engine, renderer)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Hashes, decodes and resamples a file, and computes its waveform.
    /// Call without holding the engine lock.
    pub fn prepare_asset(path: &Path, engine_rate: u32) -> Result<PreparedAsset, EngineError> {
        let sha256 = decode::hash_file(path).map_err(DecodeError::from)?;
        let native = decode::decode_file(path)?;
        let asset = Asset {
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| sha256.clone()),
            sha256,
            duration_samples: native.frames() as u64,
            sample_rate: native.sample_rate,
            channels: native.num_channels() as u16,
            storage_key: path.to_string_lossy().into_owned(),
        };
        let audio = Arc::new(native.resampled(engine_rate));
        let peaks = Peaks::compute(&audio, SAMPLES_PER_PEAK);
        Ok(PreparedAsset {
            asset,
            audio,
            peaks,
        })
    }

    pub fn has_asset(&self, id: &str) -> bool {
        self.assets.contains_key(id)
    }

    /// Adds decoded audio under its asset id and recompiles, so clips that
    /// were waiting for this file start sounding.
    pub fn insert_asset(&mut self, id: String, audio: Arc<AudioData>) {
        self.assets.insert(id, audio);
        if let Some(project) = self.project.take() {
            // Can only fail if the queue is full; the next edit retries.
            let _ = self.set_project(&project);
        }
    }

    /// Compiles the project and hands it to the audio thread.
    pub fn set_project(&mut self, project: &Project) -> Result<(), EngineError> {
        self.collect_garbage();
        let arrangement = Arrangement::compile(project, &self.assets, self.sample_rate);
        self.project = Some(project.clone());
        self.send(Command::SetArrangement(Box::new(arrangement)))
    }

    pub fn play(&mut self) -> Result<(), EngineError> {
        self.send(Command::Play)
    }

    pub fn pause(&mut self) -> Result<(), EngineError> {
        self.send(Command::Pause)
    }

    pub fn seek_seconds(&mut self, seconds: f64) -> Result<(), EngineError> {
        let frame = (seconds.max(0.0) * f64::from(self.sample_rate)).round() as u64;
        self.seek_frames(frame)
    }

    pub fn seek_frames(&mut self, frame: u64) -> Result<(), EngineError> {
        self.send(Command::Seek(frame))
    }

    pub fn transport(&self) -> TransportState {
        self.shared.snapshot(self.sample_rate)
    }

    /// Frees arrangements the audio thread has finished with.
    pub fn collect_garbage(&mut self) {
        while self.garbage.pop().is_ok() {}
    }

    #[cfg(test)]
    pub(crate) fn pending_garbage(&self) -> usize {
        self.garbage.slots()
    }

    fn send(&mut self, cmd: Command) -> Result<(), EngineError> {
        self.commands.push(cmd).map_err(|_| EngineError::QueueFull)
    }
}
