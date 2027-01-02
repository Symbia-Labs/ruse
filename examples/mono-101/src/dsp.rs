//! RUSE 101: one voice. A saw, a pulse and a square an octave below come from one oscillator, so they stay locked
//! together. With some noise they go through a four-stage transconductance filter and an amplifier, at twice the plugin's
//! rate, and one envelope moves both. One slow triangle wave sways the filter, the pulse's width or the pitch. A note that
//! overlaps the last one glides to its pitch without starting the envelope again. The latest key down plays.

use crate::Params;
use ruse_core::{ProcessContext, Setup};
use ruse_synth::{note_hz, smooth, Drift, Envelope, Halfband, Held, HighPass, Noise, Osc, OtaFilter, Queue, Shape, Times};

/// How far the envelope opens the filter at full Env, in octaves.
const ENV_OCTAVES: f32 = 7.0;
/// Full Mod: octaves of filter and semitones of pitch, either way.
const MOD_OCTAVES: f32 = 3.0;
const MOD_SEMITONES: f32 = 12.0;
/// How far the pitch wanders by itself, in semitones.
const WANDER: f32 = 0.03;
/// How far the cutoff follows the keys, and the key where it moves nothing.
const TRACK: f32 = 0.5;
const CENTER_KEY: f32 = 48.0;
/// The saw at full level, against the voltage where a stage of the filter starts to saturate, and the others beside it.
const MIX: f32 = 0.45;
const PULSE: f32 = 0.7;
const SUB: f32 = 0.75;
const NOISE: f32 = 0.6;
/// The filter hears this much noise whatever the mixer says, so that it can start to sing with nothing going in.
const HISS: f32 = 1e-4;
/// How fast All Sound Off ends the note, to a tenth, in ms.
const STOP_MS: f32 = 8.0;
/// The longest a note can last after its key, in seconds.
const TAIL_S: f32 = 8.0;
/// Below this the voice stops.
const SILENT: f32 = 1e-5;

/// Straight up to 0.7, then a curve that stays under full scale.
#[inline]
fn knee(x: f32) -> f32 {
    let over = x.abs() - 0.7;
    if over <= 0.0 {
        x
    } else {
        (0.7 + 0.3 * (over / 0.3).tanh()).copysign(x)
    }
}

#[derive(Clone, Copy)]
enum Act {
    On(u8, u8),
    Off(u8),
    Bend(f32),
    /// All Notes Off lets the key up. All Sound Off also cuts what still rings.
    AllOff,
    Stop,
}

/// How many knobs glide to what they ask for, so a turned one doesn't step.
const KNOBS: usize = 10;

pub struct State {
    /// The voice's rate, twice the plugin's.
    rate: f32,
    queue: Queue<Act, 128>,
    held: Held,
    main: [Osc; 2],
    sub: Osc,
    drift: Drift,
    noise: Noise,
    filter: OtaFilter,
    block: HighPass,
    down: Halfband,
    envelope: Envelope,
    gate: bool,
    sounding: bool,
    cut: bool,
    note: f32,
    target: f32,
    bend: f32,
    lfo: f32,
    /// How hard the key was hit, as loudness and as octaves on the filter: where each is heading, and where it is.
    hit: [f32; 2],
    touch: [f32; 2],
    knobs: Option<[f32; KNOBS]>,
}

impl State {
    pub fn new() -> Self {
        State::at(96_000.0)
    }

