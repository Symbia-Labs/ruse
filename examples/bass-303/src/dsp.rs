//! RUSE 303: one voice. A saw or square goes through a diode ladder and an amplifier, at twice the plugin's rate.
//! A note that overlaps the last one slides to its pitch without starting the envelopes again. An accented note is
//! louder, closes the filter fast, and pushes the cutoff up through a slow stage that a run of accents charges.

use crate::Params;
use ruse_core::{ProcessContext, Setup};
use ruse_synth::{note_hz, smooth, DiodeLadder, Halfband, Held, HighPass, Osc, Queue, Shape};

/// A note-on at this velocity or above is an accent.
pub const ACCENT_VELOCITY: u8 = 100;
/// How far the envelope opens the filter at full Env mod, in octaves.
const ENV_OCTAVES: f32 = 5.0;
/// The stage accents charge: how slowly it fills and drains, and how many octaves a full one adds. One accent fills
/// about a quarter of it.
const CHARGE_MS: f32 = 150.0;
const CHARGE_OCTAVES: f32 = 5.0;
/// An accented note's filter decay, to a tenth, in ms.
const ACCENT_DECAY_MS: f32 = 200.0;
/// The amplifier: how fast it opens, falls while a key is held, and closes.
const ATTACK_MS: f32 = 1.5;
const HOLD_MS: f32 = 1500.0;
const RELEASE_MS: f32 = 6.0;
/// Below this the voice stops.
const SILENT: f32 = 1e-5;
/// How many time constants a decay takes to a tenth.
const TO_A_TENTH: f32 = std::f32::consts::LN_10;

#[derive(Clone, Copy)]
enum Act {
    On(u8, u8),
    Off(u8),
    Bend(f32),
    /// All Sound Off or All Notes Off.
    Stop,
}

pub struct State {
    /// The voice's rate, twice the plugin's.
    rate: f32,
    queue: Queue<Act, 128>,
    held: Held,
    osc: Osc,
    ladder: DiodeLadder,
    before: HighPass,
    after: HighPass,
    down: Halfband,
    gate: bool,
    sounding: bool,
    accented: bool,
    note: f32,
    target: f32,
    bend: f32,
    /// The filter envelope and its smoothed copy, the amplifier's level and its smoothed copy, the accent's charge.
    env: f32,
    env_out: f32,
    amp: f32,
    amp_out: f32,
    charge: f32,
    boost: f32,
    /// Knobs that glide, so a turned knob doesn't step: log2 cutoff, resonance, level, drive.
    knobs: Option<[f32; 4]>,
}

impl State {
    pub fn new() -> Self {
        State {
            rate: 96_000.0,
            queue: Queue::default(),
            held: Held::default(),
            osc: Osc::default(),
            ladder: DiodeLadder::new(96_000.0, 150.0),
            before: HighPass::default(),
            after: HighPass::default(),
            down: Halfband::default(),
            gate: false,
            sounding: false,
            accented: false,
            note: 36.0,
            target: 36.0,
            bend: 0.0,
            env: 0.0,
            env_out: 0.0,
            amp: 0.0,
            amp_out: 0.0,
            charge: 0.0,
            boost: 0.0,
            knobs: None,
        }
    }

    pub fn prepare(&mut self, setup: &Setup) {
        let rate = setup.sample_rate * 2.0;
        *self = State {
            rate,
            ladder: DiodeLadder::new(rate, 150.0),
            before: HighPass::new(30.0, rate),
            after: HighPass::new(20.0, rate),
            ..State::new()
        };
    }

    pub fn latency_samples(&self) -> u32 {
        0
    }

    pub fn tail_samples(&self) -> u32 {
        0
    }

    /// One MIDI message, `offset` frames into the next block.
    pub fn midi(&mut self, status: u8, data1: u8, data2: u8, offset: u32) {
        let act = match status & 0xF0 {
            0x90 if data2 > 0 => Act::On(data1, data2),
            0x80 | 0x90 => Act::Off(data1),
            0xE0 => Act::Bend(((data2 as i32 * 128 + data1 as i32) - 8192) as f32 / 8192.0 * 2.0),
            0xB0 if data1 == 120 || data1 == 123 => Act::Stop,
            _ => return,
        };
        self.queue.push(offset, act, matches!(act, Act::Off(_) | Act::Stop));
    }

