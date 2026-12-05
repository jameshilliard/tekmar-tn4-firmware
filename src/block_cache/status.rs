//! Last observed operating samples, independent of block storage and UART tracing.
use super::{Endpoint, Routes};
use crate::tn4::{PAYLOAD_MASK, PORT_COUNT, message, snowmelt};
use crate::trpc::{BridgeError, Call, Reply, method, service};

mod sweep;

const SNOW: usize = 64;
const REPORTS: usize = 24;
const POOL: usize = 320;
const CAPACITY: usize = SNOW + REPORTS;
const ROW: u8 = 1;
const RESYNC: u8 = 3;
const RECLAIM_SECONDS: u32 = 60 * 60;
const VACANT: Endpoint = Endpoint {
    route: 0,
    subnet: 0,
};
const TANK: u32 = 0x173;
const IO_CHANGE: u32 = 0x1f2;
const IO_REPLY: u32 = 0x1f3;
const DHW: u32 = 0x23f;
const MIXING: u32 = 0x34f;
const LOOP: u32 = 0x3ce;
const MASTER: u32 = 0x3cf;

pub(super) fn eligible(id: u32) -> bool {
    matches!(
        id,
        snowmelt::REPORT
            | TANK
            | IO_CHANGE
            | IO_REPLY
            | DHW
            | MIXING
            | LOOP
            | MASTER
            | message::NETWORK_ERROR
            | message::RH_REPORT
    )
}

#[derive(Clone, Copy)]
struct Sample {
    seen: u32,
    path: Endpoint,
    suspect: bool,
}
impl Sample {
    const EMPTY: Self = Self {
        seen: 0,
        path: VACANT,
        suspect: false,
    };
}

#[derive(Clone, Copy)]
struct Pair {
    sample: Sample,
    address: u8,
    key: u8,
    word: [u8; 2],
}
#[derive(Clone, Copy)]
struct Record {
    sample: Sample,
    id: u16,
    offset: u16,
    len: u8,
}

// Return the endpoint discriminator inside a validated payload. Different tanks
// and I/O channels can share a header source; faults and loop reports cannot.
fn selector(id: u32, data: &[u8]) -> Option<&[u8]> {
    match id {
        TANK if data.len() >= 4 => data.get(..1),
        IO_CHANGE | IO_REPLY if data.len() >= 6 => data.get(..4),
        DHW if data.len() >= 4 => Some(&[]),
        LOOP | MASTER if data.len() >= 9 => Some(&[]),
        MIXING if data.len() >= 7 => Some(&[]),
        message::NETWORK_ERROR if data.len() >= 2 => Some(&[]),
        message::RH_REPORT
            if data.len()
                >= message::payload_bytes::RH_REPORT_PREFIX + usize::from(*data.first()?) =>
        {
            Some(&[])
        }
        _ => None,
    }
}

