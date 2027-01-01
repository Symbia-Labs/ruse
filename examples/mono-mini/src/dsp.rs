//! RUSE Mini: one voice. Three oscillators, noise and the synthesizer's own output are mixed into a transistor ladder and
//! an amplifier, each with an envelope, at twice the plugin's rate. The third oscillator can leave the keys and run slowly,
//! and it or the noise can move the pitch of the other two and the filter. A note that overlaps the last one glides to its
//! pitch without starting the envelopes again. The latest key down plays.

use crate::Params;
use ruse_core::{ProcessContext, Setup};
use ruse_synth::{note_hz, smooth, Drift, Envelope, Halfband, Held, HighPass, Noise, Osc, Queue, Shape, Times, TransistorLadder};

/// A note-on at this velocity or above is an accent.
pub const ACCENT_VELOCITY: u8 = 100;
/// How far the filter's envelope opens it at full Contour, in octaves.
const CONTOUR_OCTAVES: f32 = 7.0;
/// Full modulation: semitones either way, and octaves of cutoff either way.
const MOD_SEMITONES: f32 = 12.0;
const MOD_OCTAVES: f32 = 4.0;
/// Full drift, in semitones either way.
const DRIFT_SEMITONES: f32 = 0.12;
/// A full accent: how many octaves it adds to the filter's envelope, and how much louder it is.
const ACCENT_OCTAVES: f32 = 2.0;
const ACCENT_GAIN: f32 = 0.9;
/// How fast the sound stops with Release off, to a tenth, in ms.
const STOP_MS: f32 = 14.0;
/// One oscillator at full level, against the voltage where the ladder starts to saturate.
const MIX: f32 = 0.75;
/// The key where key tracking moves nothing.
const CENTER_KEY: f32 = 48.0;
/// The ladder hears this much noise whatever the mixer says, so that it can start to sing with nothing going in.
const HISS: f32 = 1e-4;
/// Below this the voice stops.
const SILENT: f32 = 1e-5;
/// The duty of the square and the two pulses.
const WIDTHS: [f32; 3] = [0.48, 0.3, 0.16];

/// The shape, pulse width and sign of a choice. Oscillator 3 has a falling saw in place of the shark's fin, which is the
/// more useful one for modulation.
fn wave(choice: usize, third: bool) -> (Shape, f32, f32) {
    match choice {
        0 => (Shape::Triangle, 0.5, 1.0),
        1 if third => (Shape::Saw, 0.5, -1.0),
        1 => (Shape::Shark, 0.5, 1.0),
        2 => (Shape::Saw, 0.5, 1.0),
        // A pulse carries more level than a saw.
        n => (Shape::Pulse, WIDTHS[(n - 3).min(2)], 0.7),
    }
}

#[derive(Clone, Copy)]
enum Act {
    On(u8, u8),
    Off(u8),
    Bend(f32),
    /// All Sound Off or All Notes Off.
    Stop,
}

/// How many knobs glide to what they ask for, so a turned one doesn't step.
const KNOBS: usize = 11;

pub struct State {
    /// The voice's rate, twice the plugin's.
    rate: f32,
    queue: Queue<Act, 128>,
    held: Held,
    oscs: [Osc; 3],
    drift: [Drift; 3],
    noise: Noise,
    ladder: TransistorLadder,
    before: HighPass,
    after: HighPass,
    down: Halfband,
    gate: bool,
    sounding: bool,
    accented: bool,
    note: f32,
    target: f32,
    bend: f32,
    filter: Envelope,
    amp: Envelope,
    /// The accent, smoothed, and the last output, for Feedback.
    boost: f32,
    last: f32,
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
            // The oscillators never start together, and no note resets them.
            oscs: [Osc::at(0.0), Osc::at(0.37), Osc::at(0.71)],
            drift: [Drift::new(1, rate), Drift::new(2, rate), Drift::new(3, rate)],
            noise: Noise::new(4),
            ladder: TransistorLadder::new(rate),
            before: HighPass::new(8.0, rate),
            after: HighPass::new(12.0, rate),
            down: Halfband::default(),
            gate: false,
            sounding: false,
            accented: false,
            note: 36.0,
            target: 36.0,
            bend: 0.0,
            filter: Envelope::default(),
            amp: Envelope::default(),
            boost: 0.0,
            last: 0.0,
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

