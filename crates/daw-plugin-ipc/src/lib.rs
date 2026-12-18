//! The app side of plugin hosting.
//!
//! Third-party plugins never run inside the app. Each plugin instance lives
//! in its own `collab-daw-plugin-host` process (`crates/daw-plugin-host`),
//! so a plugin that crashes or hangs costs that one slot, not the session.
//!
//! Two channels connect the app to a host:
//!
//! * **Control**: newline-delimited JSON over the child's stdin and stdout
//!   ([`protocol`]). Loading, parameters, state, editor windows. Never used
//!   on the audio thread.
//! * **Audio**: a shared-memory block ([`shm`]) holding one block of audio
//!   in and out, note events and transport, plus a named semaphore
//!   ([`signal`]) that wakes the host. The audio thread writes its input,
//!   bumps a sequence number, posts the semaphore and spins until the host
//!   publishes the same sequence number back, or the block's deadline
//!   passes ([`client::RtPlugin::process`]).
//!
//! [`scan`] finds plugin files in the standard folders and asks the host
//! binary to describe them, also in a child process, so a plugin that
//! crashes while being scanned is just marked as failed.

pub mod client;
pub mod protocol;
pub mod scan;
pub mod shm;
pub mod signal;
#[doc(hidden)]
pub mod testing;

pub use client::{HostError, HostEvent, HostProcess, RtOutcome, RtPlugin};
pub use protocol::{Event, LoadedPlugin, ParamInfo, PluginFormat, PluginInfo, Reply, Request};
pub use shm::{ShmEvent, Transport, MAX_BLOCK, MAX_EVENTS};

/// File name of the host binary, which ships next to the app's executable.
pub const HOST_BINARY: &str = if cfg!(windows) {
    "collab-daw-plugin-host.exe"
} else {
    "collab-daw-plugin-host"
};

/// Finds the host binary: `COLLAB_DAW_PLUGIN_HOST` if set, else next to the
/// running executable (where both `cargo build` and the app bundle put it),
/// else one directory up (test binaries live in `target/<profile>/deps`).
pub fn find_host_binary() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("COLLAB_DAW_PLUGIN_HOST") {
        let p = std::path::PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join(HOST_BINARY), dir.parent()?.join(HOST_BINARY)]
        .into_iter()
        .find(|p| p.is_file())
}
