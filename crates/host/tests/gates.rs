//! Each gate has a plugin written to fail it, so a gate that goes quiet shows up here.

use ruse_core::{BusInfo, Channels, Layout, ParamInfo, ParamSet, Plugin, ProcessContext, Setup};
use ruse_host::alloc::CountingAlloc;
use ruse_host::gates::{self, Gate};
use std::sync::atomic::{AtomicU64, Ordering};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

static COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    Alloc,
    Nan,
    Random,
    BlockDependent,
    Undescribed,
    Panics,
    /// A filter state that decays by half every sample and is never flushed.
    Subnormal,
    /// 60 dB of gain, but only with the level part way between its limits, as when two feedback paths line up.
    Runaway,
}

const LAYOUT: Layout = Layout {
    inputs: &[BusInfo {
        name: "Main",
        channels: Channels::Range { min: 1, max: 8 },
    }],
    outputs: &[BusInfo {
        name: "Main",
        channels: Channels::SameAsInput,
    }],
};

struct Probe {
    params: ParamSet,
    fault: Fault,
    // Per channel, so the result does not depend on how the host orders the channels and blocks.
    state: [f32; 8],
}

impl Probe {
    fn new(fault: Fault) -> Self {
        let level = match fault {
            Fault::Undescribed => ParamInfo::knob("level", "Level", "dB", -60.0, 12.0, 0.0),
            Fault::Panics => ParamInfo::knob("level", "Level", "dB", 0.0, 1.0, 5.0),
            _ => ParamInfo {
                description: "Output level.",
                ..ParamInfo::knob("level", "Level", "dB", -60.0, 12.0, 0.0)
            },
        };
        Probe {
            params: ParamSet::new(&[level]),
            fault,
            state: [0.0; 8],
        }
    }
}

impl Plugin for Probe {
    fn layout(&self) -> Layout {
        LAYOUT
    }

    fn params(&self) -> &ParamSet {
        &self.params
    }

    fn prepare(&mut self, _setup: &Setup) {}

    fn process(&mut self, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        let level = self.params.at(0).get();
        for (c, ch) in channels.iter_mut().enumerate() {
            match self.fault {
                Fault::Alloc => {
                    let v: Vec<f32> = Vec::with_capacity(8);
                    std::hint::black_box(&v);
                }
                Fault::BlockDependent => {
                    if let Some(first) = ch.first_mut() {
                        *first = 0.0;
                    }
                }
                _ => {}
            }
            for s in ch.iter_mut() {
                match self.fault {
                    Fault::Nan if level >= 11.9 => *s = f32::NAN,
                    Fault::Runaway if (-40.0..=-20.0).contains(&level) => *s *= 1000.0,
                    Fault::Random => *s += COUNTER.fetch_add(1, Ordering::Relaxed) as f32 * 1e-9,
                    Fault::Subnormal => {
                        self.state[c] = self.state[c] * 0.5 + *s * 0.5;
                        *s = self.state[c];
                    }
                    _ => {}
                }
            }
        }
    }
}

fn verdict(gates: &[Gate], name: &str) -> bool {
    gates
        .iter()
        .find(|g| g.name == name)
        .unwrap_or_else(|| panic!("no gate named {}: {}", name, gates::report(gates)))
        .passed
}

#[test]
fn a_clean_plugin_passes_every_gate() {
    let g = gates::run_all(|| Probe::new(Fault::None));
    println!("{}", gates::report(&g));
    assert_eq!(g.len(), 7);
    assert!(gates::all_passed(&g));
}

#[test]
fn a_decaying_state_that_is_never_flushed_fails_no_subnormals() {
    let g = gates::run_all(|| Probe::new(Fault::Subnormal));
    assert!(!verdict(&g, "no_subnormals"), "{}", gates::report(&g));
    assert!(verdict(&g, "finite_at_extremes"));
    assert!(verdict(&g, "block_size_independent"));
}