    /// `every` is whether notes that don't overlap glide too.
    fn act(&mut self, act: Act, every: bool) {
        match act {
            Act::On(key, velocity) => {
                self.held.press(key);
                self.target = key as f32;
                self.accented = velocity >= ACCENT_VELOCITY;
                if !self.gate {
                    self.gate = true;
                    self.sounding = true;
                    if !every {
                        self.note = self.target;
                    }
                    self.filter.start();
                    self.amp.start();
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
        self.filter.reset();
        self.amp.reset();
        (self.boost, self.last) = (0.0, 0.0);
    }

    pub fn process(&mut self, p: &Params, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        let rate = self.rate;
        let waves = [wave(p.osc1_wave(), false), wave(p.osc2_wave(), false), wave(p.osc3_wave(), true)];
        // 8' plays the key as written. Oscillator 3 has Low before the others' ranges.
        let octave = |range: usize| (range as f32 - 2.0) * 12.0;
        let low = p.osc3_range() == 0;
        let tunes = [octave(p.osc1_range()), octave(p.osc2_range()) + p.osc2_tune(), octave(p.osc3_range()) - 12.0 + p.osc3_tune()];
        let track = p.key_track() as f32 / 3.0;
        let pink = p.noise_color() == 1;
        let (to_pitch, to_filter) = (p.mod_pitch(), p.mod_filter());
        let every = p.glide_on() == 1;
        let accent = p.accent() / 100.0;
        let wander = p.drift() / 100.0 * DRIFT_SEMITONES;
        let depth = p.mod_amount() / 100.0;
        let goal = [
            p.osc1_level() / 100.0 * MIX,
            p.osc2_level() / 100.0 * MIX,
            p.osc3_level() / 100.0 * MIX,
            p.noise() / 100.0 * MIX,
            p.feedback() / 100.0 * 2.5,
            // Squared, so the first half of the wheel is fine enough for vibrato.
            depth * depth,
            p.mod_mix() / 100.0,
            p.cutoff().log2(),
            // The last tenth of the travel is past the edge, where the filter sings.
            p.emphasis() / 100.0 * 1.1,
            p.contour() / 100.0 * CONTOUR_OCTAVES,
            10f32.powf(p.level() / 20.0),
        ];
        let mut knobs = self.knobs.unwrap_or(goal);
        // Coefficients at the voice's rate.
        let glide = smooth(p.glide() / 3.0, rate);
        let (turn, soft) = (smooth(8.0, rate), smooth(2.0, rate));
        let (filter_out, amp_out) = if p.release() { (p.filter_decay(), p.decay()) } else { (STOP_MS, STOP_MS) };
        let filter_times = Times::new(p.filter_attack(), p.filter_decay(), p.filter_sustain() / 100.0, filter_out, rate);
        let amp_times = Times::new(p.attack(), p.decay(), p.sustain() / 100.0, amp_out, rate);

        let frames = channels.first().map(|c| c.len()).unwrap_or(0);
        let mut next = 0;
        for i in 0..frames {
            while let Some(act) = self.queue.due(next, i) {
                self.act(act, every);
                next += 1;
            }
            let mut pair = [0.0f32; 2];
            for out in pair.iter_mut() {
                for (k, g) in knobs.iter_mut().zip(goal) {
                    *k += (g - *k) * turn;
                }
                if !self.sounding {
                    continue;
                }
                let [l1, l2, l3, hiss, feedback, depth, mix, cutoff, emphasis, contour, level] = knobs;
                self.note += (self.target - self.note) * glide;
                let on = if self.accented { accent } else { 0.0 };
                self.boost += (on - self.boost) * soft;
                let open = self.filter.next(self.gate, &filter_times);
                let loud = self.amp.next(self.gate, &amp_times);

                let base = self.note + self.bend + p.tune();
                let noise = if pink { self.noise.pink() } else { self.noise.white() };
                let d = self.drift.each_mut().map(|d| d.wander() * wander);
                let hz3 = if low { p.rate() } else { note_hz(base + tunes[2] + d[2]) };
                let (shape, width, sign) = waves[2];
                let x3 = self.oscs[2].next(shape, hz3, width, rate) * sign;
                let sway = (x3 + (noise - x3) * mix) * depth;
                let bend = if to_pitch { sway * MOD_SEMITONES } else { 0.0 };
                let mut x = x3 * l3 + noise * hiss;
                for (n, l) in [(0, l1), (1, l2)] {
                    let (shape, width, sign) = waves[n];
                    x += self.oscs[n].next(shape, note_hz(base + tunes[n] + d[n] + bend), width, rate) * sign * l;
                }
                // The mixer hears the output again, held to what the circuit could send back.
                x += (self.last * feedback).tanh();
                let x = self.before.next(x) + noise * HISS;

                let sweep = open * (contour + self.boost * ACCENT_OCTAVES) + if to_filter { sway * MOD_OCTAVES } else { 0.0 };
                let cutoff = (cutoff + sweep + (self.note - CENTER_KEY) / 12.0 * track).exp2().min(20_000.0);
                let y = self.ladder.next(x, cutoff, emphasis);
                // Emphasis takes level away below the cutoff. Some of that loss is the sound of it, so half comes back.
                let y = self.after.next(y * (1.0 + 2.0 * emphasis)) * loud * (1.0 + self.boost * ACCENT_GAIN);
                self.last = y;
                // The curve keeps every setting under full scale.
                *out = (y * 1.15).tanh() * 0.62 * level;
            }
            let s = if self.sounding { self.down.next(pair[0], pair[1]) } else { 0.0 };
            if self.sounding && !self.gate && self.amp.level() < SILENT {
                self.silence();
            }
            for c in channels.iter_mut() {
                c[i] = s;
            }
        }
        // Anything past the end of a short block happens at the end of it.
        while let Some(act) = self.queue.due(next, usize::MAX) {
            self.act(act, every);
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
    use crate::MonoMini;
    use ruse_core::{Plugin, ProcessContext, Setup};

    const RATE: f32 = 48_000.0;
    /// One steady oscillator through an open filter.
    const PLAIN: [(&str, f32); 8] = [("osc1_range", 2.0), ("osc2_level", 0.0), ("drift", 0.0), ("emphasis", 0.0), ("contour", 0.0), ("cutoff", 12_000.0), ("sustain", 100.0), ("key_track", 0.0)];

    fn prepared(set: &[(&str, f32)]) -> MonoMini {
        let mut s = MonoMini::new();
        for (id, v) in set {
            s.params().set_plain(id, *v).unwrap();
        }
        s.prepare(&Setup { sample_rate: RATE, max_block: 512, channels: 2 });
        s
    }

    fn plain(more: &[(&str, f32)]) -> MonoMini {
        prepared(&[&PLAIN[..], more].concat())
    }

    fn render(s: &mut MonoMini, frames: usize) -> Vec<f32> {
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

    fn bright(x: &[f32]) -> f32 {
        x.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>().sqrt() / rms(x)
    }

    /// The sound of key 45 from a tenth of a second in.
    fn held(s: &mut MonoMini, frames: usize) -> Vec<f32> {
        s.midi(0x90, 45, 80, 0);
        render(s, 4800);
        render(s, frames)
    }

    #[test]
    fn every_wave_and_range_plays_in_tune() {
        for wave in 0..6 {
            let x = held(&mut plain(&[("osc1_wave", wave as f32)]), 24_000);
            let at = tone(&x, 110.0);
            assert!(at > 0.05 && at > 20.0 * tone(&x, 104.0) && at > 20.0 * tone(&x, 117.0), "wave {wave}: {at}");
        }
        for range in 0..5 {
            let x = held(&mut plain(&[("osc1_range", range as f32), ("osc1_wave", 0.0)]), 48_000);
            let hz = 110.0 * 2f32.powi(range - 2);
            assert!(tone(&x, hz) > 0.9 * tone(&x, hz / 2.0).max(tone(&x, hz * 2.0)).max(0.05), "range {range}");
        }
    }

    #[test]
    fn the_second_and_third_oscillators_tune_against_the_first() {
        for n in ["2", "3"] {
            let (range, tune, level) = (format!("osc{n}_range"), format!("osc{n}_tune"), format!("osc{n}_level"));
            let at = if n == "2" { 2.0 } else { 3.0 };
            let x = held(&mut plain(&[("osc1_level", 0.0), (&range, at), (&tune, 7.0), (&level, 80.0)]), 24_000);
            let fifth = 110.0 * 2f32.powf(7.0 / 12.0);
            assert!(tone(&x, fifth) > 0.05 && tone(&x, fifth) > 20.0 * tone(&x, 110.0), "{n}");
        }
    }

    #[test]
    fn at_full_emphasis_the_filter_alone_plays_the_keys() {
        // No oscillators: with full tracking, the cutoff moves with the keys from 440 Hz at key 48.
        let mut s = plain(&[("osc1_level", 0.0), ("emphasis", 100.0), ("cutoff", 440.0), ("key_track", 3.0)]);
        s.midi(0x90, 60, 80, 0);
        render(&mut s, 24_000);
        let x = render(&mut s, 24_000);
        let best = (800..960).step_by(4).max_by(|a, b| tone(&x, *a as f32).total_cmp(&tone(&x, *b as f32))).unwrap();
        assert!((840..=884).contains(&best) && rms(&x) > 0.05, "{best} Hz, {}", rms(&x));
    }

    #[test]
    fn overlapping_notes_glide_and_the_choice_makes_every_note_glide() {
        // The pitch 15 ms after an octave jump.
        let pitch = |slid: bool, every: f32| {
            let mut s = plain(&[("glide", 200.0), ("glide_on", every)]);
            s.midi(0x90, 45, 80, 0);
            render(&mut s, 12_000);
            if !slid {
                s.midi(0x80, 45, 0, 0);
            }
            s.midi(0x90, 57, 80, 0);
            render(&mut s, 720);
            s.state.note
        };
        assert!((46.5..48.5).contains(&pitch(true, 0.0)), "{}", pitch(true, 0.0));
        assert_eq!(pitch(false, 0.0), 57.0);
        assert!((46.5..48.5).contains(&pitch(false, 1.0)));
    }

    #[test]
    fn a_slid_note_does_not_start_the_envelopes_again() {
        let mut s = prepared(&[]);
        s.midi(0x90, 45, 80, 0);
        render(&mut s, 12_000);
        let before = s.state.filter.level();
        s.midi(0x90, 47, 80, 0);
        render(&mut s, 10);
        assert!(s.state.filter.level() < before);
        s.midi(0x80, 47, 0, 0);
        render(&mut s, 10);
        assert!(s.state.gate, "the first key is still down");
        assert_eq!(s.state.target, 45.0);
    }

    #[test]
    fn the_contour_closes_the_filter_and_an_accent_opens_it_further() {
        let hit = |velocity: u8| {
            let mut s = prepared(&[("accent", 100.0), ("cutoff", 150.0), ("drift", 0.0)]);
            s.midi(0x90, 45, velocity, 0);
            render(&mut s, 48_000)
        };
        let (soft, loud) = (hit(80), hit(110));
        assert!(bright(&soft[200..3000]) > 1.5 * bright(&soft[45_000..]));
        assert!(rms(&loud[..6000]) > 1.2 * rms(&soft[..6000]), "{} {}", rms(&loud[..6000]), rms(&soft[..6000]));
        assert!(bright(&loud[200..3000]) > 1.1 * bright(&soft[200..3000]));
    }

    #[test]
    fn a_low_third_oscillator_moves_pitch_or_filter() {
        // Vibrato spreads a steady tone; the filter's sway moves the level instead.
        let steady = |more: &[(&str, f32)]| tone(&held(&mut plain(&[&[("osc1_wave", 0.0), ("osc3_range", 0.0), ("rate", 6.0)], more].concat()), 48_000), 110.0);
        let still = steady(&[]);
        assert!(steady(&[("mod_amount", 50.0)]) < 0.7 * still);
        assert!((steady(&[("mod_amount", 50.0), ("mod_pitch", 0.0)]) / still - 1.0).abs() < 0.01);
        let sway = |on: f32| {
            let x = held(&mut plain(&[("osc3_range", 0.0), ("rate", 4.0), ("cutoff", 200.0), ("mod_amount", 70.0), ("mod_pitch", 0.0), ("mod_filter", on)]), 48_000);
            let levels: Vec<f32> = x.chunks(2400).map(rms).collect();
            levels.iter().cloned().fold(0.0, f32::max) / levels.iter().cloned().fold(9.0, f32::min)
        };
        assert!(sway(1.0) > 1.5 * sway(0.0), "{} {}", sway(1.0), sway(0.0));
    }

    #[test]
    fn noise_and_feedback_are_heard() {
        let noise = held(&mut plain(&[("osc1_level", 0.0), ("noise", 80.0)]), 24_000);
        assert!(rms(&noise) > 0.05 && tone(&noise, 110.0) < 0.1 * rms(&noise) as f64);
        let (without, with) = (held(&mut plain(&[("cutoff", 400.0)]), 24_000), held(&mut plain(&[("cutoff", 400.0), ("feedback", 60.0)]), 24_000));
        assert!((rms(&with) / rms(&without) - 1.0).abs() > 0.05, "{} {}", rms(&with), rms(&without));
    }

    #[test]
    fn release_lets_the_sound_fall_at_its_decay() {
        let after = |release: f32| {
            let mut s = plain(&[("release", release), ("decay", 500.0)]);
            held(&mut s, 2400);
            s.midi(0x80, 45, 0, 0);
            render(&mut s, 4800);
            rms(&render(&mut s, 2400))
        };
        assert!(after(1.0) > 0.05 && after(0.0) < 1e-4, "{} {}", after(1.0), after(0.0));
    }

    #[test]
    fn little_aliasing_on_a_high_note() {
        // Key 96 is 2093 Hz at 8'. Everything it makes is a multiple of that, so what folds shows between.
        let mut s = plain(&[]);
        s.midi(0x90, 96, 80, 0);
        render(&mut s, 4800);
        let x = render(&mut s, 24_000);
        let f = 2093.0;
        let worst = (1..11).map(|n| tone(&x, f * (n as f32 + 0.5))).fold(0.0, f64::max);
        assert!(20.0 * (worst / tone(&x, f)).log10() < -50.0, "{}", 20.0 * (worst / tone(&x, f)).log10());
    }

    #[test]
    fn stays_under_full_scale_with_everything_up() {
        let mut s = prepared(&[("osc1_level", 100.0), ("osc2_level", 100.0), ("osc3_level", 100.0), ("noise", 100.0), ("feedback", 100.0), ("emphasis", 100.0), ("contour", 100.0), ("mod_amount", 100.0), ("mod_filter", 1.0), ("accent", 100.0)]);
        for key in [24, 48, 96, 127] {
            s.midi(0x90, key, 127, 0);
            let peak = render(&mut s, 24_000).iter().fold(0.0f32, |a, v| a.max(v.abs()));
            assert!(peak <= 1.0, "key {key}: {peak}");
        }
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
