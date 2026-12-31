//! Halves the sample rate, for a voice that runs at twice the plugin's rate to keep aliasing down.

const A: [f32; 4] = [0.077_115_08, 0.482_070_63, 0.796_820_5, 0.941_251_43];
const B: [f32; 4] = [0.265_968_53, 0.665_104_15, 0.884_101_5, 0.982_005_4];

/// A half-band low-pass made of two chains of all-pass filters. It delays low notes by about two samples.
#[derive(Clone, Copy, Default)]
pub struct Halfband {
    a: [[f32; 2]; 4],
    b: [[f32; 2]; 4],
}

#[inline]
fn chain(coefs: &[f32; 4], state: &mut [[f32; 2]; 4], mut x: f32) -> f32 {
    for (c, s) in coefs.iter().zip(state.iter_mut()) {
        let y = s[0] + c * (x - s[1]);
        *s = [x, crate::flush(y)];
        x = y;
    }
    x
}

impl Halfband {
    /// Two samples in, in order, one out.
    #[inline]
    pub fn next(&mut self, first: f32, second: f32) -> f32 {
        0.5 * (chain(&A, &mut self.a, second) + chain(&B, &mut self.b, first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gain(cycles_per_input_sample: f64) -> f64 {
        let mut h = Halfband::default();
        let mut sum = 0.0;
        let x = |n: usize| (std::f64::consts::TAU * cycles_per_input_sample * n as f64).sin() as f32;
        for n in 0..40_000 {
            let y = h.next(x(2 * n), x(2 * n + 1)) as f64;
            if n >= 20_000 {
                sum += y * y;
            }
        }
        (sum / 20_000.0 * 2.0).sqrt()
    }

    #[test]
    fn passes_the_audible_range_and_stops_what_would_fold_into_it() {
        // At 96 kHz in: 1 kHz, 18 kHz, then 30 and 40 kHz, which would fold to 18 and 8 kHz.
        for hz in [1000.0, 10_000.0, 18_000.0] {
            assert!((gain(hz / 96_000.0) - 1.0).abs() < 0.01, "{hz}: {}", gain(hz / 96_000.0));
        }
        for hz in [30_000.0, 40_000.0, 47_000.0] {
            assert!(gain(hz / 96_000.0) < 0.001, "{hz}: {}", gain(hz / 96_000.0));
        }
    }
}
