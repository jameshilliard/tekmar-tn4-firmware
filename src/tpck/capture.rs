//! Stamped tN4 observations shared by Normal trace and Raw capture.
pub const GAP: u8 = 5;
pub const NATIVE: u8 = 0;
pub const INVALID: u8 = 4;
pub const ACK: u8 = 1;
pub const EARLY_START: u8 = 1 << 1;
pub const LOCAL_ECHO: u8 = 1 << 2;
pub const PREFIX: usize = 2 + size_of::<u32>();
pub const INVALID_PREFIX: usize = PREFIX + 1 + size_of::<u16>();

pub fn prefix(event: u8, port: u8, ms: u32) -> [u8; PREFIX] {
    let [a, b, c, d] = ms.to_le_bytes();
    [event, port, a, b, c, d]
}

pub mod invalid {
    pub const STUFFING: u8 = 1;
    pub const CRC: u8 = 2;
    pub const CRC_DELIMITER: u8 = 3;
    pub const BAD_END: u8 = 4;
    const TRAILER: u8 = 0x40;
    const ACK_SAMPLED: u8 = 1 << 3;

    /// Position zero is the ACK delimiter; positions 1..7 are the EOF bits.
    pub const fn trailer(ack: bool, position: u8) -> u8 {
        TRAILER | if ack { ACK_SAMPLED } else { 0 } | position
    }
}

/// Consecutive unqueued observations, retired only when their marker can be enqueued.
#[derive(Default)]
pub struct PendingGap {
    ports: u8,
    count: u32,
}

impl PendingGap {
    pub const EMPTY: Self = Self { ports: 0, count: 0 };

    pub fn lost(&mut self, port: usize) {
        self.ports |= 1 << port;
        self.count = self.count.saturating_add(1);
    }

    pub fn pending(&self) -> bool {
        self.ports != 0
    }

    pub fn peek(&self) -> Option<[u8; 2 + size_of::<u32>()]> {
        if !self.pending() {
            return None;
        }
        let mut body = [0; 2 + size_of::<u32>()];
        body[..2].copy_from_slice(&[GAP, self.ports]);
        body[2..].copy_from_slice(&self.count.to_le_bytes());
        Some(body)
    }

    pub fn clear(&mut self) {
        *self = Self::EMPTY;
    }

    pub fn take(&mut self) -> Option<[u8; 2 + size_of::<u32>()]> {
        let body = self.peek()?;
        self.clear();
        Some(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loss_counts_records_not_ports_and_saturates() {
        let mut gap = PendingGap::EMPTY;
        for port in [0, 4, 0] {
            gap.lost(port);
        }
        assert_eq!(gap.take(), Some([5, 17, 3, 0, 0, 0]));
        assert!(gap.take().is_none());
        gap.count = u32::MAX;
        gap.lost(2);
        assert_eq!(gap.take(), Some([5, 4, 255, 255, 255, 255]));
    }
}
