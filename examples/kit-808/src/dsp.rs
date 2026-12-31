//! RUSE 808: MIDI notes on the General MIDI drum map play synthesized voices, and a closed hat chokes a
//! ringing open hat.

mod voice;

use crate::Params;
use ruse_core::{ProcessContext, Setup};
use voice::{Drum, Shape, Voice};

const VOICES: usize = 32;
const PENDING: usize = 128;

#[derive(Clone, Copy)]
enum Act {
    Hit { drum: Drum, velocity: f32 },
    /// All Sound Off or All Notes Off.
    Stop,
}

pub struct State {
    rate: f32,
    voices: Vec<Voice>,
    /// What to do in the next block and the frame to do it at, in that order.
    pending: [(u32, Act); PENDING],
    count: usize,
}

fn shape(p: &Params) -> Shape {
    Shape {
        tune: 2f32.powf(p.tune() / 12.0),
        kick_decay: p.kick_decay() / 100.0,
        snappy: p.snappy() / 100.0,
        hat_decay: p.hat_decay() / 100.0,
    }
}

impl State {
    pub fn new() -> Self {
        State {
            rate: 48_000.0,
            voices: Vec::with_capacity(VOICES),
            pending: [(0, Act::Stop); PENDING],
            count: 0,
        }
    }

    pub fn prepare(&mut self, setup: &Setup) {
        self.rate = setup.sample_rate;
        self.voices.clear();
        self.count = 0;
    }

    pub fn latency_samples(&self) -> u32 {
        0
    }

    pub fn tail_samples(&self) -> u32 {
        0
    }

    /// Keeps the messages in the order they fall in the block. When the queue is full, a hit is dropped and a
    /// stop takes the last place.
    fn queue(&mut self, offset: u32, act: Act) {
        if self.count == PENDING {
            if matches!(act, Act::Hit { .. }) {
                return;
            }
            self.count -= 1;
        }
        let at = self.pending[..self.count].partition_point(|p| p.0 <= offset);
        self.pending.copy_within(at..self.count, at + 1);
        self.pending[at] = (offset, act);
        self.count += 1;
    }

    /// One MIDI message, `offset` frames into the next block.
    pub fn midi(&mut self, status: u8, data1: u8, data2: u8, offset: u32) {
        match status & 0xF0 {
            0x90 if data2 > 0 => {
                if let Some(drum) = Drum::for_note(data1) {
                    self.queue(offset, Act::Hit { drum, velocity: data2 as f32 / 127.0 });
                }
            }
            0xB0 if data1 == 120 || data1 == 123 => self.queue(offset, Act::Stop),
            _ => {}
        }
    }

    fn act(&mut self, act: Act, shape: Shape) {
        match act {
            Act::Stop => {
                for v in self.voices.iter_mut() {
                    v.choke();
                }
            }
            Act::Hit { drum, velocity } => {
                if drum == Drum::ClosedHat {
                    for v in self.voices.iter_mut().filter(|v| v.drum == Drum::OpenHat) {
                        v.choke();
                    }
                }
                if self.voices.len() == VOICES {
                    // A voice that has died away in this block, otherwise the oldest.
                    let gone = self.voices.iter().position(|v| v.done()).unwrap_or(0);
                    self.voices.remove(gone);
                }
                self.voices.push(Voice::new(drum, velocity, self.rate, shape));
            }
        }
    }

    pub fn process(&mut self, p: &Params, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        let shape = shape(p);
        let gain = 10f32.powf(p.level() / 20.0) * 0.5;
        let frames = channels.first().map(|c| c.len()).unwrap_or(0);
        let mut next = 0;
        for i in 0..frames {
            while next < self.count && self.pending[next].0 as usize <= i {
                self.act(self.pending[next].1, shape);
                next += 1;
            }
            let mut sum = 0.0;
            for v in self.voices.iter_mut() {
                match v.sample() {
                    Some(x) => sum += x,
                    None => v.choke_now(),
                }
            }
            let s = (sum * gain).clamp(-1.0, 1.0);
            for c in channels.iter_mut() {
                c[i] = s;
            }
        }
        // Anything past the end of a short block happens at the end of it.
        while next < self.count {
            self.act(self.pending[next].1, shape);
            next += 1;
        }
        self.count = 0;
        self.voices.retain(|v| !v.done());
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kit808;
    use ruse_core::Plugin;

    fn render(kit: &mut Kit808, frames: usize) -> Vec<f32> {
        let mut l = vec![0.0f32; frames];
        let mut r = vec![0.0f32; frames];
        {
            let mut chans: Vec<&mut [f32]> = vec![&mut l, &mut r];
            kit.process(&mut chans, &ProcessContext::offline(48_000.0));
        }
        l
    }

    fn prepared() -> Kit808 {
        let mut k = Kit808::new();
        k.prepare(&Setup { sample_rate: 48_000.0, max_block: 512, channels: 2 });
        k
    }

    #[test]
    fn silent_until_a_note() {
        let mut k = prepared();
        assert!(render(&mut k, 512).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_kick_note_sounds_at_its_offset() {
        let mut k = prepared();
        k.midi(0x99, 36, 127, 100);
        let out = render(&mut k, 512);
        assert!(out[..100].iter().all(|s| *s == 0.0), "sound before the offset");
        assert!(out[100..].iter().any(|s| s.abs() > 0.01), "no sound after it");
    }

    #[test]
    fn note_offs_and_unknown_notes_are_ignored() {
        let mut k = prepared();
        k.midi(0x89, 36, 0, 0);
        k.midi(0x99, 60, 100, 0);
        k.midi(0x99, 36, 0, 0);
        assert!(render(&mut k, 512).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn closed_hat_chokes_open_hat() {
        let mut k = prepared();
        k.midi(0x99, 46, 127, 0);
        render(&mut k, 4800);
        k.midi(0x99, 42, 127, 0);
        for _ in 0..10 {
            render(&mut k, 4800);
        }
        assert!(k.state.voices.iter().all(|v| v.drum != Drum::OpenHat));
    }

    #[test]
    fn all_sound_off_silences() {
        let mut k = prepared();
        k.midi(0x99, 49, 127, 0);
        render(&mut k, 4800);
        k.midi(0xB9, 120, 0, 0);
        for _ in 0..10 {
            render(&mut k, 4800);
        }
        assert!(k.state.voices.is_empty());
    }

    #[test]
    fn a_stop_lands_where_it_falls_even_when_the_queue_is_full() {
        let mut k = prepared();
        for i in 0..200 {
            k.midi(0x99, 36, 127, 400 - i);
        }
        k.midi(0xB9, 120, 0, 500);
        assert_eq!(k.state.count, PENDING);
        assert!(k.state.pending.windows(2).all(|w| w[0].0 <= w[1].0));
        render(&mut k, 512);
        for _ in 0..10 {
            render(&mut k, 4800);
        }
        assert!(k.state.voices.is_empty());
    }

    #[test]
    fn instrument_with_outputs_only() {
        let k = Kit808::new();
        assert!(k.is_instrument());
        assert!(k.layout().inputs.is_empty());
        assert!(k.layout().accepts(&[], &[2]));
    }
}
