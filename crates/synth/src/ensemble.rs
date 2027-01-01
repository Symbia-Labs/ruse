//! The chorus of 1970s string machines: short delays whose lengths sway out of step, so that one sound becomes several.

use std::f32::consts::TAU;

/// Long enough for the longest delay at 192 kHz.
const SIZE: usize = 4096;
/// The delay in the middle of the sway, in ms.
const CENTER_MS: f32 = 9.0;
/// The ensemble's slow and fast sway: Hz, and ms either way.
const SLOW: (f32, f32) = (0.57, 2.1);
const FAST: (f32, f32) = (5.6, 0.22);
/// The chorus's sway.
const CHORUS: (f32, f32) = (0.52, 2.4);

pub struct Ensemble {
    rate: f32,
    lines: [[f32; SIZE]; 2],
    at: usize,
    slow: f32,
    fast: f32,
    sway: f32,
}

impl Ensemble {
    pub fn new(rate: f32) -> Self {
        Ensemble { rate, lines: [[0.0; SIZE]; 2], at: 0, slow: 0.0, fast: 0.0, sway: 0.0 }
    }

    pub fn reset(&mut self) {
        *self = Ensemble::new(self.rate);
    }

    #[inline]
    fn read(&self, side: usize, ms: f32) -> f32 {
        let d = (ms * 0.001 * self.rate).clamp(1.0, SIZE as f32 - 3.0);
        let (n, f) = (d as usize, d.fract());
        let x = |k: usize| self.lines[side][(self.at + SIZE - k) % SIZE];
        // Four points, so the top doesn't dull and brighten as the delay moves.
        let (a, b, c, e) = (x(n - 1), x(n), x(n + 1), x(n + 2));
        let (p, q) = (c - a, e - b);
        b + f * (0.5 * p + f * ((a - 2.5 * b + 2.0 * c - 0.5 * e) + f * 0.5 * (q - p + 2.0 * (b - c))))
    }

    /// One sample of left and right. `chorus` and `ensemble` run from 0 to 1. The chorus adds one delayed copy to each
    /// side, swaying against the other side's. The ensemble replaces the sound with three, which sway a third of a turn
    /// apart.
    #[inline]
    pub fn next(&mut self, x: [f32; 2], chorus: f32, ensemble: f32) -> [f32; 2] {
        self.at = (self.at + 1) % SIZE;
        for (line, x) in self.lines.iter_mut().zip(x) {
            line[self.at] = x;
        }
        for (phase, hz) in [(&mut self.slow, SLOW.0), (&mut self.fast, FAST.0), (&mut self.sway, CHORUS.0)] {
            *phase = (*phase + hz / self.rate).fract();
        }
        let mut out = x.map(|v| v * (1.0 - 0.3 * chorus) * (1.0 - ensemble));
        if chorus > 1e-4 {
            let sway = (self.sway * TAU).sin() * CHORUS.1;
            out[0] += 0.7 * chorus * self.read(0, CENTER_MS + sway);
            out[1] += 0.7 * chorus * self.read(1, CENTER_MS - sway);
        }
        if ensemble > 1e-4 {
            let tap = |k: usize| {
                let p = k as f32 / 3.0;
                let ms = CENTER_MS + SLOW.1 * ((self.slow + p) * TAU).sin() + FAST.1 * ((self.fast + p) * TAU).sin();
                [self.read(0, ms), self.read(1, ms)]
            };
            let (a, b, c) = (tap(0), tap(1), tap(2));
            // The middle copy is in both sides and the other two in one each.
            out[0] += ensemble * (0.75 * a[0] + 0.5 * b[0]);
            out[1] += ensemble * (0.75 * c[1] + 0.5 * b[1]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    /// Both sides of four seconds of a 440 Hz tone, past the first tenth.
    fn tone(chorus: f32, ensemble: f32) -> [Vec<f32>; 2] {
        let (mut e, mut out) = (Ensemble::new(RATE), [vec![], vec![]]);
        for n in 0..(4.1 * RATE) as usize {
            let x = (TAU * ((n as f64 * 440.0 / RATE as f64).fract() as f32)).sin();
            let y = e.next([x, x], chorus, ensemble);
            if n >= 4800 {
                out[0].push(y[0]);
                out[1].push(y[1]);
            }
        }
        out
    }

    fn rms(x: impl Iterator<Item = f32>) -> f32 {
        let (s, n) = x.fold((0.0f64, 0), |(s, n), v| (s + (v * v) as f64, n + 1));
        (s / n as f64).sqrt() as f32
    }

    #[test]
    fn off_changes_nothing() {
        let mut e = Ensemble::new(RATE);
        assert_eq!(e.next([0.3, -0.2], 0.0, 0.0), [0.3, -0.2]);
    }

    #[test]
    fn both_widen_a_mono_sound_and_keep_its_level_near() {
        for (c, e) in [(1.0, 0.0), (0.0, 1.0)] {
            let [l, r] = tone(c, e);
            let level = rms(l.iter().copied()) * std::f32::consts::SQRT_2;
            assert!((0.5..1.5).contains(&level), "{c} {e}: {level}");
            let side = rms(l.iter().zip(&r).map(|(a, b)| (a - b) * 0.5));
            assert!(side > 0.2, "{c} {e}: {side}");
            assert!(l.iter().chain(&r).all(|v| v.abs() < 1.5));
        }
    }

    #[test]
    fn the_copies_beat_against_each_other_and_the_tone_keeps_its_pitch() {
        let [l, _] = tone(0.0, 1.0);
        let levels: Vec<f32> = l.chunks_exact(2400).map(|c| rms(c.iter().copied())).collect();
        let (lo, hi) = levels.iter().fold((9.0f32, 0.0f32), |(a, b), v| (a.min(*v), b.max(*v)));
        assert!(hi > 1.3 * lo, "{lo} {hi}");
        let ups = l.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((1740..=1780).contains(&ups), "{ups}");
    }
}
