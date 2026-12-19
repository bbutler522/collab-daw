use daw_assets::AssetCache;
use daw_engine::input_device::InputHandle;
use daw_engine::midi_input::{MidiInputHandle, MidiInputInfo};
use daw_engine::null_output::{start_null_output, NullOutput};
use daw_engine::recorder::Recorder;
use daw_engine::{Engine, TransportState};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// Keeps whichever output is driving the engine alive (held, never read).
#[allow(dead_code)]
enum Output {
    Device(daw_engine::output::OutputHandle),
    Null(NullOutput),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioInfo {
    pub device: Option<String>,
    pub sample_rate: u32,
    pub error: Option<String>,
}

/// The input that's open, as the UI sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputStatus {
    pub id: String,
    pub name: String,
    pub channels: u16,
}

/// What a take records onto: a track, and which input channels.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeTarget {
    pub track_id: String,
    /// Zero-based input channels: one for mono, two for stereo.
    pub channels: Vec<usize>,
    /// File name for the take, e.g. "Vocals take 3.flac".
    pub name: String,
}

/// A take in progress.
pub struct ActiveTake {
    pub started_before: u64,
    /// Raw input being recorded, when any audio track is armed.
    pub raw_path: Option<PathBuf>,
    pub targets: Vec<TakeTarget>,
    /// Instrument tracks recording live MIDI.
    pub midi_targets: Vec<String>,
    pub offset_ms: f64,
}

pub struct Input {
    /// Keeps the stream open (held, never read).
    pub _handle: InputHandle,
    pub status: InputStatus,
}

/// Everything sent with each transport event.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportEvent {
    #[serde(flatten)]
    pub transport: TransportState,
    pub input_peak_l: f32,
    pub input_peak_r: f32,
    /// Output plus input latency the devices report.
    pub latency_ms: f64,
    /// Peak level per track id (and `master`) since the last event.
    pub meters: std::collections::HashMap<String, f32>,
}

pub struct AppState {
    engine: Mutex<Engine>,
    pub info: AudioInfo,
    /// Audio files on this machine, by SHA-256.
    pub cache: AssetCache,
    /// Raw takes while recording, and FLAC files before they enter the cache.
    pub takes_dir: PathBuf,
    pub recorder: Recorder,
    pub input: Mutex<Option<Input>>,
    pub take: Mutex<Option<ActiveTake>>,
    pub midi_input: Mutex<Option<MidiInputHandle>>,
    /// Plugin scanning; the engine hosts the plugins themselves.
    pub plugins: crate::plugins::Plugins,
    _output: Output,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding a lock leaves the data usable; recover.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl AppState {
    /// Opens the default audio device, falling back to a silent clock so the
    /// app still works on machines with no output.
    pub fn start(cache: AssetCache, takes_dir: PathBuf, plugins: crate::plugins::Plugins) -> Self {
        let (engine, info, output) = match daw_engine::output::start_default_output() {
            Ok((engine, handle)) => (
                engine,
                AudioInfo {
                    device: Some(handle.device_name.clone()),
                    sample_rate: handle.sample_rate,
                    error: None,
                },
                Output::Device(handle),
            ),
            Err(e) => {
                log::warn!("no audio output, running silently: {e}");
                let (engine, null) = start_null_output(48_000);
                (
                    engine,
                    AudioInfo {
                        device: None,
                        sample_rate: 48_000,
                        error: Some(e.to_string()),
                    },
                    Output::Null(null),
                )
            }
        };
        Self {
            engine: Mutex::new(engine),
            info,
            cache,
            takes_dir,
            recorder: Recorder::spawn(),
            input: Mutex::new(None),
            take: Mutex::new(None),
            midi_input: Mutex::new(None),
            plugins,
            _output: output,
        }
    }

    pub fn engine(&self) -> MutexGuard<'_, Engine> {
        lock(&self.engine)
    }

    pub fn input(&self) -> MutexGuard<'_, Option<Input>> {
        lock(&self.input)
    }

    pub fn take(&self) -> MutexGuard<'_, Option<ActiveTake>> {
        lock(&self.take)
    }

    pub fn midi_input(&self) -> MutexGuard<'_, Option<MidiInputHandle>> {
        lock(&self.midi_input)
    }

    pub fn midi_input_status(&self) -> Option<MidiInputInfo> {
        self.midi_input().as_ref().map(|h| MidiInputInfo {
            id: h.name.clone(),
            name: h.name.clone(),
        })
    }

    pub fn transport(&self) -> TransportEvent {
        let mut engine = self.engine();
        // Keeps the live MIDI queue drained during long takes.
        engine.collect_midi();
        let (input_peak_l, input_peak_r) = engine.input().take_peaks();
        TransportEvent {
            transport: engine.transport(),
            input_peak_l,
            input_peak_r,
            latency_ms: f64::from(engine.measured_latency_frames()) * 1000.0
                / f64::from(self.info.sample_rate),
            meters: engine.meters().into_iter().collect(),
        }
    }
}
