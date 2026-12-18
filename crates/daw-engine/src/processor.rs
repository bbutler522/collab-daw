//! The insert-effect extension point.
//!
//! Every per-track effect, whether built in or a hosted VST3/CLAP plugin, will
//! implement [`Processor`]. Milestone 1 ships no effects; the trait exists so
//! the renderer's per-track signal path already has the shape plugins need:
//! render clips into a scratch buffer, run the insert chain over it in place,
//! then apply fader and pan and sum into the master bus.
//!
//! Plugin instances are long-lived and stateful (reverb tails, UI state), so
//! they will be owned by the engine and keyed by the insert's id in the
//! project document, not rebuilt every time the arrangement is recompiled.
//! Hosting will happen out of process eventually so a crashing plugin cannot
//! take the session down.

/// A block of planar stereo audio processed in place.
pub struct AudioBlock<'a> {
    pub left: &'a mut [f32],
    pub right: &'a mut [f32],
    pub sample_rate: u32,
}

pub trait Processor: Send {
    /// Called on the audio thread. Must not allocate, lock or block.
    fn process(&mut self, block: &mut AudioBlock<'_>);

    /// Latency the processor adds, for plugin delay compensation.
    fn latency_frames(&self) -> u32 {
        0
    }

    /// Clears internal state (delay lines, envelopes) on transport jumps.
    fn reset(&mut self) {}
}