pub struct StatusCache {
    snow: [Pair; SNOW],
    reports: [Record; REPORTS],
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
            snow: [Pair {
                sample: Sample::EMPTY,
                address: 0,
                key: 0,
                word: [0; 2],
            }; SNOW],
            reports: [Record {
                sample: Sample::EMPTY,
                id: 0,
                offset: 0,
                len: 0,
            }; REPORTS],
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
        self.snow.iter_mut().for_each(|s| s.sample = Sample::EMPTY);
        self.reports
            .iter_mut()
            .for_each(|s| s.sample = Sample::EMPTY);
        self.end = 0;
        self.used = 0;
        self.walks.fill(sweep::Walk::EMPTY);
        self.subscribed = false;
        self.invalidated();
    }
    fn payload(&self, row: Record) -> Option<&[u8]> {
        self.bytes
            .get(usize::from(row.offset)..)?
            .get(..usize::from(row.len))
    }
    // Only a resize/removal moves bytes; an unchanged-size report updates in place.
    fn remove_bytes(&mut self, row: Record) {
        let start = usize::from(row.offset);
        let after = start + usize::from(row.len);
        let end = usize::from(self.end);
        if after <= end && end <= POOL {
            let ptr = self.bytes.as_mut_ptr();
            // SAFETY: the checked source and destination ranges lie in the same pool.
            unsafe { core::ptr::copy(ptr.add(after), ptr.add(start), end - after) };
            self.end -= u16::from(row.len);
            for r in &mut self.reports {
                if r.sample.path != VACANT && r.offset > row.offset {
                    r.offset -= u16::from(row.len);
                }
            }
        }
    }
    fn remove_record(&mut self, i: usize) {
        if let Some(r) = self.reports.get_mut(i) {
            let old = *r;
            r.sample = Sample::EMPTY;
            self.remove_bytes(old);
            self.used -= 1;
        }
    }
    fn remove_pairs(&mut self, matches: impl Fn(Endpoint) -> bool) {
        for row in &mut self.snow {
            if row.sample.path != VACANT && matches(row.sample.path) {
                row.sample = Sample::EMPTY;
                self.used -= 1;
            }
        }
    }
    pub(super) fn readdress_snowmelt(&mut self, path: Endpoint) {
        let used = self.used;
        self.remove_pairs(|p| p == path);
        if self.used != used {
            self.invalidated();
        }
    }
    pub(super) fn retire(&mut self, matches: impl Fn(Endpoint) -> bool) {
        let used = self.used;
        self.remove_pairs(&matches);
        for i in 0..REPORTS {
            let p = self.reports[i].sample.path;
            if p != VACANT && matches(p) {
                self.remove_record(i);
            }
        }
        if self.used != used {
            self.invalidated();
        }
    }
    pub(super) fn gap(&mut self, port: usize, routes: &Routes) {
        let mut changed = false;
        for s in self
            .snow
            .iter_mut()
            .map(|p| &mut p.sample)
            .chain(self.reports.iter_mut().map(|r| &mut r.sample))
        {
            if !s.suspect && s.path != VACANT && routes.includes_port(s.path, port as u8) {
                s.suspect = true;
                changed = true;
            }
        }
        if changed {
            self.invalidated();
        }
    }
    fn pair_slot(&self, path: Endpoint, address: u8, key: u8, now: u32) -> Option<usize> {
        let start = (usize::from(key) + usize::from(address) + usize::from(path.route)) % SNOW;
        let mut spare = None;
        let mut oldest = None;
        for d in 0..SNOW {
            let i = (start + d) % SNOW;
            let row = &self.snow[i];
            if row.sample.path == path && row.address == address && row.key == key {
                return Some(i);
            }
            if row.sample.path == VACANT {
                spare.get_or_insert(i);
            } else {
                let age = now.wrapping_sub(row.sample.seen);
                if age >= RECLAIM_SECONDS && oldest.is_none_or(|(a, _)| age > a) {
                    oldest = Some((age, i));
                }
            }
        }
        spare.or_else(|| oldest.map(|(_, i)| i))
    }
    fn pair(&mut self, sample: Sample, address: u8, [key, lo, hi]: [u8; 3]) {
        let Some(i) = self.pair_slot(sample.path, address, key, sample.seen) else {
            self.missed = self.missed.saturating_add(1);
            return;
        };
        let Some(row) = self.snow.get_mut(i) else {
            return;
        };
        let same = (row.sample.path, row.address, row.key) == (sample.path, address, key);
        let changed = !same || row.word != [lo, hi] || row.sample.suspect;
        let replaced = !same && row.sample.path != VACANT;
        if row.sample.path == VACANT {
            self.used += 1;
        }
        *row = Pair {
            sample,
            address,
            key,
            word: [lo, hi],
        };
        if replaced {
            self.invalidated();
        } else if changed {
            self.changed(i);
        }
    }
    fn record(&mut self, sample: Sample, id: u32, data: &[u8], selector: &[u8]) {
        let existing = self.reports.iter().position(|r| {
            r.sample.path == sample.path
                && (u32::from(r.id) == id
                    || matches!(id, IO_CHANGE | IO_REPLY)
                        && matches!(u32::from(r.id), IO_CHANGE | IO_REPLY))
                && self
                    .payload(*r)
                    .is_some_and(|bytes| bytes.starts_with(selector))
        });
        if let Some(i) = existing
            && let Some(old) = self.reports.get(i).copied()
        {
            if self.payload(old) == Some(data) && !old.sample.suspect {
                if let Some(r) = self.reports.get_mut(i) {
                    r.sample.seen = sample.seen;
                }
                return;
            }
            if usize::from(old.len) == data.len() {
                if let Some(dst) = self
                    .bytes
                    .get_mut(usize::from(old.offset)..)
                    .and_then(|b| b.get_mut(..data.len()))
                {
                    dst.copy_from_slice(data);
                    if let Some(r) = self.reports.get_mut(i) {
                        r.sample = sample;
                        r.id = id as u16;
                    }
                    self.changed(SNOW + i);
                }
                return;
            }
            self.remove_record(i);
        }
        let mut slot =
            existing.or_else(|| self.reports.iter().position(|r| r.sample.path == VACANT));
        while slot.is_none() || usize::from(self.end) + data.len() > POOL {
            let Some((i, _)) = self
                .reports
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    r.sample.path != VACANT
                        && sample.seen.wrapping_sub(r.sample.seen) >= RECLAIM_SECONDS
                })
                .max_by_key(|(_, r)| sample.seen.wrapping_sub(r.sample.seen))
            else {
                self.missed = self.missed.saturating_add(1);
                if existing.is_some() {
                    self.invalidated();
                }
                return;
            };
            self.remove_record(i);
            self.invalidated();
            slot.get_or_insert(i);
        }
        if let Some(i) = slot
            && let Some(r) = self.reports.get_mut(i)
            && let Some(dst) = self
                .bytes
                .get_mut(usize::from(self.end)..)
                .and_then(|b| b.get_mut(..data.len()))
        {
            dst.copy_from_slice(data);
            *r = Record {
                sample,
                id: id as u16,
                offset: self.end,
                len: data.len() as u8,
            };
            self.end += data.len() as u16;
            self.used += 1;
            self.changed(SNOW + i);
        }
    }
    pub(super) fn observe(&mut self, path: Endpoint, id: u32, data: &[u8], now: u32) {
        let sample = Sample {
            path,
            seen: now,
            suspect: false,
        };
        if id == snowmelt::REPORT {
            if let Some((address, pairs)) = snowmelt::status(data) {
                for (n, pair) in pairs.iter().enumerate() {
                    // Only the final value of a repeated key is a change in state.
                    if !pairs
                        .get(n + 1..)
                        .is_some_and(|tail| tail.iter().any(|p| p[0] == pair[0]))
                    {
                        self.pair(sample, address, *pair);
                    }
                }
            }
        } else if let Some(key) = selector(id, data) {
            self.record(sample, id, data, key);
        }
    }
    fn sample(&self, slot: usize) -> Option<Sample> {
        if slot < SNOW {
            Some(self.snow.get(slot)?.sample)
        } else {
            Some(self.reports.get(slot - SNOW)?.sample)
        }
    }
    fn row(&self, reply: &mut Reply, slot: usize, generation: u64) {
        let Some(s) = self.sample(slot).filter(|s| s.path != VACANT) else {
            return;
        };
        reply.append(&[slot as u8]);
        reply.append(&generation.to_le_bytes());
        reply.append(&s.seen.to_le_bytes());
        reply.append(&[
            u8::from(s.suspect),
            s.path.port(),
            s.path.subnet,
            s.path.node(),
        ]);
        if let Some(p) = self.snow.get(slot) {
            reply.append(&(snowmelt::REPORT as u16).to_le_bytes());
            reply.append(&[p.address, 1, p.key, p.word[0], p.word[1]]);
        } else if let Some(r) = self.reports.get(slot.saturating_sub(SNOW))
            && let Some(data) = self.payload(*r)
        {
            reply.append(&r.id.to_le_bytes());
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
                    .find(|&i| self.sample(i).is_some_and(|s| s.path != VACANT))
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
