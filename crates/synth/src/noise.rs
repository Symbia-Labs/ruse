//! Noise, and the slow wander in pitch of an oscillator that warms and cools. Both repeat exactly for the same seed.

use crate::smooth;

#[derive(Clone, Copy)]
pub struct Noise {
    state: u32,
    pink: [f32; 3],
}

impl Noise {
    pub fn new(seed: u32) -> Self {
        Noise { state: seed.wrapping_mul(0x9E37_79B9) | 1, pink: [0.0; 3] }
    }

    /// Every frequency as strong, from -1 to 1.
    #[inline]
    pub fn white(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 17;
        self.state ^= self.state << 5;
        self.state as i32 as f32 / 2_147_483_648.0
    }

    /// Every octave as strong, about as loud as the white noise. Paul Kellet's three-pole fit, made for about 44 to
    /// 96 kHz.
    #[inline]
    pub fn pink(&mut self) -> f32 {
        let w = self.white();
        let [a, b, c] = &mut self.pink;
        *a = 0.99765 * *a + w * 0.099_046;
        *b = 0.963 * *b + w * 0.296_516_4;
        *c = 0.57 * *c + w * 1.052_691_3;
        (*a + *b + *c + w * 0.1848) * 0.3
    }
}

/// A value that wanders around 0, mostly between -1 and 1, heading somewhere new about three times a second.
#[derive(Clone, Copy)]
pub struct Drift {
    noise: Noise,
    left: u32,
    aim: f32,
    at: f32,
    every: u32,
    by: f32,
}

impl Drift {
    pub fn new(seed: u32, rate: f32) -> Self {
        Drift { noise: Noise::new(seed), left: 0, aim: 0.0, at: 0.0, every: (rate * 0.3) as u32, by: smooth(400.0, rate) }
    }

    /// Where it is one sample later.
    #[inline]
    pub fn wander(&mut self) -> f32 {
        if self.left == 0 {
            self.left = self.every;
            self.aim = self.noise.white();
        }
        self.left -= 1;
        self.at += (self.aim - self.at) * self.by;
        self.at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_is_even_and_pink_falls() {
        // How much of each sits above and below about 1 kHz, by a one-pole split.
        let share = |pink: bool| {
            let (mut n, mut low, mut lo, mut hi, mut mean) = (Noise::new(7), 0.0f32, 0.0f64, 0.0f64, 0.0f64);
            for _ in 0..400_000 {
                let x = if pink { n.pink() } else { n.white() };
                low += (x - low) * 0.0634;
                lo += (low * low) as f64;
                hi += ((x - low) * (x - low)) as f64;
                mean += x as f64;
            }
            assert!((mean / 400_000.0).abs() < 0.05);
            (lo / hi, ((lo + hi) / 400_000.0).sqrt())
        };
        let ((white, a), (pink, b)) = (share(false), share(true));
        assert!(white < 0.05 && pink > 0.4, "{white} {pink}");
        assert!((0.5..2.0).contains(&(b / a)), "{a} {b}");
    }

    #[test]
    fn drift_moves_slowly_and_stays_near() {
        let mut d = Drift::new(3, 48_000.0);
        let (mut last, mut far, mut jump) = (0.0f32, 0.0f32, 0.0f32);
        for _ in 0..480_000 {
            let v = d.wander();
            jump = jump.max((v - last).abs());
            far = far.max(v.abs());
            last = v;
        }
        assert!((0.2..1.0).contains(&far) && jump < 2e-4, "{far} {jump}");
    }
}
