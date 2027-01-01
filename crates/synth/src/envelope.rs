//! An envelope that charges and discharges like a capacitor: attack, decay, sustain and release.

use crate::{flush, smooth};

/// The attack heads for this, so it is still rising when it reaches 1.
const AIM: f32 = 1.25;

/// How fast each part of an envelope moves at one sample rate.
#[derive(Clone, Copy)]
pub struct Times {
    attack: f32,
    decay: f32,
    sustain: f32,
    release: f32,
}

impl Times {
    /// Times in ms, and the sustain from 0 to 1. The attack is the time from nothing to the top. The decay and release
    /// are the time to a tenth of the way left to go.
    pub fn new(attack: f32, decay: f32, sustain: f32, release: f32, rate: f32) -> Self {
        let tenth = std::f32::consts::LN_10;
        Times { attack: smooth(attack / (AIM / (AIM - 1.0)).ln(), rate), decay: smooth(decay / tenth, rate), sustain: sustain.clamp(0.0, 1.0), release: smooth(release / tenth, rate) }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Envelope {
    level: f32,
    rising: bool,
}

impl Envelope {
    /// Starts the attack, from wherever the level is.
    pub fn start(&mut self) {
        self.rising = true;
    }

    pub fn level(&self) -> f32 {
        self.level
    }

    pub fn reset(&mut self) {
        *self = Envelope::default();
    }

    #[inline]
    pub fn next(&mut self, held: bool, t: &Times) -> f32 {
        self.rising &= held;
        if self.rising {
            self.level += (AIM - self.level) * t.attack;
            if self.level >= 1.0 {
                self.level = 1.0;
                self.rising = false;
            }
        } else {
            let (to, by) = if held { (t.sustain, t.decay) } else { (0.0, t.release) };
            self.level = flush(self.level + (to - self.level) * by);
        }
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_part_takes_its_time() {
        let t = Times::new(100.0, 200.0, 0.5, 50.0, 48_000.0);
        let mut e = Envelope::default();
        e.start();
        let top = (1..).find(|_| e.next(true, &t) >= 1.0).unwrap();
        assert!((4700..4900).contains(&top), "{top}");
        for _ in 0..9600 {
            e.next(true, &t);
        }
        assert!((e.level() - 0.55).abs() < 0.005, "{}", e.level());
        for _ in 0..48_000 {
            e.next(true, &t);
        }
        for _ in 0..2400 {
            e.next(false, &t);
        }
        assert!((e.level() - 0.05).abs() < 0.002, "{}", e.level());
        e.start();
        assert!(e.next(true, &t) > 0.05, "a new note starts from where the last one was");
    }
}
