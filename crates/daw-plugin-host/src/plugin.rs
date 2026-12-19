//! What the host needs from a loaded plugin, whatever its format.

use daw_plugin_ipc::protocol::{Event, LoadedPlugin, ParamInfo};
use daw_plugin_ipc::{ShmEvent, Transport};
use raw_window_handle::RawWindowHandle;

/// One block of audio for the plugin.
pub struct AudioIo<'a> {
    pub input: [&'a [f32]; 2],
    pub output: [&'a mut [f32]; 2],
    pub events: &'a [ShmEvent],
    pub transport: &'a Transport,
    /// Rendering faster than real time (VST3 tells the plugin).
    #[cfg_attr(not(has_vst3), allow(dead_code))]
    pub offline: bool,
}

/// How the plugin wants its editor shown.
pub enum EditorPlan {
    /// The plugin opened its own window.
    Floating,
    /// Embed it in a window of this size: logical points on macOS,
    /// physical pixels elsewhere.
    Embedded {
        width: u32,
        height: u32,
        resizable: bool,
    },
}

/// Things the plugin asked for that the main loop acts on.
pub enum MainRequest {
    Event(Event),
    /// Resize the editor window (same units as [`EditorPlan::Embedded`]).
    ResizeEditor(u32, u32),
    /// The plugin closed its floating editor.
    EditorGone,
}

/// A loaded plugin. Methods say which thread may call them; the host's
/// main thread and audio thread share one instance.
pub trait HostedPlugin: Send + Sync {
    fn loaded(&self) -> LoadedPlugin;

    /// Main thread.
    fn params(&self) -> Vec<ParamInfo>;

    /// Any thread. Applied at the next block or flush.
    fn queue_params(&self, values: &[(u32, f64)]);

    /// Main thread.
    fn save_state(&self) -> Result<Vec<u8>, String>;

    /// Main thread.
    fn load_state(&self, data: &[u8]) -> Result<(), String>;

    /// Main thread. Creates the editor; `None` if the plugin has none.
    fn create_editor(&self, title: &str, scale: f64) -> Result<Option<EditorPlan>, String>;

    /// Main thread. Puts a created editor into `parent` and shows it.
    fn attach_editor(&self, parent: RawWindowHandle) -> Result<(), String>;

    /// Main thread. The window was resized by the user; returns the size
    /// the plugin accepted.
    fn editor_resized(&self, width: u32, height: u32) -> (u32, u32);

    /// Main thread.
    fn close_editor(&self);

    /// Main thread, about 60 times a second: run callbacks and timers the
    /// plugin asked for and collect what it reported.
    fn idle(&self) -> Vec<MainRequest>;

    /// Audio thread.
    fn process(&self, io: AudioIo<'_>);

    /// Audio thread, when woken without a block: apply queued parameters.
    fn flush(&self);

    /// Audio thread, last call there.
    fn stop_processing(&self);

    /// Latency in frames.
    fn latency(&self) -> u32;
}
