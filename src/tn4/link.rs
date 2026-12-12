//! Per-port link timing. Only completed records cross into the foreground.
use super::{Frame, LinkResponse, MAX_BYTES, Receiver, Trailer};
use crate::tpck::capture;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Listen {
    Normal,
    AckOnly,
    Passive,
}

/// A single complete frame (or the original invalid bits), plus line events.
/// Preserve the oldest unread evidence if the consumer falls behind.
pub struct Inbox {
    pub bytes: [u8; MAX_BYTES + 2],
    pub len: u8,
    pub bits: u16,
    pub reason: u8,
    pub flags: u8,
    pub observed: bool,
    pub gap: bool,
    pub drive_fault: bool,
    pub overrun: bool,
    pub local: bool,
}

impl Inbox {
    pub const EMPTY: Self = Self {
        bytes: [0; MAX_BYTES + 2],
        len: 0,
        bits: 0,
        reason: 0,
        flags: 0,
        observed: false,
        gap: false,
        drive_fault: false,
        overrun: false,
        local: false,
    };

    pub fn pending(&self) -> bool {
        self.len != 0 || self.gap || self.drive_fault || self.overrun
    }

    fn save(&mut self, bytes: &[u8], local: bool) -> bool {
        if self.len == 0
            && let Some(dst) = self.bytes.get_mut(..bytes.len())
        {
            dst.copy_from_slice(bytes);
            self.len = bytes.len() as u8;
            self.local = local;
            true
        } else {
            self.overrun = true;
            false
        }
    }

    fn frame(&mut self, frame: Frame<'_>, local: bool) {
        self.observed = true;
        if matches!(frame.trailer, Trailer::Ack | Trailer::NoAck) && self.save(frame.bytes, local) {
            self.flags = (u8::from(frame.trailer == Trailer::Ack) * capture::ACK)
                | (u8::from(frame.early_start) * capture::EARLY_START);
        }
    }
}

pub struct Link {
    pub rx: Receiver,
    response: LinkResponse,
}

impl Link {
    pub fn new(high: bool) -> Self {
        Self {
            rx: Receiver::starting_at(high),
            response: LinkResponse::default(),
        }
    }

    fn ack(&self, listen: Listen) -> Option<u32> {
        match listen {
            Listen::Passive => None,
            Listen::Normal if self.rx.early_start() => None,
            _ => self.rx.ack_slot(),
        }
    }

    pub fn responding(&self, listen: Listen) -> bool {
        self.response.busy() || self.ack(listen).is_some()
    }

    /// Advance through the previous level before installing a captured edge.
    /// While transmitting, the sender owns all wire faults and the ACK slot.
    pub fn sample(
        &mut self,
        now: u32,
        edge: Option<(u32, bool)>,
        local: bool,
        listen: Listen,
        inbox: &mut Inbox,
    ) {
        let mut emit = |f: Frame<'_>| inbox.frame(f, local);
        if let Some((at, high)) = edge {
            self.rx.edge(at, high, &mut emit);
        }
        if self.rx.next_sample().is_some() {
            self.rx.advance(now, emit);
        }
        let drive = self.rx.take_drive_fault();
        let gap = self.rx.take_gap_fault();
        inbox.drive_fault |= drive.is_some();
        inbox.gap |= gap.is_some();
        let mut fault = gap.or(drive);
        if let Some(bad) = self.rx.take_failure() {
            if inbox.save(bad.bytes, local) {
                inbox.bits = bad.bits;
                inbox.reason = bad.reason;
            }
            fault = fault.or(Some(bad.next_bit));
        }
        if !local
            && listen == Listen::Normal
            && let Some(at) = fault
        {
            self.recover(at);
        }
    }

    pub fn recover(&mut self, at: u32) {
        self.response.recover(&mut self.rx, at);
    }

    /// Returns an output transition only at an eligible slot. A running
    /// pulse always releases at its original end, even after a late start.
    pub fn response(&mut self, now: u32, listen: Listen) -> Option<bool> {
        self.response.poll(now, self.ack(listen))
    }

