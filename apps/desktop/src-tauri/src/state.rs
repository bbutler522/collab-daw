use daw_assets::AssetCache;
use daw_engine::null_output::{start_null_output, NullOutput};
use daw_engine::{Engine, TransportState};
use serde::Serialize;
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

pub struct AppState {
    engine: Mutex<Engine>,
    pub info: AudioInfo,
    /// Audio files on this machine, by SHA-256.
    pub cache: AssetCache,
    _output: Output,
}

impl AppState {
    /// Opens the default audio device, falling back to a silent clock so the
    /// app still works on machines with no output.
    pub fn start(cache: AssetCache) -> Self {
        match daw_engine::output::start_default_output() {
            Ok((engine, handle)) => Self {
                info: AudioInfo {
                    device: Some(handle.device_name.clone()),
                    sample_rate: handle.sample_rate,
                    error: None,
                },
                engine: Mutex::new(engine),
                cache,
                _output: Output::Device(handle),
            },
            Err(e) => {
                log::warn!("no audio output, running silently: {e}");
                let (engine, null) = start_null_output(48_000);
                Self {
                    info: AudioInfo {
                        device: None,
                        sample_rate: 48_000,
                        error: Some(e.to_string()),
                    },
                    engine: Mutex::new(engine),
                    cache,
                    _output: Output::Null(null),
                }
            }
        }
    }

    pub fn engine(&self) -> MutexGuard<'_, Engine> {
        // A panic while holding the lock leaves the engine usable; recover.
        self.engine.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn transport(&self) -> TransportState {
        self.engine().transport()
    }
}
