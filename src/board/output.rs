//! Bounded binary UART records. Only an unstarted record may be displaced.
use super::{lpc2146::uart0, write};
use tekmar_tn4_firmware::diagnostics::errors::{ErrorBook, HostError, LineError};
use tekmar_tn4_firmware::tn4::{MAX_BYTES, PORT_COUNT};
use tekmar_tn4_firmware::tpck;
use tekmar_tn4_firmware::trpc::MAX_REPLY_BYTES;
const REPORT_WATERMARK: usize = 2;
const RX_WATERMARK: usize = 6;
const COMMAND_WATERMARK: usize = 8;
// Two simultaneous five-line bursts can arrive before the UART drains a record.
const TRACE_SLOTS: usize = 2 * PORT_COUNT;
// Each already admitted send can finish with a loss boundary and a result,
// even when UART dispatch is stopped at the command watermark.
const RECORD_SLOTS: usize = COMMAND_WATERMARK + 2 * PORT_COUNT + TRACE_SLOTS;
type SlotMask = u32;
const _: () = assert!(RECORD_SLOTS <= SlotMask::BITS as usize);
const INVALID_RECORD_BYTES: usize = tpck::capture::INVALID_PREFIX + MAX_BYTES + size_of::<u16>();
const RECORD_PAYLOAD_BYTES: usize = if INVALID_RECORD_BYTES > MAX_REPLY_BYTES {
    INVALID_RECORD_BYTES
} else {
    MAX_REPLY_BYTES
};
const _: () = assert!(RECORD_PAYLOAD_BYTES <= u8::MAX as usize);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Rx(u8),
    Invalid(u8),
    Result(u8),
    Overlap(u8),
    Control,
    Trace,
    Diagnostic,
    Fence,
    Mode,
    Reboot,
}

struct Record {
    payload: heapless::Vec<u8, RECORD_PAYLOAD_BYTES, u8>,
    ty: u8,
    kind: Kind,
}

pub(super) struct Output {
    records: [Record; RECORD_SLOTS],
    order: [u8; RECORD_SLOTS],
    used: SlotMask,
    len: usize,
    traces: usize,
    gap: tpck::capture::PendingGap,
    raw_gap: tpck::capture::PendingGap,
    encoder: tpck::Encoder,
    header: tpck::Header,
    diagnostic: bool,
    rejected: u32,
}

impl Output {
    pub(super) const EMPTY: Self = Self {
        records: [const {
            Record {
                payload: heapless::Vec::new(),
                ty: 0,
                kind: Kind::Rx(0),
            }
        }; RECORD_SLOTS],
        order: [0; RECORD_SLOTS],
        used: 0,
        len: 0,
        traces: 0,
        gap: tpck::capture::PendingGap::EMPTY,
        raw_gap: tpck::capture::PendingGap::EMPTY,
        encoder: tpck::Encoder::EMPTY,
        header: tpck::Header::Escaped,
        diagnostic: false,
        rejected: 0,
    };
    pub(super) fn can_report(&self) -> bool {
        self.len.saturating_sub(self.traces) < REPORT_WATERMARK
    }
    pub(super) fn frame_started(&self) -> bool {
        self.encoder.started()
    }
    pub(super) fn pending(&self) -> bool {
        self.len != 0
    }
    pub(super) fn can_receive(&self) -> bool {
        self.len.saturating_sub(self.traces) < COMMAND_WATERMARK
    }
    pub(super) fn can_dispatch(&self) -> bool {
        // A UART boundary may also have to enqueue an older trace loss marker.
        self.len.saturating_sub(self.traces)
            + usize::from(self.gap.pending())
            + usize::from(self.raw_gap.pending())
            < COMMAND_WATERMARK
    }
    pub(super) fn boundary(&mut self, kind: Kind, reply: &[u8]) {
        self.flush_trace_gap(true);
        self.flush_raw_gap(true);
        self.enqueue(kind, tpck::TRPC, reply);
    }
    pub(super) fn raw_result(&mut self, port: u8, data: &[u8]) {
        self.flush_raw_gap(true);
        self.enqueue(Kind::Result(port), tpck::TN4, data);
    }
    pub(super) fn set_header(&mut self, header: tpck::Header) {
        self.header = header;
        self.encoder.set_header(header);
    }

