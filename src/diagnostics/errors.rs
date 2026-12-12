//! Boot-lifetime counters and a bounded, fair mailbox for opt-in error reports.
use crate::report_cursor::ReportCursor;
use crate::tn4::{PORT_COUNT, tx::Outcome};

const HOST_SOURCE: usize = super::WIRE_PORTS;
pub const GATEWAY: u8 = HOST_SOURCE as u8;
pub const ALL_SOURCES: u8 = crate::tn4::ALL_PORTS_MASK | (1 << GATEWAY);
pub const REPORT_BYTES: usize = 2 + size_of::<u32>() + size_of::<u64>();

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum LineError {
    Stuffing = 1,
    Crc,
    CrcDelimiter,
    BadEnd,
    RxNoAck,
    EarlyStart,
    StuckDominant,
    ResponseDrive,
    TxNoAck,
    ArbitrationLost,
    TxEchoMismatch,
    TxBadEnd,
    TxMissedTiming,
    PinUnavailable,
    RawValidDrop,
    RawInvalidDrop,
    TraceDrop,
    NativeReadDrop,
    CaptureOverrun,
}

impl LineError {
    pub fn from_outcome(outcome: Outcome) -> Option<Self> {
        Some(match outcome {
            Outcome::Ack => return None,
            Outcome::NoAck => Self::TxNoAck,
            Outcome::ArbitrationLost => Self::ArbitrationLost,
            Outcome::EchoMismatch => Self::TxEchoMismatch,
            Outcome::BadEnd => Self::TxBadEnd,
            Outcome::Late => Self::TxMissedTiming,
        })
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum HostError {
    UartOverrun = 0x80,
    UartParity,
    UartFraming,
    UartBreak,
    TpckChecksum,
    TpckFraming,
    TpckResync,
    AddressNoticeDrop,
    UartOutputDrop,
}

const LINE_KEYS: usize = LineError::CaptureOverrun as usize - LineError::Stuffing as usize + 1;
const HOST_KEYS: usize = HostError::UartOutputDrop as usize - HostError::UartOverrun as usize + 1;
const SOURCES: usize = HOST_SOURCE + 1;
const KEYS: usize = HOST_SOURCE * LINE_KEYS + HOST_KEYS;
const _: () = assert!(HOST_KEYS <= LINE_KEYS && LINE_KEYS <= u32::BITS as usize);

fn first_code(source: usize) -> u8 {
    if source == HOST_SOURCE {
        HostError::UartOverrun as u8
    } else {
        LineError::Stuffing as u8
    }
}

pub struct ErrorBook {
    counts: [u64; KEYS],
    seen_ms: [u32; KEYS],
    dirty: [u32; SOURCES],
    pending_sources: u8,
    cursor: ReportCursor,
    mask: u8,
}

impl ErrorBook {
    pub const EMPTY: Self = Self {
        counts: [0; KEYS],
        seen_ms: [0; KEYS],
        dirty: [0; SOURCES],
        pending_sources: 0,
        cursor: ReportCursor::START,
        mask: 0,
    };

    pub fn mask(&self) -> u8 {
        self.mask
    }

    pub fn set_mask(&mut self, mask: u8) {
        self.mask = mask;
        self.pending_sources &= mask;
        for (i, dirty) in self.dirty.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                *dirty = 0;
            }
        }
    }

    fn observe(&mut self, source: usize, offset: usize, ms: u32, amount: u64) {
        let Some(i) = source
            .checked_mul(LINE_KEYS)
            .and_then(|n| n.checked_add(offset))
        else {
            return;
        };
        let (Some(count), Some(seen_ms), Some(dirty)) = (
            self.counts.get_mut(i),
            self.seen_ms.get_mut(i),
            self.dirty.get_mut(source),
        ) else {
            return;
        };
        *count = count.saturating_add(amount);
        *seen_ms = ms;
        if self.mask & (1 << source) != 0 {
            *dirty |= 1 << offset;
            self.pending_sources |= 1 << source;
        }
    }

    pub fn line(&mut self, port: usize, code: LineError, ms: u32) {
        if port < PORT_COUNT {
            self.observe(port, code as usize - LineError::Stuffing as usize, ms, 1);
        }
    }

    pub fn host(&mut self, code: HostError, ms: u32) {
        self.host_many(code, ms, 1);
    }

    pub fn host_many(&mut self, code: HostError, ms: u32, amount: u64) {
        if amount == 0 {
            return;
        }
        self.observe(
            HOST_SOURCE,
            code as usize - HostError::UartOverrun as usize,
            ms,
            amount,
        );
    }

    pub fn count(&self, port: usize, code: LineError) -> u64 {
        if port >= PORT_COUNT {
            return 0;
        }
        port.checked_mul(LINE_KEYS)
            .and_then(|n| n.checked_add(code as usize - LineError::Stuffing as usize))
            .and_then(|i| self.counts.get(i))
            .copied()
            .unwrap_or(0)
    }

