//! The audio engine.
//!
//! The engine is split along the real-time boundary:
//!
//! * [`Engine`] lives on ordinary threads. It decodes files, owns the asset
//!   pool, compiles the [`daw_model::Project`] into a render-ready
//!   [`Arrangement`] and sends commands to the audio thread.
//! * [`Renderer`] lives on the audio thread. It never allocates, locks or does
//!   I/O; it only drains a lock-free command queue and mixes samples.
//!
//! The two halves talk through `rtrb` single-producer single-consumer ring
//! buffers plus a few atomics for transport state. Replaced arrangements are
//! sent *back* to the control side to be freed, so deallocation never happens
//! on the audio thread either.
//!
//! [`processor::Processor`] is the extension point for track inserts: built-in
//! effects, and hosted VST3 and CLAP plugins ([`plugins`]) behind the same
//! trait. Plugins run in their own processes; see `daw-plugin-ipc`.

pub mod arrangement;
pub mod audio;
pub mod decode;
pub mod dsp;
mod engine;
pub mod export;
pub mod freeze;
pub mod input;
#[cfg(feature = "device")]
pub mod input_device;
pub mod jam_io;
pub mod midi;
#[cfg(feature = "device")]
pub mod midi_input;
#[cfg(test)]
mod mixer_tests;
pub mod null_output;
#[cfg(feature = "device")]
pub mod output;
pub mod peaks;
pub mod plugins;
pub mod processor;
pub mod recorder;
pub mod recording;
pub mod renderer;

pub use arrangement::Arrangement;
pub use audio::AudioData;
pub use engine::{Engine, EngineError, PreparedAsset};
pub use peaks::Peaks;
pub use renderer::{CountIn, MidiEvent, RecordedMidi, Renderer, TransportState};
