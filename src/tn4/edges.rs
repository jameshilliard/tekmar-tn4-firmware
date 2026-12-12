//! One interrupt-to-foreground batch per capture input. The hardware
//! alternates polarity, so only the level of the last edge needs storage.
use super::{Frame, Receiver, SAMPLE_OFFSET_US, State};

#[derive(Clone, Copy, Default)]
pub struct Edges {
    times: [u32; 4],
    len: u8,
    high: bool,
    lost: bool,
}

impl Edges {
    pub const EMPTY: Self = Self {
        times: [0; 4],
        len: 0,
        high: false,
        lost: false,
    };

    pub fn push(&mut self, at: u32, high: bool) {
        self.high = high;
        if let Some(t) = self.times.get_mut(usize::from(self.len)) {
            *t = at;
            self.len += 1;
        } else {
            self.lost = true;
            self.times[0] = at;
        }
    }

    /// Return false on overrun. Never complete a frame across a lost edge.
    pub fn drain(self, rx: &mut Receiver, mut emit: impl FnMut(Frame<'_>)) -> bool {
        if self.lost {
            rx.state = State::Seek(0);
            rx.level = self.high;
            rx.edge_us = self.times[0];
            rx.sample_us = rx.edge_us.wrapping_add(SAMPLE_OFFSET_US);
            rx.verify_drive = false;
            rx.failure = None;
            return false;
        }
        let n = usize::from(self.len);
        for (i, at) in self.times.into_iter().take(n).enumerate() {
            rx.edge(at, self.high ^ ((n - i) & 1 == 0), &mut emit);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tn4::BIT_US;

    #[test]
    fn queued_edges_match_direct_capture_across_wrap() {
        for n in 0..=4 {
            for initial in [false, true] {
                let mut batch = Edges::EMPTY;
                let mut direct = Receiver::starting_at(initial);
                direct.sample_us = u32::MAX - BIT_US;
                let mut queued = Receiver::starting_at(initial);
                queued.sample_us = direct.sample_us;
                for i in 0..n {
                    let at = (u32::MAX - BIT_US).wrapping_add(i * BIT_US);
                    let high = initial ^ (i % 2 == 0);
                    batch.push(at, high);
                    direct.edge(at, high, |_| panic!());
                }
                assert!(batch.drain(&mut queued, |_| panic!()));
                assert_eq!(queued.level, direct.level);
                assert_eq!(queued.sample_us, direct.sample_us);
                assert_eq!(queued.stats.edges, direct.stats.edges);
            }
        }
    }

    #[test]
    fn overrun_discards_pending_frame_and_recovers_after_quiet() {
        let mut rx = Receiver::starting_at(false);
        rx.state = State::Ack(0);
        rx.stats.ack = 12;
        let mut batch = Edges::EMPTY;
        for i in 1..=6 {
            batch.push(i * BIT_US, i % 2 != 0);
        }
        assert!(!batch.drain(&mut rx, |_| panic!()));
        assert_eq!(rx.edge_us, 6 * BIT_US);
        assert!(rx.ack_slot().is_none());
        assert!(!rx.idle());
        rx.advance(32 * BIT_US, |_| panic!());
        assert!(rx.idle());
        assert_eq!(rx.stats.ack, 12);
    }
}
