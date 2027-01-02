//! Parts for synthesizer voices. Blocks in a graph run on the whole signal in chunks; a voice needs the same
//! kinds of parts one sample at a time, with a pitch and a cutoff that move on every sample.
//!
//! Nothing here allocates.
#![forbid(unsafe_code)]

mod decimate;
mod ensemble;
mod envelope;
mod ladder;
mod noise;
mod notes;
mod osc;
mod ota;
mod transistor;

pub use decimate::Halfband;
pub use ensemble::Ensemble;
pub use envelope::{Envelope, Times};
pub use ladder::DiodeLadder;
pub use noise::{Drift, Noise};
pub use notes::{Held, Queue, Voices};
pub use osc::{Osc, Shape};
pub use ota::OtaFilter;
pub use transistor::TransistorLadder;

/// The frequency of a MIDI note, which may fall between two keys.
#[inline]
pub fn note_hz(note: f32) -> f32 {
    440.0 * ((note - 69.0) / 12.0).exp2()
}

/// How far a value moves toward its target in one sample, to get 63% of the way in `ms`.
#[inline]
pub fn smooth(ms: f32, rate: f32) -> f32 {
    1.0 - (-1.0 / (ms.max(0.001) * 0.001 * rate)).exp()
}

/// Turns a state that has decayed to almost nothing into an exact zero, so it never becomes subnormal.
#[inline]
pub fn flush(x: f32) -> f32 {
    if x.abs() < 1e-18 {
        0.0
    } else {
        x
    }
}

/// tanh(x) / x: how much a saturating stage conducts, against the voltage across it.
#[inline]
pub(crate) fn slope(x: f32) -> f32 {
    if x.abs() < 1e-3 {
        1.0
    } else {
        x.tanh() / x
    }
}

/// A one-pole high-pass, which removes a constant offset.
#[derive(Clone, Copy, Default)]
pub struct HighPass {
    a: f32,
    low: f32,
}

impl HighPass {
    pub fn new(hz: f32, rate: f32) -> Self {
        HighPass { a: 1.0 - (-std::f32::consts::TAU * hz / rate).exp(), low: 0.0 }
    }

    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        self.low = flush(self.low + (x - self.low) * self.a);
        x - self.low
    }

    pub fn reset(&mut self) {
        self.low = 0.0;
    }
}