    pub fn deadline(&self, listen: Listen) -> Option<u32> {
        let sample = self.rx.next_sample();
        let pulse = self.response.deadline(self.ack(listen));
        match (sample, pulse) {
            (Some(s), Some(p)) if (s.wrapping_sub(p) as i32) < 0 => Some(s),
            _ => pulse.or(sample),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tn4::{BIT_US, SAMPLE_OFFSET_US, State};

    #[test]
    fn idle_or_stuck_line_waits_for_capture_even_across_wrap() {
        for high in [true, false] {
            let mut link = Link::new(high);
            let mut inbox = Inbox::EMPTY;
            let mode = Listen::Normal;
            link.sample(16 * BIT_US, None, false, mode, &mut inbox);
            assert_eq!(link.deadline(mode), None);
            assert_eq!(link.rx.stuck_dominant(), high);
            let at = u32::MAX - 500;
            link.sample(at, Some((at, !high)), false, mode, &mut inbox);
            let center = at.wrapping_add(SAMPLE_OFFSET_US);
            assert_eq!(link.deadline(mode), Some(center));
            link.sample(center, None, false, mode, &mut inbox);
            assert_eq!(link.rx.stats.edges, 1);
            assert_eq!(link.rx.stats.starts, u32::from(!high));
            assert!(!inbox.pending());
        }
    }

    #[test]
    fn response_priority_across_wrap_and_opt_in_ack() {
        let mut link = Link::new(false);
        let slot = u32::MAX - 10;
        let center = slot.wrapping_add(SAMPLE_OFFSET_US);
        link.rx.state = State::Ack(slot);
        link.rx.sample_us = center;
        assert_eq!(link.deadline(Listen::Passive), Some(center));
        assert_eq!(link.response(slot, Listen::Passive), None);
        assert_eq!(link.deadline(Listen::Normal), Some(slot));
        link.rx.early_start = true;
        assert_eq!(link.deadline(Listen::Normal), Some(center));
        assert_eq!(link.deadline(Listen::AckOnly), Some(slot));
        assert_eq!(link.response(slot, Listen::AckOnly), Some(true));
        assert_eq!(link.deadline(Listen::AckOnly), Some(center));
        let mut inbox = Inbox::EMPTY;
        link.sample(
            center,
            Some((slot, true)),
            false,
            Listen::AckOnly,
            &mut inbox,
        );
        let end = slot.wrapping_add(BIT_US);
        assert_eq!(link.deadline(Listen::AckOnly), Some(end));
        assert_eq!(link.response(end, Listen::AckOnly), Some(false));
        assert!(!link.responding(Listen::AckOnly));
    }

    #[test]
    fn recovery_requires_normal_listening_and_preserves_invalid_bits() {
        for (mode, local) in [
            (Listen::Normal, false),
            (Listen::Normal, true),
            (Listen::AckOnly, false),
            (Listen::Passive, false),
        ] {
            let mut link = Link::new(true);
            let mut inbox = Inbox::EMPTY;
            link.rx.state = State::Delimiter;
            link.rx.capture[0] = 0x82;
            link.rx.captured = 7;
            link.sample(SAMPLE_OFFSET_US, None, local, mode, &mut inbox);
            assert_eq!(
                (inbox.reason, inbox.bits, inbox.bytes[0]),
                (capture::invalid::CRC_DELIMITER, 7, 0x82)
            );
            assert_eq!(inbox.local, local);
            let recover = mode == Listen::Normal && !local;
            assert_eq!(link.responding(mode), recover);
            assert_eq!(link.response(BIT_US, mode), recover.then_some(true));
        }
    }

    #[test]
    fn overrun_retains_oldest_record_then_accepts_new_frames() {
        let mut inbox = Inbox::EMPTY;
        assert!(inbox.save(&[1, 2], false));
        assert!(!inbox.save(&[3], true));
        assert!(inbox.overrun && !inbox.local && inbox.pending());
        assert_eq!(&inbox.bytes[..usize::from(inbox.len)], &[1, 2]);
        inbox = Inbox::EMPTY;
        assert!(!inbox.pending());
        assert!(inbox.save(&[3], true));
        assert!(inbox.local && !inbox.overrun);
    }
}
