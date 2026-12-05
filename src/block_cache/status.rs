//! Last observed operating samples, independent of block storage and UART tracing.
use super::{Endpoint, Routes};
use crate::tn4::{PAYLOAD_MASK, PORT_COUNT, snowmelt};
use crate::trpc::{BridgeError, Call, Reply, method, service};

mod reports;
mod sweep;
pub(super) use reports::eligible;
use reports::{kind, selector};

const CAPACITY: usize = 88;
const POOL: usize = 640;
const ROW: u8 = 1;
const RESYNC: u8 = 3;
const RECLAIM_SECONDS: u32 = 60 * 60;
const VACANT: Endpoint = Endpoint {
    route: 0,
    subnet: 0,
};
const SUSPECT: u16 = 1 << 15;
const OFFSET_BITS: u32 = 10;
const OFFSET_MASK: u16 = (1 << OFFSET_BITS) - 1;
const _: () = assert!(POOL <= OFFSET_MASK as usize && PAYLOAD_MASK <= 63);

#[derive(Clone, Copy)]
struct Sample {
    seen: u32,
    path: Endpoint,
    tag: u16,
}
impl Sample {
    const EMPTY: Self = Self {
        seen: 0,
        path: VACANT,
        tag: 0,
    };
    fn id(self) -> u32 {
        u32::from(self.tag & !SUSPECT)
    }
    fn suspect(self) -> bool {
        self.tag & SUSPECT != 0
    }
}

pub struct StatusCache {
    slots: [Sample; CAPACITY],
    // Parallel arrays avoid padding each row. Every family can use every slot.
    spans: [u16; CAPACITY],
    bytes: [u8; POOL],
    end: u16,
    used: u8,
    generation: u64,
    missed: u64,
    probes: u64,
    subscribed: bool,
    resync: bool,
    pending: heapless::Deque<u8, 24>,
    walks: [sweep::Walk; PORT_COUNT],
}

