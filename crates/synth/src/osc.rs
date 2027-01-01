//! An oscillator for one voice. Jumps are rounded off with PolyBLEP, which keeps most of the aliasing out.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Saw,
    /// High for the first `width` of each cycle.
    Pulse,
    Triangle,
    /// Halfway between a triangle and a saw.
    Shark,
}

#[derive(Clone, Copy, Default)]
pub struct Osc {
    phase: f64,
}

/// The correction near a jump at phase 0, for a phase `t` that moves `dt` each sample.
#[inline]
fn blep(t: f64, dt: f64) -> f64 {
    if t < dt {
        let t = t / dt;
        t + t - t * t - 1.0
    } else if t > 1.0 - dt {
        let t = (t - 1.0) / dt;
        t * t + t + t + 1.0
    } else {
        0.0
    }
}

impl Osc {
    /// Starts the cycle at `phase`, from 0 to 1.
    pub fn at(phase: f64) -> Self {
        Osc { phase: phase.rem_euclid(1.0) }
    }

    #[inline]
    pub fn next(&mut self, shape: Shape, hz: f32, width: f32, rate: f32) -> f32 {
        let dt = (hz / rate).clamp(0.0, 0.49) as f64;
        let t = self.phase;
        self.phase = (t + dt).fract();
        let v = match shape {
            Shape::Saw => 2.0 * t - 1.0 - blep(t, dt),
            Shape::Triangle => 1.0 - 4.0 * (t - 0.5).abs(),
            Shape::Shark => 0.5 * (2.0 * t - 1.0 - blep(t, dt)) + 0.5 * (1.0 - 4.0 * (t - 0.5).abs()),
            Shape::Pulse => {
                let w = width.clamp(0.05, 0.95) as f64;
                (if t < w { 1.0 } else { -1.0 }) + blep(t, dt) - blep((t - w).rem_euclid(1.0), dt)
            }
        };
        v as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_keeps_its_pitch_and_its_range() {
        for shape in [Shape::Saw, Shape::Pulse, Shape::Triangle, Shape::Shark] {
            let (mut o, mut last, mut rises, mut peak) = (Osc::at(0.25), 0.0f32, 0, 0.0f32);
            for _ in 0..96_000 {
                let v = o.next(shape, 110.0, 0.3, 96_000.0);
                rises += (last < 0.0 && v >= 0.0) as u32;
                peak = peak.max(v.abs());
                last = v;
            }
            assert!((109..=111).contains(&rises), "{shape:?}: {rises}");
            assert!((0.7..1.1).contains(&peak), "{shape:?}: {peak}");
        }
    }
}
