//! What an instrument is played offline: a list of MIDI messages, each at a frame.

/// One MIDI message, `frame` frames after the render starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoteEvent {
    pub frame: usize,
    pub status: u8,
    pub data1: u8,
    pub data2: u8,
}

const NOTE_ON: u8 = 0x90;
const NOTE_OFF: u8 = 0x80;
const CONTROL: u8 = 0xB0;
const PITCH_BEND: u8 = 0xE0;

fn event(frame: usize, status: u8, data1: u8, data2: u8) -> NoteEvent {
    NoteEvent { frame, status, data1, data2 }
}

/// A note held from `start` for `length` frames.
fn held(out: &mut Vec<NoteEvent>, key: u8, start: usize, length: usize, velocity: u8) {
    out.push(event(start, NOTE_ON, key, velocity));
    out.push(event(start + length.max(1), NOTE_OFF, key, 0));
}

/// Puts the messages in the order they play. Two at the same frame keep the order they were added in.
fn ordered(mut events: Vec<NoteEvent>) -> Vec<NoteEvent> {
    events.sort_by_key(|e| e.frame);
    events
}

/// The ten keys the gates hold together: a chord over three octaves, whose lower keys are also drums on the
/// General MIDI map (kick, snare, closed hat, open hat, tom), so a drum machine sounds too.
pub const CHORD: [u8; 10] = [36, 38, 42, 46, 48, 55, 60, 64, 67, 72];

/// The ten-key chord at `velocity`, held from the first frame for `length` frames.
pub fn chord(length: usize, velocity: u8) -> Vec<NoteEvent> {
    let mut out = Vec::new();
    for key in CHORD {
        held(&mut out, key, 0, length, velocity);
    }
    ordered(out)
}

/// Every key from 0 to 127 in turn, spread over `frames` frames, each held for twice the gap between two.
pub fn every_key(frames: usize, velocity: u8) -> Vec<NoteEvent> {
    let gap = (frames / 128).max(1);
    let mut out = Vec::new();
    for key in 0..128usize {
        held(&mut out, key as u8, key * gap, gap * 2, velocity);
    }
    ordered(out)
}

/// All 128 keys at once at full velocity, far more than an instrument has voices for, released half way.
pub fn all_keys(frames: usize) -> Vec<NoteEvent> {
    let mut out = Vec::new();
    for key in 0..128u8 {
        held(&mut out, key, 0, frames / 2, 127);
    }
    ordered(out)
}

/// A short performance: notes at uneven times and velocities, some overlapping, a key struck again while it
/// sounds, a note-off sent as a note-on with velocity 0, the sustain pedal, the mod wheel and pitch bend.
/// It repeats until `frames`, and every key is released and the pedal is up by then.
pub fn performance(rate: f32, frames: usize) -> Vec<NoteEvent> {
    // Uneven on purpose, so notes start part way through a block at any block size.
    let at = |ms: f32| (ms * 0.001 * rate) as usize + 7;
    let pass = at(500.0);
    let mut out = Vec::new();
    let mut start = 0;
    while start == 0 || start + pass <= frames {
        let mut one = Vec::new();
        held(&mut one, 36, at(0.0), at(120.0), 112);
        held(&mut one, 60, at(3.0), at(210.0), 90);
        held(&mut one, 64, at(41.0), at(170.0), 70);
        held(&mut one, 42, at(83.0), at(20.0), 40);
        one.push(event(at(90.0), CONTROL, 64, 127));
        held(&mut one, 46, at(125.0), at(60.0), 127);
        // The same key again before it is released.
        held(&mut one, 60, at(151.0), at(90.0), 127);
        one.push(event(at(170.0), PITCH_BEND, 0, 96));
        one.push(event(at(175.0), CONTROL, 1, 80));
        held(&mut one, 38, at(203.0), at(50.0), 100);
        one.push(event(at(260.0), CONTROL, 64, 0));
        one.push(event(at(270.0), PITCH_BEND, 0, 64));
        one.push(event(at(275.0), CONTROL, 1, 0));
        one.push(event(at(290.0), NOTE_ON, 72, 1));
        one.push(event(at(340.0), NOTE_ON, 72, 0));
        out.extend(one.into_iter().map(|e| NoteEvent { frame: start + e.frame, ..e }).filter(|e| e.frame < frames.max(1)));
        start += pass;
    }
    out.extend(release(frames.saturating_sub(1)));
    ordered(out)
}

