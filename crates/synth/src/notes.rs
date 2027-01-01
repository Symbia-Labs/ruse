//! What a voice needs from MIDI: messages kept until their frame comes, and the keys that are down.

/// Messages waiting for their frame in the next block, in the order they fall.
pub struct Queue<T: Copy, const N: usize> {
    items: [Option<(u32, T)>; N],
    count: usize,
}

impl<T: Copy, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Queue { items: [None; N], count: 0 }
    }
}

impl<T: Copy, const N: usize> Queue<T, N> {
    /// Adds a message after any others at the same frame. A full queue drops it, unless `must` is set, as it should
    /// be for one that stops sound: then it takes the last place.
    pub fn push(&mut self, offset: u32, item: T, must: bool) {
        if self.count == N {
            if !must {
                return;
            }
            self.count -= 1;
        }
        let at = self.items[..self.count].partition_point(|i| i.is_some_and(|i| i.0 <= offset));
        self.items.copy_within(at..self.count, at + 1);
        self.items[at] = Some((offset, item));
        self.count += 1;
    }

    /// The message at place `n`, if its frame has come.
    #[inline]
    pub fn due(&self, n: usize, frame: usize) -> Option<T> {
        self.items[..self.count].get(n).copied().flatten().filter(|i| i.0 as usize <= frame).map(|i| i.1)
    }

    pub fn clear(&mut self) {
        self.count = 0;
    }
}

/// The keys that are down, latest last, for a voice that plays one note at a time.
#[derive(Clone, Copy)]
pub struct Held {
    keys: [u8; 128],
    count: usize,
}

impl Default for Held {
    fn default() -> Self {
        Held { keys: [0; 128], count: 0 }
    }
}

impl Held {
    pub fn press(&mut self, key: u8) {
        self.release(key);
        self.keys[self.count] = key;
        self.count += 1;
    }

    pub fn release(&mut self, key: u8) {
        if let Some(at) = self.keys[..self.count].iter().position(|k| *k == key) {
            self.keys.copy_within(at + 1..self.count, at);
            self.count -= 1;
        }
    }

    pub fn last(&self) -> Option<u8> {
        self.count.checked_sub(1).map(|n| self.keys[n])
    }

    pub fn clear(&mut self) {
        self.count = 0;
    }
}

/// Which of `N` voices plays which key.
#[derive(Clone, Copy)]
pub struct Voices<const N: usize> {
    /// The key, whether it is down, and when the voice last took a note.
    seats: [(u8, bool, u32); N],
    now: u32,
}

impl<const N: usize> Default for Voices<N> {
    fn default() -> Self {
        Voices { seats: [(255, false, 0); N], now: 0 }
    }
}

impl<const N: usize> Voices<N> {
    /// The voice for a new note: the one that already plays the key, or else the one idle longest. With none idle, it
    /// takes the oldest note whose key is up, and then the oldest of all. `idle` says whether a voice is silent.
    pub fn press(&mut self, key: u8, idle: impl Fn(usize) -> bool) -> usize {
        let rank = |n: usize| {
            let (k, down, at) = self.seats[n];
            (if k == key && !idle(n) { 0 } else if idle(n) { 1 } else if !down { 2 } else { 3 }, at)
        };
        let n = (0..N).min_by_key(|n| rank(*n)).unwrap_or(0);
        self.now = self.now.wrapping_add(1);
        self.seats[n] = (key, true, self.now);
        n
    }

    /// Lets a key up.
    pub fn release(&mut self, key: u8) {
        for s in self.seats.iter_mut().filter(|s| s.0 == key) {
            s.1 = false;
        }
    }

    pub fn release_all(&mut self) {
        for s in self.seats.iter_mut() {
            s.1 = false;
        }
    }

    /// Whether the key of voice `n` is down.
    #[inline]
    pub fn down(&self, n: usize) -> bool {
        self.seats[n].1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_come_out_in_frame_order_and_a_stop_always_fits() {
        let mut q: Queue<u8, 3> = Queue::default();
        q.push(9, 1, false);
        q.push(4, 2, false);
        q.push(9, 3, false);
        q.push(1, 4, false);
        q.push(20, 5, true);
        assert_eq!((q.due(0, 3), q.due(0, 4), q.due(1, 9), q.due(2, 19), q.due(2, 20)), (None, Some(2), Some(1), None, Some(5)));
        assert_eq!(q.due(3, 100), None);
    }

    #[test]
    fn the_latest_key_still_down_plays() {
        let mut h = Held::default();
        for k in 0..128 {
            h.press(k);
        }
        h.press(5);
        assert_eq!(h.last(), Some(5));
        h.release(5);
        assert_eq!(h.last(), Some(127));
        h.clear();
        assert_eq!(h.last(), None);
    }

    #[test]
    fn voices_go_round_and_the_oldest_gives_way() {
        let mut v: Voices<3> = Voices::default();
        assert_eq!([60, 64, 67].map(|k| v.press(k, |_| true)), [0, 1, 2]);
        // All sound: a key that plays keeps its voice, a released one goes first, then the oldest.
        assert_eq!(v.press(64, |_| false), 1);
        v.release(67);
        assert!(v.down(0) && !v.down(2));
        assert_eq!(v.press(71, |_| false), 2);
        assert_eq!(v.press(72, |_| false), 0);
        v.release_all();
        assert!((0..3).all(|n| !v.down(n)));
        // One idle voice is taken before a sounding one.
        assert_eq!(v.press(50, |n| n == 0), 0);
    }
}