#[test]
fn ruse_gain_passes_every_gate() {
    let g = gates::run_all(ruse_gain::Gain::new);
    println!("{}", gates::report(&g));
    assert!(gates::all_passed(&g));
}

#[test]
fn allocation_in_process_fails_no_alloc() {
    let g = gates::run_all(|| Probe::new(Fault::Alloc));
    assert!(!verdict(&g, "no_alloc"), "{}", gates::report(&g));
    assert!(verdict(&g, "finite_at_extremes"));
}

#[test]
fn gain_that_runs_away_between_the_limits_fails_finite_at_extremes() {
    let g = gates::run_all(|| Probe::new(Fault::Runaway));
    let gate = g.iter().find(|g| g.name == "finite_at_extremes").unwrap();
    assert!(!gate.passed, "{}", gates::report(&g));
    assert!(gate.detail.contains("louder than its input"), "{}", gate.detail);
}

#[test]
fn nan_output_fails_finite_at_extremes() {
    let g = gates::run_all(|| Probe::new(Fault::Nan));
    assert!(!verdict(&g, "finite_at_extremes"), "{}", gates::report(&g));
    assert!(verdict(&g, "no_alloc"));
}

#[test]
fn unseeded_randomness_fails_repeatable() {
    let g = gates::run_all(|| Probe::new(Fault::Random));
    assert!(!verdict(&g, "repeatable"), "{}", gates::report(&g));
}

#[test]
fn output_that_depends_on_the_block_size_fails() {
    let g = gates::run_all(|| Probe::new(Fault::BlockDependent));
    assert!(!verdict(&g, "block_size_independent"), "{}", gates::report(&g));
    assert!(verdict(&g, "repeatable"));
}

#[test]
fn a_parameter_without_a_description_fails() {
    let g = gates::run_all(|| Probe::new(Fault::Undescribed));
    assert!(!verdict(&g, "parameters_described"), "{}", gates::report(&g));
}

#[test]
fn a_refused_declaration_is_reported_not_propagated() {
    let g = gates::run_all(|| Probe::new(Fault::Panics));
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].name, "construct");
    assert!(!g[0].passed);
}

// Instruments.

#[derive(Clone, Copy, PartialEq)]
enum SynthFault {
    None,
    /// Never makes a sound.
    Mute,
    /// Sounds with no key down.
    Drones,
    /// Starts each note at the top of the block it arrives in.
    IgnoresOffsets,
    /// Rings on after every key is released.
    Stuck,
    /// Allocates for each note.
    Allocates,
    /// The voices add up with no limit on their level.
    TooLoud,
    /// Declares an audio input.
    HasInput,
}

const SYNTH_LAYOUT: Layout = Layout {
    inputs: &[],
    outputs: &[BusInfo {
        name: "Main",
        channels: Channels::Range { min: 1, max: 2 },
    }],
};

/// One sine for each key, with a short ramp up and down.
struct Synth {
    params: ParamSet,
    fault: SynthFault,
    rate: f32,
    pending: Vec<(u32, u8, u8)>,
    down: [bool; 128],
    level: [f32; 128],
    phase: [f32; 128],
}

impl Synth {
    fn new(fault: SynthFault) -> Self {
        Synth {
            params: ParamSet::new(&[ParamInfo {
                description: "Output level.",
                ..ParamInfo::knob("level", "Level", "dB", -24.0, 0.0, -12.0)
            }]),
            fault,
            rate: 48000.0,
            pending: Vec::with_capacity(512),
            down: [false; 128],
            level: [0.0; 128],
            phase: [0.0; 128],
        }
    }
}

impl Plugin for Synth {
    fn layout(&self) -> Layout {
        if self.fault == SynthFault::HasInput {
            LAYOUT
        } else {
            SYNTH_LAYOUT
        }
    }

    fn params(&self) -> &ParamSet {
        &self.params
    }