    fn encode(&self, source: usize, offset: usize) -> Option<[u8; REPORT_BYTES]> {
        let i = source.checked_mul(LINE_KEYS)?.checked_add(offset)?;
        Some(super::pack(&[
            &[source as u8, first_code(source) + offset as u8],
            &self.seen_ms.get(i)?.to_le_bytes(),
            &self.counts.get(i)?.to_le_bytes(),
        ]))
    }

    pub fn read(&self, source: u8, code: u8) -> Option<[u8; REPORT_BYTES]> {
        let source = usize::from(source);
        let keys = match source {
            p if p < PORT_COUNT => LINE_KEYS,
            HOST_SOURCE => HOST_KEYS,
            _ => return None,
        };
        let offset = usize::from(code.checked_sub(first_code(source))?);
        (offset < keys)
            .then(|| self.encode(source, offset))
            .flatten()
    }

    pub fn next_report(&mut self) -> Option<[u8; REPORT_BYTES]> {
        if self.pending_sources == 0 {
            return None;
        }
        let (source, offset) = self.cursor.select(&self.dirty, Some)?;
        let report = self.encode(source, offset)?;
        let dirty = self.dirty.get_mut(source)?;
        *dirty &= !(1 << offset);
        if *dirty == 0 {
            self.pending_sources &= !(1 << source);
        }
        Some(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_rejections_are_gateway_events_only_and_zero_is_not_an_event() {
        let mut e = ErrorBook::EMPTY;
        e.set_mask(ALL_SOURCES);
        e.line(PORT_COUNT, LineError::Stuffing, 1);
        e.host_many(HostError::UartOutputDrop, 2, 0);
        assert!(e.next_report().is_none());
        e.host_many(HostError::UartOutputDrop, 3, 7);
        e.host(HostError::UartOutputDrop, 4);
        let expected = [5, 0x88, 4, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(e.next_report(), Some(expected));
        assert_eq!(e.read(GATEWAY, 0x88), Some(expected));
        assert_eq!(e.count(PORT_COUNT, LineError::TxNoAck), 0);
        assert!(e.next_report().is_none());
    }

    #[test]
    fn disabled_history_coalescing_mask_saturation_and_fairness() {
        let mut e = ErrorBook::EMPTY;
        e.line(1, LineError::Crc, u32::MAX);
        assert!(e.next_report().is_none());
        assert_eq!(
            e.read(1, 2).unwrap(),
            [1, 2, 255, 255, 255, 255, 1, 0, 0, 0, 0, 0, 0, 0]
        );
        assert!(e.read(5, 2).is_none() && e.read(1, 0x80).is_none() && e.read(6, 1).is_none());
        e.line(3, LineError::NativeReadDrop, 10);
        assert_eq!(&e.read(3, 0x12).unwrap()[6..], &1u64.to_le_bytes());
        assert!(e.next_report().is_none());
        e.set_mask(0x23);
        assert!(e.next_report().is_none()); // Enabling is not a replay.
        e.line(1, LineError::Crc, 0);
        e.line(1, LineError::Crc, 1);
        e.host(HostError::UartParity, 2);
        assert_eq!(
            e.next_report().unwrap(),
            [1, 2, 1, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0]
        );
        e.line(1, LineError::Crc, 3);
        assert_eq!(e.next_report().unwrap()[..2], [5, 0x81]);
        e.set_mask(1);
        assert!(e.next_report().is_none());
        e.counts[0] = u64::MAX;
        e.line(0, LineError::Stuffing, 4);
        assert_eq!(e.next_report().unwrap()[6..], [255; 8]);
    }

    #[test]
    fn sparse_counters_rotate_across_sources_without_resetting_on_mask_changes() {
        let mut e = ErrorBook::EMPTY;
        e.set_mask(ALL_SOURCES);
        e.line(0, LineError::Stuffing, 1);
        e.line(0, LineError::NativeReadDrop, 2);
        e.line(3, LineError::TxMissedTiming, 3);
        e.host(HostError::AddressNoticeDrop, 4);
        assert_eq!(e.next_report().unwrap()[..2], [0, 1]);
        e.line(0, LineError::Stuffing, 5);
        assert_eq!(e.next_report().unwrap()[..2], [0, 18]);
        assert_eq!(e.next_report().unwrap()[..2], [3, 13]);
        e.set_mask(ALL_SOURCES & !(1 << GATEWAY));
        e.set_mask(ALL_SOURCES);
        assert_eq!(
            e.next_report().unwrap(),
            [0, 1, 5, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0],
        );
        assert!(e.next_report().is_none());
        assert_eq!(
            &e.read(GATEWAY, 0x87).unwrap()[2..],
            &[4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]
        );
    }
}
