//! Runs any RUSE plugin as a WebAssembly module, in a browser's audio worklet or any other host.
//!
//! ```text
//! ruse_web::export_web!(my_plugin::MyPlugin);
//! ```
//!
//! The module imports nothing and exports its `memory` and these functions:
//!
//! | Export | What it does |
//! |---|---|
//! | `ruse_init(rate)` | Starts a fresh instance at a sample rate. Call it before the audio starts |
//! | `ruse_channels()` | How many channels it runs: 2, or 1 for a plugin that takes only one. 0 means it can run neither |
//! | `ruse_describe()` | Writes the parameters as JSON and returns the length in bytes. It allocates, so keep it off the audio callback |
//! | `ruse_text()` | Where that JSON is |
//! | `ruse_set(index, value)` | Sets a parameter by its place in the list. A meter refuses |
//! | `ruse_midi(status, data1, data2, offset)` | One MIDI message, `offset` frames into the next block |
//! | `ruse_channel(n)` | Where channel `n`'s samples are: `MAX_BLOCK` 32-bit floats |
//! | `ruse_process(frames)` | Runs one block, in place, of at most `MAX_BLOCK` frames |
//!
//! An effect reads its input from the channel buffers. An instrument starts each block from silence. `ruse_describe`
//! can grow the memory, which detaches a JavaScript view of it, so make the views again after calling it. There is
//! no sidechain input: a plugin that has one hears silence there.

use ruse_core::{json::describe_params, Plugin, ProcessContext, Setup};

/// The most frames in one call to `ruse_process`.
pub const MAX_BLOCK: usize = 1024;
pub const MAX_CHANNELS: usize = 2;

/// A plugin and the buffers its host reads and writes.
pub struct Instance<P> {
    plugin: P,
    rate: f32,
    position: f64,
    channels: usize,
    audio: [[f32; MAX_BLOCK]; MAX_CHANNELS],
    text: String,
}

