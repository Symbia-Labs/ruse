//! RUSE Poly: six voices. Each is an oscillator and a square wave an octave below it into a transistor ladder and an
//! amplifier, at twice the plugin's rate, with one envelope for both. Spread tunes the voices apart and places them from
//! left to right. All six then go through a chorus or a string ensemble, and a reverb.

use crate::Params;
use ruse_blocks::blocks::reverb;
use ruse_blocks::frame::{Frame, CHUNK};
use ruse_blocks::Block;
use ruse_core::{ProcessContext, Setup};
use ruse_synth::{note_hz, smooth, Drift, Ensemble, Envelope, Halfband, HighPass, Osc, Queue, Shape, Times, TransistorLadder, Voices};
use std::f32::consts::{FRAC_PI_4, TAU};

const VOICES: usize = 6;
/// How far the envelope opens the filter at full Contour, and how far Sweep moves it either way, in octaves.
const CONTOUR_OCTAVES: f32 = 6.0;
const SWEEP_OCTAVES: f32 = 2.0;
/// Each voice's place at full Spread, from -1 to 1. Neighbors in a chord land on opposite sides.
const PLACES: [f32; VOICES] = [-0.25, 0.65, -0.9, 0.3, -0.6, 0.95];
/// Full Spread: how far the outermost voice is tuned away, and how far each one wanders, in semitones.
const DETUNE: f32 = 0.13;
const WANDER: f32 = 0.05;
/// How far the cutoff follows the keys, and the key where it moves nothing.
const TRACK: f32 = 0.5;
const CENTER_KEY: f32 = 60.0;
/// One voice's oscillator against the voltage where the ladder starts to saturate.
const MIX: f32 = 0.55;
/// A voice is silent below this.
const SILENT: f32 = 1e-4;
/// How fast All Sound Off fades the voices, to a tenth, in ms, and how long the reverb then takes to empty, in seconds.
const STOP_MS: f32 = 8.0;
const EMPTY_S: f32 = 0.3;
/// The reverb's decay, and the longest it can be heard after the last voice.
const DECAY_S: f32 = 3.2;
const TAIL_S: f32 = 6.0;

#[derive(Clone, Copy)]
enum Act {
    On(u8, u8),
    Off(u8),
    Bend(f32),
    /// All Notes Off lets every key up. All Sound Off also cuts what still rings.
    AllOff,
    Stop,
}

/// How many knobs glide to what they ask for, so a turned one doesn't step.
const KNOBS: usize = 11;

struct Voice {
    osc: Osc,
    sub: Osc,
    drift: Drift,
    ladder: TransistorLadder,
    envelope: Envelope,
    note: f32,
    /// How hard the key was hit: loudness, and octaves on the filter.
    touch: f32,
    lift: f32,
}

pub struct State {
    /// The voices' rate, twice the plugin's.
    rate: f32,
    queue: Queue<Act, 256>,
    seats: Voices<VOICES>,
    voices: [Voice; VOICES],
    down: [Halfband; 2],
    block: [HighPass; 2],
    ensemble: Ensemble,
    reverb: Box<dyn Block>,
    /// What goes into the reverb and comes out a chunk later, so that it works in whole chunks.
    frame: Frame,
    wet: [[f32; CHUNK]; 2],
    at: usize,
    lfo: f32,
    bend: f32,
    /// Frames until the reverb's tail is over, and until it may sound again after All Sound Off.
    ringing: u32,
    emptying: u32,
    hush: f32,
    knobs: Option<[f32; KNOBS]>,
}

impl State {
    pub fn new() -> Self {
        State::at(96_000.0)
    }

    fn at(rate: f32) -> Self {
        let mut reverb = reverb::make();
        reverb.prepare(rate * 0.5, 2);
        State {
            rate,
            queue: Queue::default(),
            seats: Voices::default(),
            // The oscillators never start together, and no note resets them.
            voices: std::array::from_fn(|n| Voice {
                osc: Osc::at(n as f64 * 0.37),
                sub: Osc::at(n as f64 * 0.23),
                drift: Drift::new(n as u32 + 1, rate),
                ladder: TransistorLadder::new(rate),
                envelope: Envelope::default(),
                note: 60.0,
                touch: 1.0,
                lift: 0.0,
            }),
            down: [Halfband::default(); 2],
            block: [HighPass::new(20.0, rate * 0.5); 2],
            ensemble: Ensemble::new(rate * 0.5),
            reverb,
            frame: Frame::new(2),
            wet: [[0.0; CHUNK]; 2],
            at: 0,
            lfo: 0.0,
            bend: 0.0,
            ringing: 0,
            emptying: 0,
            hush: 1.0,
            knobs: None,
        }
    }