    fn prepare(&mut self, setup: &Setup) {
        self.rate = setup.sample_rate;
    }

    fn is_instrument(&self) -> bool {
        true
    }

    fn midi(&mut self, status: u8, data1: u8, data2: u8, offset: u32) {
        if self.fault == SynthFault::Allocates {
            std::hint::black_box(vec![data1; 8]);
        }
        let on = match status & 0xF0 {
            0x90 => data2 > 0,
            0x80 => false,
            _ => return,
        };
        if on || self.fault != SynthFault::Stuck {
            let at = if self.fault == SynthFault::IgnoresOffsets { 0 } else { offset };
            self.pending.push((at, data1, on as u8));
        }
    }

    fn process(&mut self, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        let mut gain = 10f32.powf(self.params.at(0).get() / 20.0) * 0.1;
        if self.fault == SynthFault::TooLoud {
            gain *= 30.0;
        }
        let step = 1.0 / (0.005 * self.rate);
        for i in 0..channels[0].len() {
            for &(_, key, on) in self.pending.iter().filter(|p| p.0 as usize == i) {
                self.down[key as usize] = on == 1;
            }
            let mut sum = 0.0;
            for key in 0..128 {
                let target = if self.down[key] { 1.0 } else { 0.0 };
                self.level[key] += (target - self.level[key]).clamp(-step, step);
                if self.level[key] > 0.0 {
                    let hz = 440.0 * 2f32.powf((key as f32 - 69.0) / 12.0);
                    self.phase[key] = (self.phase[key] + hz / self.rate).fract();
                    sum += (self.phase[key] * std::f32::consts::TAU).sin() * self.level[key];
                }
            }
            if self.fault == SynthFault::Drones {
                sum += 0.5;
            }
            if self.fault == SynthFault::Mute {
                sum = 0.0;
            }
            for ch in channels.iter_mut() {
                ch[i] = sum * gain;
            }
        }
        self.pending.clear();
    }
}

fn synth_gates(fault: SynthFault) -> Vec<Gate> {
    let g = gates::run_all(move || Synth::new(fault));
    println!("{}", gates::report(&g));
    g
}

/// The faulty synth fails `gate` and says `why`.
fn synth_fails(fault: SynthFault, gate: &str, why: &str) {
    let g = synth_gates(fault);
    assert!(!verdict(&g, gate), "{} passed", gate);
    let detail = &g.iter().find(|g| g.name == gate).unwrap().detail;
    assert!(detail.contains(why), "{}", detail);
}

#[test]
fn a_clean_instrument_passes_every_gate_and_the_one_for_notes() {
    let g = synth_gates(SynthFault::None);
    assert!(gates::all_passed(&g));
    assert_eq!(g.len(), 8);
    assert!(verdict(&g, "plays_notes"));
}

#[test]
fn an_instrument_that_does_not_play_as_asked_fails_plays_notes() {
    synth_fails(SynthFault::Mute, "plays_notes", "makes a sound");
    synth_fails(SynthFault::Drones, "plays_notes", "before any note");
    synth_fails(SynthFault::IgnoresOffsets, "plays_notes", "before its offset");
    synth_fails(SynthFault::Stuck, "plays_notes", "still sounds");
}

#[test]
fn an_instrument_that_ignores_offsets_depends_on_the_block_size() {
    assert!(!verdict(&synth_gates(SynthFault::IgnoresOffsets), "block_size_independent"));
}

#[test]
fn an_allocation_for_a_note_fails_no_alloc() {
    synth_fails(SynthFault::Allocates, "no_alloc", "allocated");
}

#[test]
fn voices_that_add_up_too_loud_fail_finite_at_extremes() {
    synth_fails(SynthFault::TooLoud, "finite_at_extremes", "above +12 dBFS");
}

#[test]
fn an_instrument_with_an_audio_input_fails_layout() {
    synth_fails(SynthFault::HasInput, "layout", "output buses only");
}