impl<P: Plugin + Default> Instance<P> {
    pub fn new(rate: f32) -> Self {
        let mut plugin = P::default();
        let layout = plugin.layout();
        let channels = [2, 1].into_iter().find(|n| layout.accepts_main(*n)).unwrap_or(0);
        if channels > 0 {
            plugin.params().set_channels(channels as usize);
            plugin.prepare(&Setup { sample_rate: rate, max_block: MAX_BLOCK, channels });
        }
        Instance { plugin, rate, position: 0.0, channels: channels as usize, audio: [[0.0; MAX_BLOCK]; MAX_CHANNELS], text: String::new() }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn describe(&mut self) -> usize {
        self.text = describe_params(self.plugin.params());
        self.text.len()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Sets every channel of the parameter at `index`. An index past the end, a meter and a value that isn't a
    /// number change nothing.
    pub fn set(&mut self, index: usize, value: f32) {
        let params = self.plugin.params();
        if index < params.len() && value.is_finite() {
            let _ = params.set_plain(params.at(index).info().id, value);
        }
    }

    pub fn midi(&mut self, status: u32, data1: u32, data2: u32, offset: u32) {
        self.plugin.midi(status as u8, (data1 & 0x7F) as u8, (data2 & 0x7F) as u8, offset.min(MAX_BLOCK as u32 - 1));
    }

    /// The buffer of channel `n`, or of the last channel when there is no such one.
    pub fn channel(&mut self, n: usize) -> &mut [f32; MAX_BLOCK] {
        &mut self.audio[n.min(MAX_CHANNELS - 1)]
    }

    pub fn process(&mut self, frames: usize) {
        let n = frames.min(MAX_BLOCK);
        if self.channels == 0 || n == 0 {
            return;
        }
        let [l, r] = &mut self.audio;
        if self.plugin.is_instrument() {
            l[..n].fill(0.0);
            r[..n].fill(0.0);
        }
        let ctx = ProcessContext { sample_time: Some(self.position), playing: true, ..ProcessContext::offline(self.rate) };
        self.plugin.process_with_sidechain(&mut [&mut l[..n], &mut r[..n]][..self.channels], &[], &ctx);
        self.position += n as f64;
    }
}

/// Exports a plugin from a `cdylib` crate. The plugin needs `Default`, as it does for the other wrappers.
#[macro_export]
macro_rules! export_web {
    ($plugin:ty) => {
        static mut INSTANCE: Option<Box<$crate::Instance<$plugin>>> = None;

        fn instance() -> &'static mut $crate::Instance<$plugin> {
            // SAFETY: one thread runs a WebAssembly module, and no export calls another, so nothing else holds this
            // reference while one of them runs.
            unsafe {
                let slot = &mut *std::ptr::addr_of_mut!(INSTANCE);
                slot.get_or_insert_with(|| Box::new($crate::Instance::new(48_000.0)))
            }
        }

        #[no_mangle]
        pub extern "C" fn ruse_init(rate: f32) {
            // SAFETY: as in `instance`.
            unsafe { *std::ptr::addr_of_mut!(INSTANCE) = Some(Box::new($crate::Instance::new(rate))) }
        }
        #[no_mangle]
        pub extern "C" fn ruse_channels() -> usize {
            instance().channels()
        }
        #[no_mangle]
        pub extern "C" fn ruse_describe() -> usize {
            instance().describe()
        }
        #[no_mangle]
        pub extern "C" fn ruse_text() -> *const u8 {
            instance().text().as_ptr()
        }
        #[no_mangle]
        pub extern "C" fn ruse_set(index: usize, value: f32) {
            instance().set(index, value)
        }
        #[no_mangle]
        pub extern "C" fn ruse_midi(status: u32, data1: u32, data2: u32, offset: u32) {
            instance().midi(status, data1, data2, offset)
        }
        #[no_mangle]
        pub extern "C" fn ruse_channel(n: usize) -> *mut f32 {
            instance().channel(n).as_mut_ptr()
        }
        #[no_mangle]
        pub extern "C" fn ruse_process(frames: usize) {
            instance().process(frames)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruse_core::{BusInfo, Channels, Layout, ParamInfo, ParamSet};

    const PARAMS: [ParamInfo; 2] = [
        ParamInfo { description: "Level.", ..ParamInfo::knob("level", "Level", "", 0.0, 2.0, 1.0) },
        ParamInfo { description: "Reads.", ..ParamInfo::meter("seen", "Seen", "", 0.0, 1.0) },
    ];

    /// An effect that scales its input, or an instrument that holds the last velocity, on a fixed channel count.
    struct Test<const CHANNELS: u32, const INSTRUMENT: bool> {
        params: ParamSet,
        held: f32,
        next: (usize, f32),
    }

    impl<const C: u32, const I: bool> Default for Test<C, I> {
        fn default() -> Self {
            Test { params: ParamSet::with_channels(&PARAMS, C as usize), held: 0.0, next: (0, 0.0) }
        }
    }

    impl<const C: u32, const I: bool> Plugin for Test<C, I> {
        fn layout(&self) -> Layout {
            const { assert!(C > 0) };
            let bus = |inputs| Layout { inputs, outputs: const { &[BusInfo { name: "Main", channels: Channels::Fixed(C) }] } };
            if I {
                bus(&[])
            } else {
                bus(const { &[BusInfo { name: "Main", channels: Channels::Fixed(C) }] })
            }
        }
        fn params(&self) -> &ParamSet {
            &self.params
        }
        fn prepare(&mut self, _setup: &Setup) {}
        fn is_instrument(&self) -> bool {
            I
        }
        fn midi(&mut self, status: u8, _data1: u8, data2: u8, offset: u32) {
            if status & 0xF0 == 0x90 {
                self.next = (offset as usize, data2 as f32 / 127.0);
            }
        }
        fn process(&mut self, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
            assert_eq!(channels.len(), C as usize);
            let level = self.params.at(0).get();
            for i in 0..channels[0].len() {
                if I && i >= self.next.0 {
                    self.held = self.next.1;
                }
                for c in channels.iter_mut() {
                    c[i] = if I { c[i] + self.held * level } else { c[i] * level };
                }
            }
            self.next.0 = 0;
        }
    }

    #[test]
    fn an_effect_works_on_what_is_in_the_buffers() {
        let mut w = Instance::<Test<2, false>>::new(44100.0);
        assert_eq!(w.channels(), 2);
        w.channel(0).fill(0.5);
        w.channel(1).fill(0.25);
        w.set(0, 2.0);
        w.process(16);
        assert_eq!((w.channel(0)[15], w.channel(1)[15], w.channel(0)[16]), (1.0, 0.5, 0.5));
    }

    #[test]
    fn an_instrument_starts_from_silence_and_plays_at_the_offset() {
        let mut w = Instance::<Test<2, true>>::new(44100.0);
        w.channel(0).fill(9.0);
        w.midi(0x90, 60, 127, 5);
        w.process(MAX_BLOCK * 4);
        let l = *w.channel(0);
        assert!(l[..5].iter().all(|v| *v == 0.0) && l[5..].iter().all(|v| *v == 1.0));
        w.process(8);
        assert_eq!(w.channel(0)[..8], [1.0; 8], "a second block doesn't add to the first");
    }

    #[test]
    fn mono_and_unsupported_channel_counts() {
        let mut mono = Instance::<Test<1, false>>::new(48000.0);
        assert_eq!(mono.channels(), 1);
        mono.process(8);
        let mut six = Instance::<Test<6, false>>::new(48000.0);
        assert_eq!(six.channels(), 0);
        six.process(8);
    }

    #[test]
    fn parameters_are_described_and_only_settings_can_be_written() {
        let mut w = Instance::<Test<2, false>>::new(48000.0);
        w.set(0, 100.0);
        w.set(0, f32::NAN);
        w.set(1, 1.0);
        w.set(7, 1.0);
        assert_eq!((w.plugin.params.at(0).get(), w.plugin.params.at(1).get()), (2.0, 0.0));
        let n = w.describe();
        assert_eq!(n, w.text().len());
        assert!(w.text().contains("\"level\""), "{}", w.text());
    }
}
