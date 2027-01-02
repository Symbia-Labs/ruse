//! The low-pass of 1980s synthesizers built on transconductance amplifiers: four equal stages in a row, each an amplifier
//! that charges a capacitor toward the stage before it, with the output fed back and subtracted at the input.
//!
//! With small signals it is the transistor ladder's `1 / ((1 + s/w)^4 + k)`. It differs when it is driven: each stage
//! here saturates on the difference across it, so it slows down on fast, loud edges but passes a slow one clean, and the
//! amplifier in the feedback holds the resonance to a steady size. Each sample solves the four stages together with the
//! feedback (trapezoidal rule), with each curve taken as its slope at the last sample's voltage.

use crate::{flush, slope};

/// The feedback at which the filter starts to oscillate by itself.
const EDGE: f32 = 4.0;
/// How much sooner the amplifier in the feedback saturates than the stages do. It keeps the tone of a singing filter small
/// enough for the stages to stay near their pitch.
const FEEDBACK: f32 = 2.5;

#[derive(Clone, Copy)]
pub struct OtaFilter {
    rate: f32,
    /// Integrator states, and the voltages at the last sample, the input's first.
    s: [f32; 4],
    v: [f32; 5],
}

impl OtaFilter {
    pub fn new(rate: f32) -> Self {
        OtaFilter { rate, s: [0.0; 4], v: [0.0; 5] }
    }

    pub fn reset(&mut self) {
        self.s = [0.0; 4];
        self.v = [0.0; 5];
    }

    /// One sample. A stage starts to saturate when its input is about 1 away from its output. `resonance` runs from 0 to
    /// 1, where 1 is the edge of oscillation; a little more makes a steady tone at the cutoff.
    #[inline]
    pub fn next(&mut self, x: f32, hz: f32, resonance: f32) -> f32 {
        let g = (std::f32::consts::PI * hz.clamp(5.0, self.rate * 0.3) / self.rate).tan();
        let k = resonance.max(0.0) * EDGE * slope(FEEDBACK * self.v[4]);
        // Each stage is v = a + b u, where u is the voltage at the filter's input.
        let (mut a, mut b) = ([0.0f32; 5], [0.0f32; 5]);
        b[0] = 1.0;
        for n in 0..4 {
            let t = g * slope(self.v[n] - self.v[n + 1]);
            let d = 1.0 / (1.0 + t);
            a[n + 1] = (self.s[n] + t * a[n]) * d;
            b[n + 1] = t * b[n] * d;
        }
        let u = (x - k * a[4]) / (1.0 + k * b[4]);
        for n in 0..5 {
            self.v[n] = a[n] + b[n] * u;
        }
        for (s, v) in self.s.iter_mut().zip(&self.v[1..]) {
            *s = flush(2.0 * v - *s);
        }
        self.v[4]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 96_000.0;

    /// The size of `hz` in the output, for a sine of size `loud`, against the input.
    fn gain(hz: f32, cutoff: f32, resonance: f32, loud: f32) -> f32 {
        let mut f = OtaFilter::new(RATE);
        let (mut i, mut q) = (0.0f64, 0.0f64);
        let n = RATE as usize;
        for k in 0..2 * n {
            let p = std::f64::consts::TAU * hz as f64 * k as f64 / RATE as f64;
            let y = f.next(loud * p.sin() as f32, cutoff, resonance) as f64;
            if k >= n {
                i += y * p.sin();
                q += y * p.cos();
            }
        }
        ((i * i + q * q).sqrt() * 2.0 / n as f64 / loud as f64) as f32
    }

    #[test]
    fn matches_the_circuit() {
        // A quarter at the cutoff with no feedback. With it, 1/(4 - 4r) there and 1/(1 + 4r) far below.
        for (hz, resonance, want) in [(2.0, 0.0, 1.0), (1000.0, 0.0, 0.25), (1000.0, 0.9, 2.5), (5.0, 0.5, 1.0 / 3.0)] {
            let got = gain(hz, 1000.0, resonance, 1e-3);
            assert!((got / want - 1.0).abs() < 0.03, "{hz} Hz at {resonance}: {got}, not {want}");
        }
        let db = 20.0 * (gain(4000.0, 200.0, 0.0, 1e-3) / gain(8000.0, 200.0, 0.0, 1e-3)).log10();
        assert!((23.0..25.0).contains(&db), "{db} dB an octave");
    }

    #[test]
    fn a_loud_slow_wave_passes_and_a_loud_fast_one_loses_level() {
        let (slow, fast) = (gain(20.0, 2000.0, 0.0, 3.0), gain(2000.0, 2000.0, 0.0, 3.0));
        assert!(slow > 0.98 && fast < 0.8 * 0.25, "{slow} {fast}");
    }

    #[test]
    fn past_the_edge_it_sings_at_the_cutoff() {
        let mut f = OtaFilter::new(RATE);
        f.next(0.01, 440.0, 1.05);
        let (mut last, mut rises, mut peak) = (0.0f32, 0, 0.0f32);
        for k in 0..4 * RATE as usize {
            let y = f.next(0.0, 440.0, 1.05);
            if k >= 3 * RATE as usize {
                rises += (last < 0.0 && y >= 0.0) as u32;
                peak = peak.max(y.abs());
            }
            last = y;
        }
        assert!((425..=445).contains(&rises) && (0.05..1.5).contains(&peak), "{rises} Hz, {peak}");
    }

    #[test]
    fn stays_bounded_past_the_edge() {
        for cutoff in [20.0, 1000.0, 20_000.0, 90_000.0] {
            let mut f = OtaFilter::new(RATE);
            let mut peak = 0.0f32;
            for k in 0..200_000 {
                let x = if (k / 300) % 2 == 0 { 4.0 } else { -4.0 };
                let y = f.next(x, if k % 9000 < 4500 { cutoff } else { 60.0 }, 1.5);
                assert!(y.is_finite());
                peak = peak.max(y.abs());
            }
            assert!(peak < 12.0, "{cutoff}: {peak}");
        }
    }
}