    #[cfg(feature = "485")]
    pub(super) fn stock_native(
        &mut self,
        p: usize,
        body: &[u8],
        time: tekmar_tn4_firmware::uptime::Sample,
        errors: &mut ErrorBook,
    ) {
        if self.len.saturating_sub(self.traces) >= RX_WATERMARK
            || !self.observation(
                Kind::Rx(p as u8),
                tpck::TN4,
                tpck::capture::prefix(tpck::capture::NATIVE, 1 << p, time.stock_ticks()),
                [body, &[]],
            )
        {
            errors.line(p, LineError::RawValidDrop, time.millis);
        }
    }
    pub(super) fn can_diagnose(&self) -> bool {
        !self.diagnostic && self.can_report()
    }
    pub(super) fn trace(
        &mut self,
        event: u8,
        p: usize,
        ms: u32,
        parts: [&[u8]; 2],
        errors: &mut ErrorBook,
    ) {
        self.flush_trace_gap(false);
        if self.traces == TRACE_SLOTS {
            errors.line(p, LineError::TraceDrop, ms);
            self.gap.lost(p);
            return;
        }
        if !self.observation(
            Kind::Trace,
            tpck::NORMAL_TRACE,
            tpck::capture::prefix(event, p as u8, ms),
            parts,
        ) {
            errors.line(p, LineError::TraceDrop, ms);
            self.gap.lost(p);
        }
    }
    pub(super) fn flush_trace_gap(&mut self, boundary: bool) {
        if (self.traces < TRACE_SLOTS || boundary)
            && let Some(data) = self.gap.peek()
        {
            let kind = if self.traces < TRACE_SLOTS {
                Kind::Trace
            } else {
                Kind::Fence
            };
            if self.enqueue(kind, tpck::NORMAL_TRACE, &data) {
                self.gap.clear();
            }
        }
    }
    pub(super) fn flush_raw_gap(&mut self, boundary: bool) {
        // Leave room for a capture after the marker, even under steady overload.
        if (boundary || self.len.saturating_sub(self.traces) + 1 < RX_WATERMARK)
            && let Some(data) = self.raw_gap.peek()
            && self.enqueue(Kind::Fence, tpck::TN4, &data)
        {
            self.raw_gap.clear();
        }
    }
    fn pop_front(&mut self) -> Option<Kind> {
        let order = self.order.get_mut(..self.len)?;
        let &slot = order.first()?;
        let kind = self.records.get(usize::from(slot))?.kind;
        order.rotate_left(1);
        self.used &= !(1 << slot);
        self.len -= 1;
        if kind == Kind::Trace {
            self.traces = self.traces.saturating_sub(1);
        } else if kind == Kind::Diagnostic {
            self.diagnostic = false;
        }
        Some(kind)
    }
    pub(super) fn capture(
        &mut self,
        kind: Kind,
        extended: bool,
        parts: [&[u8]; 2],
        ms: u32,
        errors: &mut ErrorBook,
    ) {
        let (event, port, code) = match kind {
            Kind::Rx(port) => (tpck::capture::NATIVE, port, LineError::RawValidDrop),
            Kind::Invalid(port) => (tpck::capture::INVALID, port, LineError::RawInvalidDrop),
            _ => return,
        };
        self.flush_raw_gap(false);
        // Never evict a retained observation: its position relative to a gap
        // matters. Reserve the last capture slot for a link-valid frame.
        let limit = RX_WATERMARK - usize::from(matches!(kind, Kind::Invalid(_)));
        if self.len.saturating_sub(self.traces) >= limit || self.raw_gap.pending() {
            errors.line(usize::from(port), code, ms);
            if extended {
                self.raw_gap.lost(usize::from(port));
            }
            return;
        }
        if !self.observation(
            kind,
            tpck::TN4,
            tpck::capture::prefix(event, port, ms),
            parts,
        ) {
            errors.line(usize::from(port), code, ms);
            if extended {
                self.raw_gap.lost(usize::from(port));
            }
        }
    }
    fn observation(
        &mut self,
        kind: Kind,
        ty: u8,
        prefix: [u8; tpck::capture::PREFIX],
        [first, second]: [&[u8]; 2],
    ) -> bool {
        self.enqueue_parts(kind, ty, &[&prefix, first, second])
    }
    #[inline(never)]
    pub(super) fn enqueue(&mut self, kind: Kind, ty: u8, data: &[u8]) -> bool {
        self.enqueue_parts(kind, ty, &[data])
    }
    fn enqueue_parts(&mut self, kind: Kind, ty: u8, parts: &[&[u8]]) -> bool {
        let admitted = self.try_enqueue(kind, ty, parts).is_some();
        if !admitted {
            self.rejected = self.rejected.saturating_add(1);
        }
        admitted
    }
    fn try_enqueue(&mut self, kind: Kind, ty: u8, parts: &[&[u8]]) -> Option<()> {
        let first = usize::from(self.encoder.started()).min(self.len);
        let pending = self.order.get(first..self.len)?;
        let pos = if let Kind::Overlap(port) = kind {
            pending
                .iter()
                .position(|&s| {
                    self.records
                        .get(usize::from(s))
                        .is_some_and(|r| r.kind == Kind::Result(port))
                })
                .map(|n| first + n)
        } else if kind == Kind::Control && (self.traces != 0 || self.diagnostic) {
            // Control may overtake pending diagnostics, but never a partial
            // frame, a trace configuration fence, or an older control record.
            Some(
                pending
                    .iter()
                    .rposition(|&s| {
                        !matches!(
                            self.records.get(usize::from(s)).map(|r| r.kind),
                            Some(Kind::Trace | Kind::Diagnostic)
                        )
                    })
                    .map_or(first, |i| first + i + 1),
            )
        } else {
            None
        };
        let slot = (!self.used).trailing_zeros() as usize;
        let r = self.records.get_mut(slot)?;
        let range = self.order.get_mut(pos.unwrap_or(self.len)..=self.len)?;
        r.payload.clear();
        for part in parts {
            r.payload.extend_from_slice(part).ok()?;
        }
        r.kind = kind;
        r.ty = ty;
        let mut insert = slot as u8;
        for entry in range {
            core::mem::swap(entry, &mut insert);
        }
        self.used |= 1 << slot;
        self.len += 1;
        if kind == Kind::Trace {
            self.traces += 1;
        } else if kind == Kind::Diagnostic {
            self.diagnostic = true;
        }
        Some(())
    }
    pub(super) fn pump(
        &mut self,
        uart: &mut super::UartRx,
        errors: &mut ErrorBook,
        ms: u32,
    ) -> Option<Kind> {
        if self.rejected != 0 {
            errors.host_many(
                HostError::UartOutputDrop,
                ms,
                core::mem::take(&mut self.rejected),
            );
        }
        if self.len == 0 {
            return None;
        }
        let r = self.records.get(usize::from(*self.order.first()?))?;
        if !self.encoder.finished() {
            if uart.status(errors, ms) & uart0::THRE == 0 {
                return None;
            }
            #[cfg(feature = "485")]
            if !self.encoder.started() {
                self.encoder.set_header(if r.ty == tpck::TN4 {
                    tpck::Header::Literal
                } else {
                    self.header
                });
            }
            self.encoder
                .write_queued(r.ty, &r.payload, uart0::FIFO_BYTES, |byte| {
                    write(uart0::DATA, u32::from(byte));
                });
        }
        if !self.encoder.finished() {
            return None;
        }
        if matches!(r.kind, Kind::Result(_) | Kind::Mode | Kind::Reboot)
            && uart.status(errors, ms) & uart0::TEMT == 0
        {
            return None;
        }
        self.encoder.reset();
        self.pop_front()
    }
}