    pub fn prepare(&mut self, setup: &Setup) {
        *self = State::at(setup.sample_rate * 2.0);
    }

    pub fn latency_samples(&self) -> u32 {
        0
    }

    pub fn tail_samples(&self) -> u32 {
        (TAIL_S * self.rate * 0.5) as u32
    }

    /// One MIDI message, `offset` frames into the next block.
    pub fn midi(&mut self, status: u8, data1: u8, data2: u8, offset: u32) {
        let act = match status & 0xF0 {
            0x90 if data2 > 0 => Act::On(data1, data2),
            0x80 | 0x90 => Act::Off(data1),
            0xE0 => Act::Bend(((data2 as i32 * 128 + data1 as i32) - 8192) as f32 / 8192.0 * 2.0),
            0xB0 if data1 == 120 => Act::Stop,
            0xB0 if data1 == 123 => Act::AllOff,
            _ => return,
        };
        self.queue.push(offset, act, matches!(act, Act::Off(_) | Act::AllOff | Act::Stop));
    }

    fn act(&mut self, act: Act) {
        match act {
            Act::On(key, velocity) => {
                let voices = &self.voices;
                let n = self.seats.press(key, |n| voices[n].envelope.level() < SILENT);
                let v = &mut self.voices[n];
                let hit = velocity as f32 / 127.0;
                v.note = key as f32;
                v.touch = 0.45 + 0.65 * hit;
                v.lift = (hit - 0.63) * 1.5;
                v.envelope.start();
            }
            Act::Off(key) => self.seats.release(key),
            Act::Bend(semitones) => self.bend = semitones,
            Act::AllOff => self.seats.release_all(),
            Act::Stop => {
                self.seats.release_all();
                self.emptying = (EMPTY_S * self.rate * 0.5) as u32;
            }
        }
    }