impl Default for StatusCache {
    fn default() -> Self {
        Self::new()
    }
}
impl StatusCache {
    pub const MAX_ROW: usize = 2 + 1 + 8 + 4 + 1 + 3 + 2 + PAYLOAD_MASK as usize;
    pub const fn new() -> Self {
        Self {
            slots: [Sample::EMPTY; CAPACITY],
            spans: [0; CAPACITY],
            bytes: [0; POOL],
            end: 0,
            used: 0,
            generation: 0,
            missed: 0,
            probes: 0,
            subscribed: false,
            resync: false,
            pending: heapless::Deque::new(),
            walks: [sweep::Walk::EMPTY; PORT_COUNT],
        }
    }
    pub fn lost(&mut self) {
        self.resync = self.subscribed;
        self.pending.clear();
    }
    fn changed(&mut self, slot: usize) {
        self.generation = self.generation.saturating_add(1);
        let slot = slot as u8;
        if self.subscribed
            && !self.resync
            && (self.pending.iter().any(|&i| i == slot) || self.pending.push_back(slot).is_err())
        {
            self.lost();
        }
    }
    fn invalidated(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.lost();
    }
    pub(super) fn clear(&mut self) {
        self.slots.fill(Sample::EMPTY);
        self.end = 0;
        self.used = 0;
        self.walks.fill(sweep::Walk::EMPTY);
        self.subscribed = false;
        self.invalidated();
    }
    fn payload(&self, i: usize) -> Option<&[u8]> {
        let span = *self.spans.get(i)?;
        self.bytes
            .get(usize::from(span & OFFSET_MASK)..)?
            .get(..usize::from(span >> OFFSET_BITS))
    }
    fn remove(&mut self, i: usize) {
        let Some(slot) = self.slots.get_mut(i) else {
            return;
        };
        let Some(&span) = self.spans.get(i) else {
            return;
        };
        if slot.path == VACANT {
            return;
        }
        let len = span >> OFFSET_BITS;
        let start = span & OFFSET_MASK;
        let after = start + len;
        if after > self.end || usize::from(self.end) > POOL {
            return;
        }
        *slot = Sample::EMPTY;
        self.used -= 1;
        if len != 0 {
            let ptr = self.bytes.as_mut_ptr();
            // SAFETY: both ranges are in the validated pool; they can overlap.
            unsafe {
                core::ptr::copy(
                    ptr.add(usize::from(after)),
                    ptr.add(usize::from(start)),
                    usize::from(self.end - after),
                )
            };
            self.end -= len;
            for (row, pos) in self.slots.iter().zip(&mut self.spans) {
                if row.path != VACANT && (*pos & OFFSET_MASK) >= after {
                    *pos -= len;
                }
            }
        }
    }
    fn retire_where(&mut self, matches: impl Fn(Sample) -> bool) {
        let used = self.used;
        for i in 0..CAPACITY {
            let s = self.slots[i];
            if s.path != VACANT && matches(s) {
                self.remove(i);
            }
        }
        if self.used != used {
            self.invalidated();
        }
    }
    pub(super) fn readdress_snowmelt(&mut self, path: Endpoint) {
        self.retire_where(|s| s.path == path && s.id() == snowmelt::REPORT);
    }
    pub(super) fn retire(&mut self, matches: impl Fn(Endpoint) -> bool) {
        self.retire_where(|s| matches(s.path));
    }
    pub(super) fn gap(&mut self, port: usize, routes: &Routes) {
        let mut changed = false;
        for s in &mut self.slots {
            if s.path != VACANT && !s.suspect() && routes.includes_port(s.path, port as u8) {
                s.tag |= SUSPECT;
                changed = true;
            }
        }
        if changed {
            self.invalidated();
        }
    }
    fn record(&mut self, sample: Sample, data: &[u8], key: u32) {
        let id = kind(sample.id());
        let existing = self.slots.iter().enumerate().position(|(i, s)| {
            s.path == sample.path
                && kind(s.id()) == id
                && self.payload(i).and_then(|p| selector(s.id(), p)) == Some(key)
        });
        if let Some(i) = existing.filter(|&i| i < CAPACITY) {
            let old = self.slots[i];
            let span = self.spans[i];
            if usize::from(span >> OFFSET_BITS) == data.len() {
                // Identical repeats refresh age silently. I/O reply/change share a logical row.
                if !old.suspect() && self.payload(i) == Some(data) {
                    self.slots[i].seen = sample.seen;
                    return;
                }
                if let Some(dst) = self
                    .bytes
                    .get_mut(usize::from(span & OFFSET_MASK)..)
                    .and_then(|b| b.get_mut(..data.len()))
                {
                    dst.copy_from_slice(data);
                    self.slots[i] = sample;
                    self.changed(i);
                }
                return;
            }
            self.remove(i);
        }
        let mut spare = existing.or_else(|| self.slots.iter().position(|s| s.path == VACANT));
        while spare.is_none() || usize::from(self.end) + data.len() > POOL {
            let victim = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    let age = sample.seen.wrapping_sub(s.seen);
                    (s.path != VACANT && age >= RECLAIM_SECONDS).then_some((age, i))
                })
                .max();
            let Some((_, i)) = victim else {
                self.missed = self.missed.saturating_add(1);
                if existing.is_some() {
                    self.invalidated();
                }
                return;
            };
            self.remove(i);
            self.invalidated();
            spare.get_or_insert(i);
        }
        if let Some(i) = spare
            && let Some(slot) = self.slots.get_mut(i)
            && let Some(span) = self.spans.get_mut(i)
            && let Some(dst) = self
                .bytes
                .get_mut(usize::from(self.end)..)
                .and_then(|b| b.get_mut(..data.len()))
        {
            dst.copy_from_slice(data);
            *span = ((data.len() as u16) << OFFSET_BITS) | self.end;
            self.end += data.len() as u16;
            *slot = sample;
            self.used += 1;
            self.changed(i);
        }
    }
    pub(super) fn observe(&mut self, path: Endpoint, id: u32, data: &[u8], now: u32) {
        let sample = Sample {
            seen: now,
            path,
            tag: id as u16,
        };
        if id == snowmelt::REPORT {
            if let Some((address, pairs)) = snowmelt::status(data) {
                for (i, &[key, lo, hi]) in pairs.iter().enumerate() {
                    if !pairs
                        .get(i + 1..)
                        .is_some_and(|rest| rest.iter().any(|p| p[0] == key))
                    {
                        let data = [address, 1, key, lo, hi];
                        if let Some(k) = selector(id, &data) {
                            self.record(sample, &data, k);
                        }
                    }
                }
            }
        } else if let Some(k) = selector(id, data) {
            self.record(sample, data, k);
        }
    }
    fn row(&self, reply: &mut Reply, slot: usize, generation: u64) {
        let Some(s) = self.slots.get(slot).filter(|s| s.path != VACANT) else {
            return;
        };
        reply.append(&[slot as u8]);
        reply.append(&generation.to_le_bytes());
        reply.append(&s.seen.to_le_bytes());
        reply.append(&[
            u8::from(s.suspect()),
            s.path.port(),
            s.path.subnet,
            s.path.node(),
        ]);
        reply.append(&(s.id() as u16).to_le_bytes());
        if let Some(data) = self.payload(slot) {
            reply.append(data);
        }
    }
    pub fn report(&mut self) -> Option<Reply> {
        if !self.subscribed {
            return None;
        }
        if core::mem::take(&mut self.resync) {
            return Some(Reply::report(method::NORMAL_STATUS_CACHE, &[RESYNC]));
        }
        let i = self.pending.pop_front()?;
        let mut r = Reply::report(method::NORMAL_STATUS_CACHE, &[ROW]);
        self.row(
            &mut r,
            usize::from(i),
            self.generation.saturating_sub(self.pending.len() as u64),
        );
        Some(r)
    }
    pub fn handle(&mut self, call: &Call<'_>, now: u32) -> Reply {
        match (call.service, call.body) {
            (service::REQUEST, []) => {
                let mut r = call.ok(&[0, CAPACITY as u8, self.used]);
                r.append(&self.generation.to_le_bytes());
                r.append(&now.to_le_bytes());
                r.append(&self.missed.to_le_bytes());
                r.append(&self.probes.to_le_bytes());
                r.append(&[u8::from(self.subscribed)]);
                r
            }
            (service::REQUEST, [ROW, cursor]) => {
                let mut r = call.ok(call.body);
                if let Some(i) = (usize::from(*cursor)..CAPACITY)
                    .find(|&i| self.slots.get(i).is_some_and(|s| s.path != VACANT))
                {
                    self.row(&mut r, i, self.generation);
                }
                r
            }
            (service::UPDATE, [on @ 0..=1]) => {
                self.subscribed = *on != 0;
                if !self.subscribed {
                    self.lost();
                }
                call.ok(call.body)
            }
            _ => call.error(BridgeError::InvalidRequest),
        }
    }
}