/// What a host sends to stop everything: the pedal up, each key released, then All Notes Off and All Sound Off.
pub fn release(frame: usize) -> Vec<NoteEvent> {
    let mut out = vec![event(frame, CONTROL, 64, 0)];
    out.extend((0..128u8).map(|key| event(frame, NOTE_OFF, key, 0)));
    out.push(event(frame, CONTROL, 123, 0));
    out.push(event(frame, CONTROL, 120, 0));
    out
}

/// Reads `KEY[:START[:LENGTH[:VELOCITY]]]`, separated by commas, with the start and the length in seconds.
/// `36,38:0.5,60:1:0.25:100` plays key 36 at once, 38 at half a second and 60 at one second for a quarter.
pub fn parse(spec: &str, rate: f32) -> Result<Vec<NoteEvent>, String> {
    let mut out = Vec::new();
    for note in spec.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let bad = || format!("'{}' is not a note. Use KEY:START:LENGTH:VELOCITY, such as 60:0.5:0.25:100, with the times in seconds", note);
        let parts: Vec<f32> = note.split(':').map(|p| p.trim().parse::<f32>()).collect::<Result<_, _>>().map_err(|_| bad())?;
        let get = |i: usize, or: f32| parts.get(i).copied().unwrap_or(or);
        let (key, start, length, velocity) = (get(0, -1.0), get(1, 0.0), get(2, 0.5), get(3, 100.0));
        let whole = |v: f32, lo: f32| v.fract() == 0.0 && (lo..=127.0).contains(&v);
        let time = |v: f32| (0.0..=3600.0).contains(&v);
        if parts.len() > 4 || !whole(key, 0.0) || !whole(velocity, 1.0) || !time(start) || !time(length) {
            return Err(bad());
        }
        held(&mut out, key as u8, (start * rate) as usize, (length * rate) as usize, velocity as u8);
    }
    if out.is_empty() {
        return Err("no notes given. Use KEY:START:LENGTH:VELOCITY, separated by commas".to_string());
    }
    Ok(ordered(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sounding(events: &[NoteEvent]) -> usize {
        let mut down = [false; 128];
        for e in events {
            match e.status & 0xF0 {
                NOTE_ON => down[e.data1 as usize] = e.data2 > 0,
                NOTE_OFF => down[e.data1 as usize] = false,
                _ => {}
            }
        }
        down.iter().filter(|d| **d).count()
    }

    #[test]
    fn every_pattern_is_in_order_and_releases_its_keys() {
        for events in [chord(100, 100), every_key(12800, 100), all_keys(1000), performance(48000.0, 24000), performance(48000.0, 96000)] {
            assert!(events.windows(2).all(|w| w[0].frame <= w[1].frame));
            assert_eq!(sounding(&events), 0);
        }
    }

    #[test]
    fn notes_are_read_with_defaults() {
        let n = parse("36, 60:0.5:0.25:90", 1000.0).unwrap();
        assert_eq!(n[0], event(0, NOTE_ON, 36, 100));
        assert_eq!(n[1], event(500, NOTE_OFF, 36, 0));
        assert_eq!(n[2], event(500, NOTE_ON, 60, 90));
        assert_eq!(n[3], event(750, NOTE_OFF, 60, 0));
        for bad in ["", "x", "128", "60:-1", "60:0:1:0", "60.5", "60:0:1:100:3", "60:nan"] {
            assert!(parse(bad, 1000.0).is_err(), "accepted {:?}", bad);
        }
    }
}