    pub fn process(&mut self, p: &Params, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        let rate = self.rate;
        let shape = if p.wave() == 0 { Shape::Saw } else { Shape::Pulse };
        let pwm = p.wave() == 2;
        let goal = [
            p.width() / 100.0,
            p.sub() / 100.0 * 0.8,
            p.spread() / 100.0,
            p.cutoff().log2(),
            // The last of the travel is at the edge, where the filter starts to sing.
            p.resonance() / 100.0 * 1.02,
            p.contour() / 100.0 * CONTOUR_OCTAVES,
            p.sweep() / 100.0 * SWEEP_OCTAVES,
            (p.ensemble() == 1) as u8 as f32,
            (p.ensemble() == 2) as u8 as f32,
            p.space() / 100.0,
            10f32.powf(p.level() / 20.0),
        ];
        let mut knobs = self.knobs.unwrap_or(goal);
        let (turn, soft) = (smooth(12.0, rate * 0.5), smooth(3.0, rate * 0.5));
        let times = Times::new(p.attack(), p.decay(), p.sustain() / 100.0, p.release(), rate);
        let cut = Times::new(1.0, 10.0, 0.0, STOP_MS, rate);
        let step = p.rate() / rate * 2.0;

        let frames = channels.first().map(|c| c.len()).unwrap_or(0);
        let mut next = 0;
        for i in 0..frames {
            while let Some(act) = self.queue.due(next, i) {
                self.act(act);
                next += 1;
            }
            for (k, g) in knobs.iter_mut().zip(goal) {
                *k += (g - *k) * turn;
            }
            let [width, sub, spread, cutoff, resonance, contour, sweep, chorus, strings, space, level] = knobs;
            self.lfo = (self.lfo + step).fract();
            let sway = (self.lfo * TAU).sin() * sweep;
            let times = if self.emptying > 0 { &cut } else { &times };

            // The voices, two samples for each one out.
            let mut pair = [[0.0f32; 2]; 2];
            let mut sounding = false;
            for (n, v) in self.voices.iter_mut().enumerate() {
                let held = self.seats.down(n);
                if !held && v.envelope.level() < SILENT {
                    if v.envelope.level() > 0.0 {
                        v.envelope.reset();
                        v.ladder.reset();
                    }
                    continue;
                }
                sounding = true;
                let place = PLACES[n] * spread;
                let note = v.note + self.bend + place * DETUNE + v.drift.wander() * spread * WANDER;
                let hz = note_hz(note);
                // Each voice's width sways at its own point of the cycle, so a chord never thins out all at once.
                let width = if pwm { 0.5 + 0.42 * width * ((self.lfo + n as f32 / VOICES as f32) * TAU).sin() } else { 0.5 - 0.44 * width };
                let base = cutoff + sway + v.lift + (note - CENTER_KEY) / 12.0 * TRACK;
                let (left, right) = ((1.0 + place) * FRAC_PI_4, (1.0 - place) * FRAC_PI_4);
                let gains = [left.cos(), right.cos()];
                for side in pair.iter_mut() {
                    let open = v.envelope.next(held, times);
                    let x = v.osc.next(shape, hz, width, rate) + v.sub.next(Shape::Pulse, hz * 0.5, 0.5, rate) * sub;
                    let y = v.ladder.next(x * MIX, (base + open * contour).exp2().min(18_000.0), resonance);
                    // Resonance takes level away below the cutoff, and half of it comes back.
                    let y = y * (1.0 + 2.0 * resonance) * open * v.touch;
                    side[0] += y * gains[0];
                    side[1] += y * gains[1];
                }
            }
            if sounding {
                self.ringing = (TAIL_S * rate * 0.5) as u32;
            } else if self.ringing == 0 {
                // Silent: the reverb has run out, so nothing below has anything to say.
                self.emptying = self.emptying.saturating_sub(1);
                for c in channels.iter_mut() {
                    c[i] = 0.0;
                }
                continue;
            } else {
                self.ringing -= 1;
            }

            let mut x = [0.0f32; 2];
            for (c, x) in x.iter_mut().enumerate() {
                *x = self.block[c].next(self.down[c].next(pair[0][c], pair[1][c])) * 0.7;
            }
            let x = self.ensemble.next(x, chorus, strings);

            if self.at == CHUNK {
                self.at = 0;
                self.frame.len = CHUNK;
                let decay = if self.emptying > 0 { 0.1 } else { DECAY_S };
                self.reverb.control(&[0.75, decay, 12.0, 5200.0, 0.8, 0.5, 1.0, 0.0, 0.0]);
                self.reverb.process(&mut self.frame, 0);
                for (w, f) in self.wet.iter_mut().zip(&self.frame.ch) {
                    *w = *f;
                }
            }
            self.hush += (if self.emptying > 0 { 0.0 } else { 1.0 } - self.hush) * soft;
            let mut out = [0.0f32; 2];
            for c in 0..2 {
                self.frame.ch[c][self.at] = x[c] * (self.hush * space);
                let y = x[c] * (1.0 - 0.35 * space) + self.wet[c][self.at] * 1.1 * self.hush;
                // The curve keeps six loud voices under full scale.
                out[c] = (y * level).tanh() * 0.95;
            }
            self.at += 1;
            self.emptying = self.emptying.saturating_sub(1);
            match channels {
                [one] => one[i] = 0.5 * (out[0] + out[1]),
                [l, r, ..] => (l[i], r[i]) = (out[0], out[1]),
                [] => {}
            }
        }
        // Anything past the end of a short block happens at the end of it.
        while let Some(act) = self.queue.due(next, usize::MAX) {
            self.act(act);
            next += 1;
        }
        self.queue.clear();
        self.knobs = Some(knobs);
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::PolySix;
    use ruse_core::{Plugin, ProcessContext, Setup};

    const RATE: f32 = 48_000.0;
    /// Steady voices through an open filter, with no effects.
    const PLAIN: [(&str, f32); 9] = [("sub", 0.0), ("spread", 0.0), ("cutoff", 12_000.0), ("resonance", 0.0), ("contour", 0.0), ("attack", 2.0), ("sustain", 100.0), ("ensemble", 0.0), ("space", 0.0)];

    fn prepared(set: &[(&str, f32)]) -> PolySix {
        let mut s = PolySix::new();
        for (id, v) in set {
            s.params().set_plain(id, *v).unwrap();
        }
        s.prepare(&Setup { sample_rate: RATE, max_block: 512, channels: 2 });
        s
    }

    fn plain(more: &[(&str, f32)]) -> PolySix {
        prepared(&[&PLAIN[..], &[("sweep", 0.0)], more].concat())
    }

    fn render(s: &mut PolySix, seconds: f32) -> [Vec<f32>; 2] {
        let frames = (seconds * RATE) as usize;
        let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
        s.process(&mut [&mut l, &mut r], &ProcessContext::offline(RATE));
        [l, r]
    }

    fn press(s: &mut PolySix, keys: &[u8]) {
        for k in keys {
            s.midi(0x90, *k, 80, 0);
        }
    }

    /// The level of `hz` in `x`.
    fn tone(x: &[f32], hz: f32) -> f64 {
        let (mut a, mut b) = (0.0f64, 0.0f64);
        for (n, v) in x.iter().enumerate() {
            let p = std::f64::consts::TAU * hz as f64 * n as f64 / RATE as f64;
            let w = 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / x.len() as f64).cos();
            a += *v as f64 * w * p.sin();
            b += *v as f64 * w * p.cos();
        }
        (a * a + b * b).sqrt() * 4.0 / x.len() as f64
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    fn bright(x: &[f32]) -> f32 {
        x.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>().sqrt() / (x.len() as f32).sqrt() / rms(x)
    }

    #[test]
    fn six_keys_sound_at_once_and_a_seventh_takes_the_oldest() {
        let hz = |k: u8| 440.0 * 2f32.powf((k as f32 - 69.0) / 12.0);
        for wave in 0..3 {
            let mut s = plain(&[("wave", wave as f32), ("width", 20.0)]);
            // Fifths and seconds, so that no key is a harmonic of another.
            let keys = [60, 62, 65, 69, 71, 75];
            press(&mut s, &keys);
            render(&mut s, 0.2);
            let [x, _] = render(&mut s, 1.0);
            let between = tone(&x, hz(60) * 1.03);
            assert!(keys.iter().all(|k| tone(&x, hz(*k)) > 0.04 && tone(&x, hz(*k)) > 8.0 * between), "wave {wave}");
            press(&mut s, &[78]);
            render(&mut s, 0.2);
            let [x, _] = render(&mut s, 1.0);
            assert!(tone(&x, hz(78)) > 0.04 && tone(&x, hz(60)) < 0.02, "wave {wave}: {}", tone(&x, hz(60)));
        }
    }

    #[test]
    fn a_slow_attack_swells_and_the_release_fades() {
        let mut s = plain(&[("attack", 2000.0), ("release", 1000.0)]);
        press(&mut s, &[60, 64]);
        let [x, _] = render(&mut s, 2.2);
        let at = |t: f32| rms(&x[(t * RATE) as usize..][..4800]);
        assert!(at(0.1) < 0.35 * at(1.0) && at(1.0) < 0.85 * at(2.0), "{} {} {}", at(0.1), at(1.0), at(2.0));
        s.midi(0x80, 60, 0, 0);
        s.midi(0xB0, 123, 0, 0);
        let [x, _] = render(&mut s, 2.0);
        let at = |t: f32| rms(&x[(t * RATE) as usize..][..4800]);
        assert!(at(0.45) > 0.2 * at(0.0) && at(0.95) < 0.2 * at(0.0), "{} {} {}", at(0.0), at(0.45), at(0.95));
    }

    #[test]
    fn the_sub_is_an_octave_below() {
        let level = |sub: f32| {
            let mut s = plain(&[("sub", sub)]);
            press(&mut s, &[69]);
            render(&mut s, 0.2);
            tone(&render(&mut s, 0.5)[0], 220.0)
        };
        assert!(level(100.0) > 0.1 && level(0.0) < 1e-3, "{} {}", level(100.0), level(0.0));
    }

    #[test]
    fn contour_and_sweep_move_the_filter() {
        let mut s = plain(&[("cutoff", 200.0), ("contour", 100.0), ("decay", 300.0), ("sustain", 5.0)]);
        press(&mut s, &[48]);
        let [x, _] = render(&mut s, 2.0);
        let (open, shut) = (bright(&x[1200..6000]), bright(&x[80_000..]));
        assert!(open > 2.0 * shut, "{open} {shut}");
        let range = |sweep: f32| {
            let mut s = plain(&[("cutoff", 400.0), ("sweep", sweep), ("rate", 1.0)]);
            press(&mut s, &[48]);
            render(&mut s, 0.5);
            let [x, _] = render(&mut s, 1.0);
            let b: Vec<f32> = x.chunks_exact(4800).map(bright).collect();
            b.iter().cloned().fold(0.0, f32::max) / b.iter().cloned().fold(9e9, f32::min)
        };
        assert!(range(100.0) > 1.5 * range(0.0), "{} {}", range(100.0), range(0.0));
    }

    #[test]
    fn spread_ensemble_and_space_are_wide() {
        let side = |more: &[(&str, f32)]| {
            let mut s = plain(more);
            press(&mut s, &[60, 64, 67]);
            render(&mut s, 0.5);
            let [l, r] = render(&mut s, 1.0);
            let d: Vec<f32> = l.iter().zip(&r).map(|(a, b)| 0.5 * (a - b)).collect();
            rms(&d) / rms(&l)
        };
        assert!(side(&[]) < 1e-3, "{}", side(&[]));
        for one in [("spread", 100.0), ("ensemble", 1.0), ("ensemble", 2.0), ("space", 80.0)] {
            assert!(side(&[one]) > 0.1, "{one:?}: {}", side(&[one]));
        }
    }

    #[test]
    fn space_rings_on_and_all_sound_off_ends_it() {
        let after = |cc: u8| {
            let mut s = plain(&[("space", 100.0), ("release", 20.0)]);
            press(&mut s, &[60, 64, 67]);
            render(&mut s, 1.0);
            s.midi(0xB0, cc, 0, 0);
            render(&mut s, 0.5);
            rms(&render(&mut s, 0.5)[0])
        };
        assert!(after(123) > 0.005 && after(120) < 3e-5, "{} {}", after(123), after(120));
        // And it ends by itself, in exact silence.
        let mut s = prepared(&[("release", 50.0)]);
        press(&mut s, &[60]);
        render(&mut s, 0.2);
        s.midi(0x80, 60, 0, 0);
        render(&mut s, 8.0);
        assert!(render(&mut s, 0.1)[0].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn a_taken_voice_does_not_click() {
        // The largest step between two samples when a seventh key comes, against the same chord without it.
        let jump = |more: bool| {
            let mut s = plain(&[("cutoff", 500.0), ("attack", 50.0)]);
            press(&mut s, &[48, 51, 55, 58, 60, 62]);
            render(&mut s, 1.0);
            if more {
                press(&mut s, &[65]);
            }
            render(&mut s, 0.05)[0].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
        };
        assert!(jump(true) < 1.6 * jump(false), "{} {}", jump(true), jump(false));
    }

    #[test]
    fn little_aliasing_on_a_high_note() {
        let mut s = plain(&[]);
        press(&mut s, &[96]);
        render(&mut s, 0.1);
        let [x, _] = render(&mut s, 0.5);
        let f = 2093.0;
        let worst = (1..11).map(|n| tone(&x, f * (n as f32 + 0.5))).fold(0.0, f64::max);
        assert!(20.0 * (worst / tone(&x, f)).log10() < -50.0, "{}", 20.0 * (worst / tone(&x, f)).log10());
    }

    #[test]
    fn stays_under_full_scale_with_everything_up() {
        let mut s = prepared(&[("sub", 100.0), ("resonance", 100.0), ("contour", 100.0), ("sweep", 100.0), ("space", 100.0), ("level", 6.0), ("attack", 1.0), ("sustain", 100.0)]);
        for k in [24, 36, 48, 60, 72, 127] {
            s.midi(0x90, k, 127, 0);
        }
        let peak = render(&mut s, 2.0).iter().flatten().fold(0.0f32, |a, v| a.max(v.abs()));
        assert!(peak <= 1.0, "{peak}");
    }
}