    fn at(rate: f32) -> Self {
        State {
            rate,
            queue: Queue::default(),
            held: Held::default(),
            main: [Osc::default(); 2],
            sub: Osc::default(),
            drift: Drift::new(1, rate),
            noise: Noise::new(2),
            filter: OtaFilter::new(rate),
            block: HighPass::new(14.0, rate),
            down: Halfband::default(),
            envelope: Envelope::default(),
            gate: false,
            sounding: false,
            cut: false,
            note: CENTER_KEY,
            target: CENTER_KEY,
            bend: 0.0,
            lfo: 0.0,
            hit: [1.0, 0.0],
            touch: [1.0, 0.0],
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
                self.held.press(key);
                self.target = key as f32;
                let hit = velocity as f32 / 127.0;
                self.hit = [0.45 + 0.65 * hit, (hit - 0.63) * 3.0];
                if !self.gate {
                    self.gate = true;
                    self.cut = false;
                    self.note = self.target;
                    self.envelope.start();
                    if !self.sounding {
                        self.sounding = true;
                        self.touch = self.hit;
                    }
                }
            }
            Act::Off(key) => {
                self.held.release(key);
                match self.held.last() {
                    Some(k) => self.target = k as f32,
                    None => self.gate = false,
                }
            }
            Act::Bend(semitones) => self.bend = semitones,
            Act::AllOff | Act::Stop => {
                self.held.clear();
                self.gate = false;
                self.cut |= matches!(act, Act::Stop);
            }
        }
    }

    fn silence(&mut self) {
        self.sounding = false;
        self.cut = false;
        self.filter.reset();
        self.block.reset();
        self.down = Halfband::default();
        self.envelope.reset();
    }

    pub fn process(&mut self, p: &Params, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        let rate = self.rate;
        let blend = p.blend() / 100.0;
        let depth = p.amount() / 100.0;
        let to = |n: usize, by: f32| if p.sway() == n { by } else { 0.0 };
        let goal = [
            // Each wave is full at the middle, where both play.
            (2.0 - 2.0 * blend).min(1.0) * MIX,
            (2.0 * blend).min(1.0) * MIX * PULSE,
            p.sub() / 100.0 * MIX * SUB,
            p.noise() / 100.0 * MIX * NOISE,
            p.width() / 100.0,
            p.cutoff().log2(),
            // The last of the travel is past the edge, where the filter sings.
            p.resonance() / 100.0 * 1.08,
            p.env() / 100.0 * ENV_OCTAVES,
            depth,
            10f32.powf(p.level() / 20.0),
        ];
        // Pitch is squared, so the first half of the knob is fine enough for vibrato.
        let (to_filter, to_width, to_pitch) = (to(0, MOD_OCTAVES), to(1, 1.0), to(2, MOD_SEMITONES * depth));
        let mut knobs = self.knobs.unwrap_or(goal);
        let glide = smooth(p.glide() / 3.0, rate);
        let (turn, soft) = (smooth(8.0, rate), smooth(2.0, rate));
        let times = Times::new(p.attack(), p.decay(), p.sustain() / 100.0, p.release(), rate);
        let cut = Times::new(1.0, 10.0, 0.0, STOP_MS, rate);
        let step = p.rate() / rate;

        let frames = channels.first().map(|c| c.len()).unwrap_or(0);
        let mut next = 0;
        for i in 0..frames {
            while let Some(act) = self.queue.due(next, i) {
                self.act(act);
                next += 1;
            }
            let mut pair = [0.0f32; 2];
            for out in pair.iter_mut() {
                for (k, g) in knobs.iter_mut().zip(goal) {
                    *k += (g - *k) * turn;
                }
                // The slow wave runs whether or not a note does.
                self.lfo = (self.lfo + step).fract();
                if !self.sounding {
                    continue;
                }
                let [saw, pulse, sub, noise, width, cutoff, resonance, env, depth, _] = knobs;
                let wave = 1.0 - 4.0 * (self.lfo - 0.5).abs();
                self.note += (self.target - self.note) * glide;
                for (t, h) in self.touch.iter_mut().zip(self.hit) {
                    *t += (h - *t) * soft;
                }
                let open = self.envelope.next(self.gate, if self.cut { &cut } else { &times });

                let hz = note_hz(self.note + self.bend + self.drift.wander() * WANDER + wave * depth * to_pitch);
                let narrow = (width + (0.5 + 0.5 * wave) * depth * to_width).min(1.0);
                let hiss = self.noise.white();
                let [a, b] = &mut self.main;
                let x = a.next(Shape::Saw, hz, 0.5, rate) * saw + b.next(Shape::Pulse, hz, 0.5 - 0.44 * narrow, rate) * pulse
                    + self.sub.next(Shape::Pulse, hz * 0.5, 0.5, rate) * sub
                    + hiss * (noise + HISS);

                let octaves = open * env + self.touch[1] + wave * depth * to_filter + (self.note - CENTER_KEY) / 12.0 * TRACK;
                // Resonance takes level away below the cutoff. This filter gets most of it back at its input.
                let y = self.filter.next(x * (1.0 + 1.6 * resonance), (cutoff + octaves).exp2().min(20_000.0), resonance);
                let y = self.block.next(y) * open * self.touch[0];
                *out = (y * 1.7).tanh() * 0.62;
            }
            let s = if self.sounding { knee(self.down.next(pair[0], pair[1]) * knobs[KNOBS - 1]) } else { 0.0 };
            if self.sounding && !self.gate && self.envelope.level() < SILENT {
                self.silence();
            }
            for c in channels.iter_mut() {
                c[i] = s;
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
    use crate::Mono101;
    use ruse_core::{Plugin, ProcessContext, Setup};

    const RATE: f32 = 48_000.0;
    /// A steady saw through an open filter.
    const PLAIN: [(&str, f32); 8] = [("blend", 0.0), ("sub", 0.0), ("amount", 0.0), ("resonance", 0.0), ("env", 0.0), ("cutoff", 12_000.0), ("sustain", 100.0), ("width", 0.0)];

    fn prepared(set: &[(&str, f32)]) -> Mono101 {
        let mut s = Mono101::new();
        for (id, v) in set {
            s.params().set_plain(id, *v).unwrap();
        }
        s.prepare(&Setup { sample_rate: RATE, max_block: 512, channels: 2 });
        s
    }

    fn plain(more: &[(&str, f32)]) -> Mono101 {
        prepared(&[&PLAIN[..], more].concat())
    }

    fn render(s: &mut Mono101, frames: usize) -> Vec<f32> {
        let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
        s.process(&mut [&mut l, &mut r], &ProcessContext::offline(RATE));
        l
    }

    /// A second of key 69, after the first tenth.
    fn a440(more: &[(&str, f32)]) -> Vec<f32> {
        let mut s = plain(more);
        s.midi(0x90, 69, 80, 0);
        render(&mut s, 4800);
        render(&mut s, 48_000)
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
    fn every_source_plays_in_tune_and_the_sub_is_an_octave_below() {
        for blend in [0.0, 50.0, 100.0] {
            let x = a440(&[("blend", blend)]);
            assert!(tone(&x, 440.0) > 0.05 && tone(&x, 440.0) > 50.0 * tone(&x, 452.0) && tone(&x, 220.0) < 1e-3, "{blend}");
        }
        // A square has no even harmonics, a saw has.
        assert!(tone(&a440(&[("blend", 100.0)]), 880.0) < 0.05 * tone(&a440(&[]), 880.0));
        assert!(tone(&a440(&[("sub", 100.0)]), 220.0) > 0.05);
        let x = a440(&[("noise", 100.0)]);
        assert!(tone(&x, 300.0) > 10.0 * tone(&a440(&[]), 300.0));
    }

    #[test]
    fn the_sub_stays_locked_to_the_main_wave() {
        // Two seconds apart, one cycle of the sub looks the same.
        let mut s = plain(&[("sub", 100.0), ("glide", 0.0)]);
        s.midi(0x90, 45, 80, 0);
        render(&mut s, 9600);
        let shape = |s: &mut Mono101| {
            let x = render(s, 8 * 872);
            // The phase of the main wave against the sub's, from their levels at 110 and 55 Hz.
            let at = |hz: f64| x.iter().enumerate().fold((0.0, 0.0), |(a, b), (n, v)| {
                let p = std::f64::consts::TAU * hz * n as f64 / RATE as f64;
                (a + *v as f64 * p.cos(), b + *v as f64 * p.sin())
            });
            let (one, two) = (at(55.0), at(110.0));
            (two.1.atan2(two.0) - 2.0 * one.1.atan2(one.0)).rem_euclid(std::f64::consts::TAU)
        };
        let first = shape(&mut s);
        render(&mut s, 96_000);
        assert!((first - shape(&mut s)).abs() < 0.1);
    }

    #[test]
    fn overlapping_notes_glide_and_separate_notes_jump() {
        let play = |apart: bool| {
            let mut s = plain(&[("glide", 300.0), ("sustain", 20.0), ("decay", 100.0)]);
            s.midi(0x90, 45, 80, 0);
            render(&mut s, 24_000);
            if apart {
                s.midi(0x80, 45, 0, 0);
            }
            s.midi(0x90, 57, 80, 0);
            render(&mut s, 960);
            (s.state.note, s.state.envelope.level())
        };
        let ((near, low), (there, high)) = (play(false), play(true));
        assert!((45.5..50.0).contains(&near) && there == 57.0, "{near} {there}");
        assert!(low < 0.3 && high > 0.7, "{low} {high}");
    }

    #[test]
    fn the_envelope_opens_and_closes_the_filter() {
        let mut s = plain(&[("cutoff", 150.0), ("env", 90.0), ("decay", 300.0), ("sustain", 10.0)]);
        s.midi(0x90, 36, 80, 0);
        let x = render(&mut s, 48_000);
        assert!(bright(&x[480..4800]) > 2.0 * bright(&x[40_000..]), "{} {}", bright(&x[480..4800]), bright(&x[40_000..]));
    }

    #[test]
    fn mod_sways_what_it_is_sent_to() {
        // How far a tenth of a second differs from the next, over two seconds.
        let range = |sway: f32, amount: f32, what: &dyn Fn(&[f32]) -> f32| {
            let mut s = plain(&[("blend", 100.0), ("cutoff", 1500.0), ("rate", 1.0), ("sway", sway), ("amount", amount)]);
            s.midi(0x90, 45, 80, 0);
            render(&mut s, 4800);
            let v: Vec<f32> = render(&mut s, 96_000).chunks_exact(4800).map(what).collect();
            v.iter().cloned().fold(f32::MIN, f32::max) / v.iter().cloned().fold(f32::MAX, f32::min)
        };
        assert!(range(0.0, 60.0, &bright) > 1.5 && range(0.0, 0.0, &bright) < 1.1, "{} {}", range(0.0, 60.0, &bright), range(0.0, 0.0, &bright));
        // A narrower pulse has more of its second harmonic.
        let even = |x: &[f32]| (tone(x, 220.0) / tone(x, 110.0)) as f32 + 0.01;
        assert!(range(1.0, 80.0, &even) > 3.0, "{}", range(1.0, 80.0, &even));
        let at_home = |x: &[f32]| tone(x, 110.0) as f32 + 1e-4;
        assert!(range(2.0, 50.0, &at_home) > 1.5 * range(2.0, 0.0, &at_home), "{}", range(2.0, 50.0, &at_home));
    }

    #[test]
    fn resonance_rings_at_the_cutoff_and_sings_at_the_top() {
        // The cutoff is on the eighth harmonic of the key. Keys move the cutoff, so the key where they don't plays here.
        let level = |r: f32| {
            let mut s = plain(&[("cutoff", 1046.5), ("resonance", r)]);
            s.midi(0x90, 48, 80, 0);
            render(&mut s, 9600);
            let x = render(&mut s, 24_000);
            (tone(&x, 1046.5) / tone(&x, 130.8), rms(&x))
        };
        let ((flat, a), (ring, b)) = (level(0.0), level(80.0));
        assert!(ring > 4.0 * flat, "{flat} {ring}");
        assert!((0.5..2.0).contains(&(b / a)), "the level holds: {a} {b}");
        let mut s = plain(&[("blend", 0.0), ("cutoff", 700.0), ("resonance", 100.0)]);
        s.midi(0x90, 48, 80, 0);
        render(&mut s, 48_000);
        let x = render(&mut s, 48_000);
        let near = (650..720).step_by(2).map(|hz| tone(&x, hz as f32)).fold(0.0, f64::max);
        assert!(near > 0.02, "{near}");
    }

    #[test]
    fn a_harder_key_is_louder_and_brighter() {
        let hit = |v: u8| {
            let mut s = prepared(&[]);
            s.midi(0x90, 48, v, 0);
            let x = render(&mut s, 9600);
            (rms(&x), bright(&x))
        };
        let ((a, dull), (b, clear)) = (hit(80), hit(115));
        assert!(b > 1.15 * a && clear > 1.1 * dull, "{a} {b} {dull} {clear}");
    }

    #[test]
    fn little_aliasing_on_a_high_note() {
        for blend in [0.0, 100.0] {
            let mut s = plain(&[("blend", blend), ("width", 40.0)]);
            s.midi(0x90, 96, 80, 0);
            render(&mut s, 4800);
            let x = render(&mut s, 24_000);
            let f = 2093.0;
            let worst = (1..11).map(|n| tone(&x, f * (n as f32 + 0.5))).fold(0.0, f64::max);
            assert!(20.0 * (worst / tone(&x, f)).log10() < -50.0, "{blend}: {}", 20.0 * (worst / tone(&x, f)).log10());
        }
    }

    #[test]
    fn all_notes_off_lets_it_fade_and_all_sound_off_cuts_it() {
        let after = |cc: u8| {
            let mut s = plain(&[("release", 4000.0)]);
            assert!(render(&mut s, 512).iter().all(|v| *v == 0.0));
            s.midi(0x90, 48, 80, 0);
            render(&mut s, 4800);
            s.midi(0xB0, cc, 0, 0);
            render(&mut s, 9600);
            rms(&render(&mut s, 512))
        };
        assert!(after(123) > 0.02 && after(120) == 0.0, "{} {}", after(123), after(120));
    }

    #[test]
    fn stays_under_full_scale_with_everything_up() {
        for sway in 0..3 {
            let mut s = prepared(&[("blend", 50.0), ("sub", 100.0), ("noise", 100.0), ("resonance", 100.0), ("env", 100.0), ("amount", 100.0), ("rate", 30.0), ("sway", sway as f32), ("sustain", 100.0), ("level", 6.0)]);
            let mut peak = 0.0f32;
            for k in [0, 24, 60, 127] {
                s.midi(0x90, k, 127, 0);
                peak = render(&mut s, 24_000).iter().fold(peak, |a, v| a.max(v.abs()));
            }
            assert!(peak <= 1.0, "{peak}");
        }
    }
}
