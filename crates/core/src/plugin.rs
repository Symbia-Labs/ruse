use crate::layout::Layout;
use crate::param::ParamSet;

/// What the host settled on before processing starts.
#[derive(Clone, Copy, Debug)]
pub struct Setup {
    pub sample_rate: f32,
    pub max_block: usize,
    /// Channels on the main bus.
    pub channels: u32,
}

/// Where the block sits in the host's timeline.
#[derive(Clone, Copy, Debug)]
pub struct ProcessContext {
    pub sample_rate: f32,
    /// The transport's position in samples at the start of the block, when the host has one.
    /// Plugins that must stay locked across instances, such as wow and flutter, read this.
    pub sample_time: Option<f64>,
    pub playing: bool,
    pub tempo_bpm: Option<f64>,
}

impl ProcessContext {
    /// A context with no transport, for offline renders and tests.
    pub fn offline(sample_rate: f32) -> Self {
        ProcessContext {
            sample_rate,
            sample_time: None,
            playing: false,
            tempo_bpm: None,
        }
    }
}

/// What a plugin adds to its format wrapper beyond parameters: state the parameters don't
/// hold, and requests over live control beyond get, set and label. Shared with the wrapper,
/// so every method takes `&self` and may run on any thread but the audio thread.
pub trait Extension: Send + Sync {
    /// Answers a live-control request whose `op` the wrapper doesn't know. None: not mine.
    fn handle(&self, op: &str, request: &crate::value::Json) -> Option<crate::value::Json> {
        let _ = (op, request);
        None
    }

    /// Bytes the host saves with the project, beside the parameters' values.
    fn save(&self) -> Vec<u8> {
        Vec::new()
    }

    /// Restores bytes `save` made. Called before the parameters' values are restored.
    fn load(&self, bytes: &[u8]) -> bool {
        let _ = bytes;
        false
    }

    /// The latency and tail, in samples, as they are now, when they change outside the audio
    /// thread (a plugin host loading a new effect). The wrapper reports these to the host in
    /// place of the values it last read after a render. Any thread.
    fn latency_samples(&self) -> Option<u32> {
        None
    }

    fn tail_samples(&self) -> Option<u32> {
        None
    }

    /// The wrapper hands over a function that tells the host the saved state changed, so a host
    /// that caches the state (Resolve does) reads it again. Call it after a change the host
    /// didn't make, never on the audio thread.
    fn attach(&self, state_changed: Box<dyn Fn() + Send + Sync>) {
        let _ = state_changed;
    }

    /// The host is closing the instance, and its thread is about to wait for the live-control
    /// thread to end. A request that waits for the main thread must give up now.
    fn closing(&self) {}
}

pub trait Plugin: Send {
    fn layout(&self) -> Layout;

    fn params(&self) -> &ParamSet;

    /// Called on a non-audio thread before processing starts. Allocate here.
    fn prepare(&mut self, setup: &Setup);

    fn latency_samples(&self) -> u32 {
        0
    }

    fn tail_samples(&self) -> u32 {
        0
    }

    /// Called on the audio thread, in place, with one slice per channel of the main bus.
    /// Must not allocate, lock, or block. An instrument's slices start silent.
    fn process(&mut self, channels: &mut [&mut [f32]], ctx: &ProcessContext);

    /// What a host calls instead of `process` when the layout has a sidechain, a second input bus: `sidechain`
    /// holds one slice per channel of it, as long as the main slices. When the host has nothing connected to the
    /// sidechain the slices are silent, and a host that knows of no sidechain passes none. A plugin with a
    /// sidechain implements this, and the rest keep the default, which ignores the sidechain.
    fn process_with_sidechain(&mut self, channels: &mut [&mut [f32]], sidechain: &[&[f32]], ctx: &ProcessContext) {
        let _ = sidechain;
        self.process(channels, ctx)
    }

    /// True for an instrument: it has no audio input and plays the MIDI it is sent.
    /// Its layout declares output buses only.
    fn is_instrument(&self) -> bool {
        false
    }

    /// One MIDI message for an instrument, `offset` frames into the next block. Called on
    /// the audio thread just before `process`, in the order the host sent them.
    fn midi(&mut self, _status: u8, _data1: u8, _data2: u8, _offset: u32) {}

    /// State and requests beyond the parameters (see `Extension`). Most plugins have none.
    fn extension(&self) -> Option<std::sync::Arc<dyn Extension>> {
        None
    }
}
