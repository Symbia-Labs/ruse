//! The transistor ladder low-pass of 1970s monophonic synthesizers: four equal stages in a row, each a pair of
//! transistors charging a capacitor, with the output fed back and subtracted at the input.
//!
//! With small signals it is `1 / ((1 + s/w)^4 + k)`. Each stage turns the phase an eighth of a circle at the cutoff and
//! takes its level to 1/sqrt(2), so there the four of them give 1/4 upside down, and feedback of 4 is the edge of
//! oscillation. Feedback also lowers everything below the cutoff, to `1 / (1 + k)`, as in the original circuit. Each sample solves
//! the four stages together with the feedback (trapezoidal rule), with each stage's curve taken as its slope at the last
//! sample's voltage.

use crate::{flush, slope};

/// The feedback at which the ladder starts to oscillate by itself.
const EDGE: f32 = 4.0;

#[derive(Clone, Copy)]
pub struct TransistorLadder {
    rate: f32,
    /// Integrator states, and the voltages at the last sample.
    s: [f32; 4],
    v: [f32; 4],
}

impl TransistorLadder {
    pub fn new(rate: f32) -> Self {
        TransistorLadder { rate, s: [0.0; 4], v: [0.0; 4] }
    }

    pub fn reset(&mut self) {
        self.s = [0.0; 4];
        self.v = [0.0; 4];
    }

    /// One sample. An input near 1 starts to saturate. `resonance` runs from 0 to 1, where 1 is the edge of oscillation;
    /// a little more makes a steady tone at the cutoff.
    #[inline]
    pub fn next(&mut self, x: f32, hz: f32, resonance: f32) -> f32 {
        let g = (std::f32::consts::PI * hz.clamp(5.0, self.rate * 0.45) / self.rate).tan();
        let k = resonance.max(0.0) * EDGE;
        let [v1, v2, v3, v4] = self.v;
        let t0 = g * slope(x - k * v4);
        let (t1, t2, t3, t4) = (g * slope(v1), g * slope(v2), g * slope(v3), g * slope(v4));
        // Each stage is v = a + b u, where u is the voltage at the ladder's input.
        let (d1, d2, d3, d4) = (1.0 / (1.0 + t1), 1.0 / (1.0 + t2), 1.0 / (1.0 + t3), 1.0 / (1.0 + t4));
        let (a1, b1) = (self.s[0] * d1, t0 * d1);
        let (a2, b2) = ((self.s[1] + t1 * a1) * d2, t1 * b1 * d2);
        let (a3, b3) = ((self.s[2] + t2 * a2) * d3, t2 * b2 * d3);
        let (a4, b4) = ((self.s[3] + t3 * a3) * d4, t3 * b3 * d4);
        let u = (x - k * a4) / (1.0 + k * b4);
        self.v = [a1 + b1 * u, a2 + b2 * u, a3 + b3 * u, a4 + b4 * u];
        for (s, v) in self.s.iter_mut().zip(self.v) {
            *s = flush(2.0 * v - *s);
        }
        self.v[3]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 96_000.0;

    /// The gain at `hz` for a quiet sine.
    fn gain(hz: f32, cutoff: f32, resonance: f32) -> f32 {
        let mut f = TransistorLadder::new(RATE);
        let (mut i, mut q) = (0.0f64, 0.0f64);
        let n = RATE as usize;
        for k in 0..2 * n {
            let p = std::f64::consts::TAU * hz as f64 * k as f64 / RATE as f64;
            let y = f.next(1e-3 * p.sin() as f32, cutoff, resonance) as f64;
            if k >= n {
                i += y * p.sin();
                q += y * p.cos();
            }
        }
        ((i * i + q * q).sqrt() * 2.0 / n as f64 / 1e-3) as f32
    }

    #[test]
    fn matches_the_circuit() {
        // A quarter at the cutoff with no feedback. With it, 1/(4 - 4r) there and 1/(1 + 4r) far below.
        for (hz, resonance, want) in [(2.0, 0.0, 1.0), (1000.0, 0.0, 0.25), (1000.0, 0.9, 2.5), (5.0, 0.5, 1.0 / 3.0)] {
            let got = gain(hz, 1000.0, resonance);
            assert!((got / want - 1.0).abs() < 0.03, "{hz} Hz at {resonance}: {got}, not {want}");
        }
    }

    #[test]
    fn falls_24_db_an_octave_above_cutoff() {
        let db = 20.0 * (gain(4000.0, 200.0, 0.0) / gain(8000.0, 200.0, 0.0)).log10();
        assert!((23.0..25.0).contains(&db), "{db}");
    }

    #[test]
    fn past_the_edge_it_sings_at_the_cutoff() {
        let mut f = TransistorLadder::new(RATE);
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
        assert!((430..=442).contains(&rises) && (0.05..1.0).contains(&peak), "{rises} Hz, {peak}");
    }

    #[test]
    fn stays_bounded_past_the_edge() {
        for cutoff in [20.0, 1000.0, 20_000.0, 90_000.0] {
            let mut f = TransistorLadder::new(RATE);
            let mut peak = 0.0f32;
            for k in 0..200_000 {
                let x = if (k / 300) % 2 == 0 { 4.0 } else { -4.0 };
                let y = f.next(x, if k % 9000 < 4500 { cutoff } else { 60.0 }, 1.5);
                assert!(y.is_finite());
                peak = peak.max(y.abs());
            }
            assert!(peak < 8.0, "{cutoff}: {peak}");
        }
    }
}