    fn act(&mut self, act: Act) {
        match act {
            Act::On(key, velocity) => {
                self.held.press(key);
                self.target = key as f32;
                self.accented = velocity >= ACCENT_VELOCITY;
                if !self.gate {
                    self.gate = true;
                    self.note = self.target;
                    self.env = 1.0;
                    self.amp = 1.0;
                    if !self.sounding {
                        self.sounding = true;
                        self.osc = Osc::default();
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
            Act::Stop => {
                self.held.clear();
                self.gate = false;
            }
        }
    }

    fn silence(&mut self) {
        self.sounding = false;
        self.ladder.reset();
        self.before.reset();
        self.after.reset();
        self.down = Halfband::default();
        (self.env, self.env_out, self.amp, self.amp_out, self.boost) = (0.0, 0.0, 0.0, 0.0, 0.0);
    }

    pub fn process(&mut self, p: &Params, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        let rate = self.rate;
        let shape = if p.wave() >= 0.5 { Shape::Pulse } else { Shape::Saw };
        let env_mod = p.env_mod() / 100.0 * ENV_OCTAVES;
        let accent = p.accent() / 100.0;
        let goal = [p.cutoff().log2(), p.resonance() / 100.0, 10f32.powf(p.level() / 20.0), 10f32.powf(p.drive() / 20.0)];
        let mut knobs = self.knobs.unwrap_or(goal);
        // Coefficients at the voice's rate.
        let glide = smooth(p.slide() / 3.0, rate);
        let turn = smooth(8.0, rate);
        let close = 1.0 - smooth(p.decay() / TO_A_TENTH, rate);
        let close_accent = 1.0 - smooth(p.decay().min(ACCENT_DECAY_MS) / TO_A_TENTH, rate);
        let hold = 1.0 - smooth(HOLD_MS, rate);
        let (open, shut) = (smooth(ATTACK_MS, rate), smooth(RELEASE_MS, rate));
        let (charging, soft) = (smooth(CHARGE_MS, rate), smooth(2.0, rate));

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
                let on = if self.accented { accent } else { 0.0 };
                self.env *= if self.accented { close_accent } else { close };
                self.charge = ruse_synth::flush(self.charge + (self.env * on - self.charge) * charging);
                if !self.sounding {
                    continue;
                }
                self.note += (self.target - self.note) * glide;
                self.env_out += (self.env - self.env_out) * open;
                self.boost += (on - self.boost) * soft;
                self.amp *= hold;
                if self.gate {
                    self.amp_out += (self.amp - self.amp_out) * open;
                } else {
                    self.amp_out -= self.amp_out * shut;
                }

                let hz = note_hz(self.note + self.bend + p.tune());
                let x = self.osc.next(shape, hz, 0.48, rate);
                // A square carries more level than a saw.
                let x = self.before.next(if shape == Shape::Saw { x } else { x * 0.6 });
                // The envelope swings the cutoff mostly up and a little down, as the original does.
                let octaves = env_mod * (self.env_out - 0.15) + CHARGE_OCTAVES * self.charge;
                let cutoff = (knobs[0] + octaves).exp2().min(18_000.0);
                let y = self.ladder.next(x * 0.8, cutoff, knobs[1] * 0.97);
                let y = self.after.next(y) * self.amp_out * (1.0 + self.boost * (0.35 + 0.9 * self.env_out));
                // Feedback takes level away from everything but the peak, so resonance brings its own make-up.
                let y = y * 1.1 * (1.0 + 3.5 * knobs[1]);
                // Drive keeps its loudness roughly level, and the curve keeps every setting under full scale.
                let d = knobs[3];
                *out = (y * d).tanh() / d.powf(0.55) * 0.75 * knobs[2];
            }
            let s = if self.sounding { self.down.next(pair[0], pair[1]) } else { 0.0 };
            if self.sounding && !self.gate && self.amp_out < SILENT {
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
    use crate::Bass303;
    use ruse_core::{Plugin, ProcessContext, Setup};

    const RATE: f32 = 48_000.0;

    fn prepared(set: &[(&str, f32)]) -> Bass303 {
        let mut s = Bass303::new();
        for (id, v) in set {
            s.params().set_plain(id, *v).unwrap();
        }
        s.prepare(&Setup { sample_rate: RATE, max_block: 512, channels: 2 });
        s
    }

    fn render(s: &mut Bass303, frames: usize) -> Vec<f32> {
        let mut l = vec![0.0f32; frames];
        let mut r = vec![0.0f32; frames];
        s.process(&mut [&mut l, &mut r], &ProcessContext::offline(RATE));
        l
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

    #[test]
    fn plays_the_key_in_tune_for_both_waves() {
        for wave in [0.0, 1.0] {
            let mut s = prepared(&[("wave", wave), ("resonance", 0.0), ("cutoff", 2000.0)]);
            s.midi(0x90, 45, 80, 0);
            render(&mut s, 4800);
            let x = render(&mut s, 24_000);
            let at = tone(&x, 110.0);
            assert!(at > 0.05 && at > 20.0 * tone(&x, 104.0) && at > 20.0 * tone(&x, 117.0), "wave {wave}: {at}");
        }
    }

    #[test]
    fn overlapping_notes_slide_and_separate_notes_jump() {
        // The pitch 15 ms after an octave jump, from rising zero crossings of a nearly sine tone.
        let pitch = |slid: bool| {
            let mut s = prepared(&[("cutoff", 300.0), ("env_mod", 0.0), ("resonance", 0.0), ("slide", 200.0)]);
            s.midi(0x90, 45, 80, 0);
            render(&mut s, 12_000);
            if !slid {
                s.midi(0x80, 45, 0, 0);
            }
            s.midi(0x90, 57, 80, 0);
            render(&mut s, 720);
            s.state.note
        };
        assert!((46.5..48.5).contains(&pitch(true)), "{}", pitch(true));
        assert_eq!(pitch(false), 57.0);
    }

    #[test]
    fn a_slid_note_does_not_start_the_envelope_again() {
        let mut s = prepared(&[]);
        s.midi(0x90, 45, 80, 0);
        render(&mut s, 12_000);
        let before = s.state.env;
        s.midi(0x90, 47, 80, 0);
        render(&mut s, 10);
        assert!(s.state.env < before);
        s.midi(0x80, 47, 0, 0);
        render(&mut s, 10);
        assert!(s.state.gate, "the first key is still down");
        assert_eq!(s.state.target, 45.0);
    }

    #[test]
    fn an_accent_is_louder_and_brighter_and_repeats_build_up() {
        let hit = |velocity: u8, times: usize| {
            let mut s = prepared(&[("accent", 100.0)]);
            let mut out = Vec::new();
            for _ in 0..times {
                s.midi(0x90, 36, velocity, 0);
                out = render(&mut s, 3000);
                s.midi(0x80, 36, 0, 0);
                render(&mut s, 3000);
            }
            (out, s.state.charge)
        };
        let ((soft, _), (loud, one), (_, three)) = (hit(80, 1), hit(110, 1), hit(110, 3));
        assert!(rms(&loud) > 1.3 * rms(&soft), "{} {}", rms(&loud), rms(&soft));
        let bright = |x: &[f32]| x.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>().sqrt() / rms(x);
        assert!(bright(&loud) > 1.1 * bright(&soft), "{} {}", bright(&loud), bright(&soft));
        assert!(three > 1.2 * one, "{one} {three}");
    }

    #[test]
    fn the_envelope_closes_the_filter() {
        let mut s = prepared(&[("env_mod", 100.0), ("resonance", 0.0)]);
        s.midi(0x90, 36, 80, 0);
        let x = render(&mut s, 48_000);
        let high = |x: &[f32]| x.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>().sqrt() / rms(x);
        assert!(high(&x[500..5300]) > 1.5 * high(&x[43_000..]));
    }

    #[test]
    fn little_aliasing_on_a_high_note() {
        // Key 96 is 2093 Hz. Everything it makes is a multiple of that, so 21 kHz's fold at 25 kHz shows between.
        let mut s = prepared(&[("resonance", 0.0), ("cutoff", 4000.0), ("env_mod", 100.0), ("decay", 3000.0)]);
        s.midi(0x90, 96, 80, 0);
        render(&mut s, 4800);
        let x = render(&mut s, 24_000);
        let f = 2093.0;
        let worst = (1..11).map(|n| tone(&x, f * (n as f32 + 0.5))).fold(0.0, f64::max);
        assert!(20.0 * (worst / tone(&x, f)).log10() < -50.0, "{}", 20.0 * (worst / tone(&x, f)).log10());
    }

    #[test]
    fn silent_before_a_note_and_after_all_sound_off() {
        let mut s = prepared(&[]);
        assert!(render(&mut s, 512).iter().all(|v| *v == 0.0));
        s.midi(0x90, 36, 100, 100);
        let x = render(&mut s, 512);
        assert!(x[..100].iter().all(|v| *v == 0.0) && x[100..].iter().any(|v| v.abs() > 0.01));
        s.midi(0xB0, 120, 0, 0);
        render(&mut s, 9600);
        assert!(render(&mut s, 512).iter().all(|v| *v == 0.0));
    }
}
