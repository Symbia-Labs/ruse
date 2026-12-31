//! The diode ladder low-pass of 1980s bass machines: four capacitors coupled through diodes, the first of half the
//! size, with the output fed back through a high-pass so resonance leaves the bottom end alone.
//!
//! With the diodes linear the ladder is `1 / (p^4/2 - 2p^2 + 1)`, `p = s/w + 2`. Its phase turns half a circle at
//! `s = i w sqrt(2)`, where its gain is 1/17, so feedback of 17 is the edge of oscillation, and the cutoff here is
//! that frequency. Each sample solves the four coupled stages together with the feedback (trapezoidal rule), with
//! each diode's curve taken as its slope at the last sample's voltage.

use crate::flush;

/// The feedback at which the ladder starts to oscillate by itself, without the high-pass in the loop.
const EDGE: f32 = 17.0;

#[derive(Clone, Copy)]
pub struct DiodeLadder {
    rate: f32,
    /// Integrator states, and the voltages at the last sample.
    s: [f32; 4],
    v: [f32; 4],
    /// The feedback high-pass: its gain, and its state.
    hp_g: f32,
    hp_s: f32,
}

/// tanh(x) / x: a diode pair's conductance against the voltage across it.
#[inline]
fn slope(x: f32) -> f32 {
    if x.abs() < 1e-3 {
        1.0
    } else {
        x.tanh() / x
    }
}

impl DiodeLadder {
    /// `feedback_hz` is the corner of the high-pass in the feedback.
    pub fn new(rate: f32, feedback_hz: f32) -> Self {
        DiodeLadder {
            rate,
            s: [0.0; 4],
            v: [0.0; 4],
            hp_g: (std::f32::consts::PI * feedback_hz / rate).tan(),
            hp_s: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.s = [0.0; 4];
        self.v = [0.0; 4];
        self.hp_s = 0.0;
    }

    /// One sample. `resonance` runs from 0 to 1, where 1 is the edge of oscillation.
    #[inline]
    pub fn next(&mut self, x: f32, hz: f32, resonance: f32) -> f32 {
        let g = (std::f32::consts::PI * hz.clamp(5.0, self.rate * 0.45) / self.rate).tan() * std::f32::consts::FRAC_1_SQRT_2;
        let k = resonance.max(0.0) * EDGE;
        // The high-pass: y = c v4 - c s.
        let c = 1.0 / (1.0 + self.hp_g);
        let [v1, v2, v3, v4] = self.v;
        let t0 = slope(x - k * c * (v4 - self.hp_s));
        let (t1, t2, t3, t4) = (g * slope(v1 - v2), g * slope(v2 - v3), g * slope(v3 - v4), g * slope(v4));
        // Tridiagonal, with the drive u at the bottom: v = a + b u.
        let d1 = 1.0 + 2.0 * t1;
        let (a1, b1, e1) = (self.s[0] / d1, 2.0 * g / d1, 2.0 * t1 / d1);
        let d2 = 1.0 + t1 + t2 - t1 * e1;
        let (a2, b2, e2) = ((self.s[1] + t1 * a1) / d2, t1 * b1 / d2, t2 / d2);
        let d3 = 1.0 + t2 + t3 - t2 * e2;
        let (a3, b3, e3) = ((self.s[2] + t2 * a2) / d3, t2 * b2 / d3, t3 / d3);
        let d4 = 1.0 + t3 + t4 - t3 * e3;
        let (a4, b4) = ((self.s[3] + t3 * a3) / d4, t3 * b3 / d4);
        let u = t0 * (x - k * c * (a4 - self.hp_s)) / (1.0 + t0 * k * c * b4);
        let v4 = a4 + b4 * u;
        let v3 = a3 + b3 * u + e3 * v4;
        let v2 = a2 + b2 * u + e2 * v3;
        let v1 = a1 + b1 * u + e1 * v2;
        self.v = [v1, v2, v3, v4];
        for (s, v) in self.s.iter_mut().zip(self.v) {
            *s = flush(2.0 * v - *s);
        }
        let high = c * (v4 - self.hp_s);
        self.hp_s = flush(self.hp_s + 2.0 * self.hp_g * high);
        v4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 96_000.0;

    /// The gain at `hz`, for a quiet sine, with the feedback high-pass far below it.
    fn gain(hz: f32, cutoff: f32, resonance: f32) -> f32 {
        let mut f = DiodeLadder::new(RATE, 0.01);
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
    fn matches_the_circuit_with_no_resonance() {
        assert!((gain(2.0, 1000.0, 0.0) - 1.0).abs() < 0.01);
        assert!((gain(1000.0, 1000.0, 0.0) * 17.0 - 1.0).abs() < 0.03, "{}", gain(1000.0, 1000.0, 0.0) * 17.0);
    }

    #[test]
    fn falls_24_db_an_octave_far_above_cutoff() {
        let db = 20.0 * (gain(4000.0, 200.0, 0.0) / gain(8000.0, 200.0, 0.0)).log10();
        assert!((22.0..25.5).contains(&db), "{db}");
    }

    #[test]
    fn resonance_peaks_at_the_cutoff() {
        let at = |hz| gain(hz, 1000.0, 0.9);
        let peak = at(1000.0);
        assert!(peak > at(900.0) && peak > at(1100.0), "{} {} {}", at(900.0), peak, at(1100.0));
        assert!((peak * 17.0 * 0.1 - 1.0).abs() < 0.1, "{peak}");
    }

    #[test]
    fn stays_bounded_past_the_edge() {
        for cutoff in [20.0, 1000.0, 20_000.0, 90_000.0] {
            let mut f = DiodeLadder::new(RATE, 150.0);
            let mut peak = 0.0f32;
            for k in 0..200_000 {
                let x = if (k / 300) % 2 == 0 { 3.0 } else { -3.0 };
                let y = f.next(x, if k % 9000 < 4500 { cutoff } else { 60.0 }, 1.5);
                assert!(y.is_finite());
                peak = peak.max(y.abs());
            }
            assert!(peak < 6.0, "{cutoff}: {peak}");
        }
    }
}
