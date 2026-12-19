//! The insert-effect extension point.
//!
//! Every insert effect, whether built in (see [`crate::dsp`]) or a hosted
//! VST3/CLAP plugin ([`crate::plugins::PluginFx`]), implements [`Processor`]. The renderer runs each
//! track's chain in place over the track's scratch buffers, then applies
//! fader and pan and sums into a bus or the master.
//!
//! Instances are long-lived and stateful (reverb tails, envelopes). Each
//! compile builds fresh ones, but when the new arrangement reaches the audio
//! thread the renderer moves the running instance with the same insert id
//! across and only applies the new parameters, so editing a project while it
//! plays never cuts a tail. Hosted plugins run in their own processes, so a
//! crashing plugin cannot take the session down.

/// A block of planar stereo audio processed in place.
pub struct AudioBlock<'a> {
    pub left: &'a mut [f32],
    pub right: &'a mut [f32],
    pub sample_rate: u32,
    /// Where the song is, for tempo-synced plugins.
    pub transport: &'a daw_plugin_ipc::Transport,
}

pub trait Processor: Send {
    /// Called on the audio thread. Must not allocate, lock or block.
    fn process(&mut self, block: &mut AudioBlock<'_>);

    /// Latency the processor adds, for plugin delay compensation.
    fn latency_frames(&self) -> u32 {
        0
    }

    /// Clears internal state (delay lines, envelopes).
    fn reset(&mut self) {}

    /// Applies parameter values (in the device's spec order). Called on the
    /// audio thread when an edited arrangement arrives, so it must not
    /// allocate either.
    fn set_params(&mut self, _params: &daw_model::devices::ParamValues) {}

    /// Sets a hosted plugin's parameter for the next block (automation).
    /// Audio thread; must not allocate.
    fn automate(&mut self, _param: u32, _value: f64) {}
}
