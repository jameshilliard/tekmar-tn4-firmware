//! Last observed operating samples, independent of block storage and UART tracing.
use super::{Endpoint, Routes};
use crate::tn4::{PAYLOAD_MASK, PORT_COUNT, snowmelt};
use crate::trpc::{BridgeError, Call, Reply, method, service};

mod reports;
mod sweep;
pub(super) use reports::eligible;
use reports::{kind, selector};

const CAPACITY: usize = 100;
const POOL: usize = 620;
const GROUPS: usize = 8;
const ROW: u8 = 1;
const RESYNC: u8 = 3;
const RECLAIM_SECONDS: u32 = 60 * 60;
const VACANT: Endpoint = Endpoint {
    route: 0,
    subnet: 0,
};
const SUSPECT: u16 = 1 << 15;
const INLINE_SNOW: u16 = 1 << 14;
const IO_METADATA: u16 = 1 << 13;
const UNCHANGED: u16 = 1 << 12;
const KEY_BITS: u32 = 8;
const GROUP_MASK: u16 = 7;
const OFFSET_BITS: u32 = 10;
const OFFSET_MASK: u16 = (1 << OFFSET_BITS) - 1;
const PATH_LEN: usize = 2;
const IO_META_FLAG: u8 = 2;
const IO_ADDRESS: usize = 3;
const IO_LABEL_END: usize = 10;
const _: () = assert!(
    POOL <= OFFSET_MASK as usize && PAYLOAD_MASK <= 63 && GROUPS <= GROUP_MASK as usize + 1
);

#[derive(Clone, Copy)]
struct SnowGroup {
    path: Endpoint,
    address: u8,
    refs: u8,
}

impl SnowGroup {
    const EMPTY: Self = Self {
        path: VACANT,
        address: 0,
        refs: 0,
    };
}

// A regular span points to [route, subnet, payload...] in the shared pool.
// A snow slot instead holds a group index + key in the tag and the exact
// little-endian word in the span. Timestamps and gap flags stay per key.
#[derive(Clone, Copy)]
struct Sample {
    seen: u32,
    tag: u16,
    span: u16,
}
impl Sample {
    const EMPTY: Self = Self {
        seen: 0,
        tag: 0,
        span: 0,
    };
    fn group(self) -> Option<usize> {
        (self.tag & INLINE_SNOW != 0).then_some(usize::from((self.tag >> KEY_BITS) & GROUP_MASK))
    }
    fn id(self) -> u32 {
        if self.group().is_some() {
            snowmelt::REPORT
        } else {
            u32::from(self.tag) & crate::tn4::MESSAGE_MASK
        }
    }
    fn suspect(self) -> bool {
        self.tag & SUSPECT != 0
    }
    fn offset(self) -> usize {
        usize::from(self.span & OFFSET_MASK)
    }
    fn len(self) -> usize {
        usize::from(self.span >> OFFSET_BITS)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Optional,
    Directory,
    Channel,
    Telemetry,
    Fault,
}

const FIRST_READING: u8 = 0x19;
const LAST_READING: u8 = 0x30;
const IO_UNUSED: u8 = 0;
const IO_DISABLED: u8 = 0xff;

fn measured_key(key: u8) -> bool {
    (FIRST_READING..=LAST_READING).contains(&key)
}

fn active_channel(id: u32, data: &[u8]) -> bool {
    let at = if id == reports::IO_DISCOVERY {
        IO_LABEL_END
    } else {
        IO_ADDRESS
    };
    matches!(data.get(at), Some(&ty) if !matches!(ty, IO_UNUSED | IO_DISABLED))
}

fn priority(id: u32, data: &[u8]) -> Priority {
    use crate::tn4::message;
    match id {
        snowmelt::REPORT if data.get(2).is_none_or(|&k| !measured_key(k)) => Priority::Optional,
        message::NETWORK_ERROR => Priority::Fault,
        reports::IO_DISCOVERY | reports::IO_REPLY | reports::IO_CHANGE => {
            if active_channel(id, data) {
                Priority::Channel
            } else {
                Priority::Directory
            }
        }
        _ => Priority::Telemetry,
    }
}

pub struct StatusCache {
    slots: [Sample; CAPACITY],
    groups: [SnowGroup; GROUPS],
    bytes: [u8; POOL],
    end: u16,
    used: u8,
    generation: u64,
    missed: u64,
    probes: u64,
    evictions: u64,
    subscribed: bool,
    resync: bool,
    pending: heapless::Deque<u8, 24>,
    walks: [sweep::Walk; PORT_COUNT],
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<StatusCache>() <= 1728);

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
            groups: [SnowGroup::EMPTY; GROUPS],
            bytes: [0; POOL],
            end: 0,
            used: 0,
            generation: 0,
            missed: 0,
            probes: 0,
            evictions: 0,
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
        self.groups.fill(SnowGroup::EMPTY);
        self.end = 0;
        self.used = 0;
        self.walks.fill(sweep::Walk::EMPTY);
        self.subscribed = false;
        self.invalidated();
    }
    fn path(&self, s: Sample) -> Endpoint {
        if s.tag == 0 {
            return VACANT;
        }
        if let Some(group) = s.group() {
            return self.groups.get(group).map_or(VACANT, |g| g.path);
        }
        match self.bytes.get(s.offset()..).and_then(|d| d.first_chunk()) {
            Some(&[route, subnet]) => Endpoint { route, subnet },
            None => VACANT,
        }
    }

    fn payload(&self, s: Sample) -> Option<&[u8]> {
        if s.tag == 0 || s.group().is_some() {
            return None;
        }
        self.bytes.get(s.offset() + PATH_LEN..)?.get(..s.len())
    }

    fn snow(&self, s: Sample) -> Option<[u8; 5]> {
        if s.id() != snowmelt::REPORT {
            return None;
        }
        if let Some(g) = s.group() {
            let [lo, hi] = s.span.to_le_bytes();
            return Some([self.groups.get(g)?.address, 1, s.tag as u8, lo, hi]);
        }
        self.payload(s)?.try_into().ok()
    }

    fn remove(&mut self, i: usize) {
        let Some(row) = self.slots.get_mut(i).filter(|s| s.tag != 0) else {
            return;
        };
        let s = core::mem::replace(row, Sample::EMPTY);
        self.used -= 1;
        if let Some(g) = s.group() {
            if let Some(group) = self.groups.get_mut(g) {
                group.refs = group.refs.saturating_sub(1);
            }
            return;
        }
        let len = PATH_LEN + s.len();
        let start = s.offset();
        let after = start + len;
        if after > usize::from(self.end) || usize::from(self.end) > POOL {
            return;
        }
        let ptr = self.bytes.as_mut_ptr();
        // SAFETY: both ranges are within the validated pool; they can overlap.
        unsafe {
            core::ptr::copy(
                ptr.add(after),
                ptr.add(start),
                usize::from(self.end) - after,
            );
        }
        self.end -= len as u16;
        for other in &mut self.slots {
            if other.group().is_none() && other.offset() >= after {
                other.span -= len as u16;
            }
        }
    }
    fn retire_where(&mut self, matches: impl Fn(Endpoint, u32) -> bool) {
        let used = self.used;
        for i in 0..CAPACITY {
            let s = self.slots[i];
            if s.tag != 0 && matches(self.path(s), s.id()) {
                self.remove(i);
            }
        }
        if self.used != used {
            self.invalidated();
        }
    }
    pub(super) fn readdress_snowmelt(&mut self, path: Endpoint) {
        self.retire_where(|p, id| p == path && id == snowmelt::REPORT);
    }
    pub(super) fn retire(&mut self, matches: impl Fn(Endpoint) -> bool) {
        self.retire_where(|p, _| matches(p));
    }
    pub(super) fn gap(&mut self, port: usize, routes: &Routes) {
        let mut changed = false;
        for i in 0..CAPACITY {
            let s = self.slots[i];
            if s.tag != 0 && !s.suspect() && routes.includes_port(self.path(s), port as u8) {
                self.slots[i].tag |= SUSPECT;
                changed = true;
            }
        }
        if changed {
            self.invalidated();
        }
    }

    fn find(&self, path: Endpoint, id: u32, key: u32) -> Option<usize> {
        let family = kind(id);
        self.slots.iter().position(|&s| {
            if s.tag == 0 {
                return false;
            }
            // A single report can contain 20 keys. Reject unrelated inline
            // keys by tag before fetching the endpoint or rebuilding a row.
            if let Some(index) = s.group() {
                return id == snowmelt::REPORT
                    && s.tag as u8 == key as u8
                    && self.groups.get(index).is_some_and(|g| {
                        g.path == path && u32::from(g.address) == key >> KEY_BITS
                    });
            }
            let stored = s.id();
            kind(stored) == family
                && self.path(s) == path
                && self.payload(s).and_then(|p| selector(stored, p)) == Some(key)
        })
    }

    fn victim(&self, incoming: Priority, now: u32, needed: usize) -> Option<usize> {
        let mut available = 0;
        let (_, index) = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| {
                if s.tag == 0 || (needed != 0 && s.group().is_some()) {
                    return None;
                }
                let p = if let Some(data) = self.snow(s) {
                    priority(snowmelt::REPORT, &data)
                } else {
                    priority(s.id(), self.payload(s)?)
                };
                let age = now.wrapping_sub(s.seen);
                // Repeat reads refresh observation time, never the priority of an
                // optional key. Reclaim lower classes before competing with peers.
                if p > incoming || (p == incoming && age < RECLAIM_SECONDS) {
                    return None;
                }
                if needed != 0 {
                    available += PATH_LEN + s.len();
                }
                Some(((p, s.tag & UNCHANGED == 0, core::cmp::Reverse(age)), i))
            })
            .min()?;
        // Do not discard other channels if the full incoming row cannot fit.
        (available >= needed).then_some(index)
    }

    fn group_for(&self, path: Endpoint, address: u8) -> Option<usize> {
        self.groups
            .iter()
            .position(|g| g.refs != 0 && g.path == path && g.address == address)
            .or_else(|| self.groups.iter().position(|g| g.refs == 0))
    }

    fn store(&mut self, path: Endpoint, sample: Sample, data: &[u8], old: Option<usize>) {
        let id = sample.id();
        let group = if id == snowmelt::REPORT {
            data.first().and_then(|&a| self.group_for(path, a))
        } else {
            None
        };
        let size = if group.is_some() {
            0
        } else {
            PATH_LEN + data.len()
        };
        let mut spare = old.or_else(|| self.slots.iter().position(|s| s.tag == 0));
        let mut retired = false;
        while spare.is_none() || usize::from(self.end) + size > POOL {
            let needed = (usize::from(self.end) + size).saturating_sub(POOL);
            let Some(i) = self.victim(priority(id, data), sample.seen, needed) else {
                self.missed = self.missed.saturating_add(1);
                if retired || old.is_some() {
                    self.invalidated();
                }
                return;
            };
            self.remove(i);
            self.evictions = self.evictions.saturating_add(1);
            retired = true;
            spare.get_or_insert(i);
        }
        let Some(i) = spare else { return };
        let Some(slot) = self.slots.get_mut(i) else {
            return;
        };
        if let (Some(g), &[address, 1, key, lo, hi]) = (group, data) {
            let Some(entry) = self.groups.get_mut(g) else {
                return;
            };
            *entry = SnowGroup {
                path,
                address,
                refs: entry.refs + 1,
            };
            *slot = Sample {
                tag: INLINE_SNOW | (g as u16) << KEY_BITS | u16::from(key),
                span: u16::from_le_bytes([lo, hi]),
                ..sample
            };
        } else {
            let Some((path_bytes, dst)) = self
                .bytes
                .get_mut(usize::from(self.end)..)
                .and_then(|rest| rest.split_first_chunk_mut::<PATH_LEN>())
            else {
                return;
            };
            path_bytes.copy_from_slice(&[path.route, path.subnet]);
            let Some(dst) = dst.get_mut(..data.len()) else {
                return;
            };
            dst.copy_from_slice(data);
            *slot = Sample {
                span: ((data.len() as u16) << OFFSET_BITS) | self.end,
                ..sample
            };
            self.end += size as u16;
        }
        self.used += 1;
        if retired {
            self.invalidated();
        } else {
            self.changed(i);
        }
    }

    fn record(&mut self, path: Endpoint, id: u32, data: &[u8], now: u32) {
        let Some(key) = selector(id, data) else {
            return;
        };
        let existing = self.find(path, id, key);
        let mut sample = Sample {
            seen: now,
            tag: id as u16,
            span: 0,
        };
        let mut channel = heapless::Vec::<u8, { PAYLOAD_MASK as usize }>::new();
        let mut data = data;
        if let Some(i) = existing {
            let Some(&old) = self.slots.get(i) else {
                return;
            };
            if let (Some(_), &[_, _, _, lo, hi]) = (old.group(), data) {
                let span = u16::from_le_bytes([lo, hi]);
                sample.tag = old.tag & !(SUSPECT | UNCHANGED);
                sample.span = span;
                self.replace(i, sample, old.span == span);
                return;
            }
            let Some(previous) = self.payload(old) else {
                return;
            };
            // The latest value remains a real change/reply, not a synthetic
            // discovery. Carry the count and label only for the same type.
            if matches!(id, reports::IO_REPLY | reports::IO_CHANGE)
                && let Some(meta) = Self::channel_meta(old, previous, data)
                && channel.extend_from_slice(data).is_ok()
                && channel.extend_from_slice(meta).is_ok()
            {
                sample.tag |= IO_METADATA;
                data = channel.as_slice();
            }
            if previous.len() == data.len() {
                let same = previous == data && (old.tag & IO_METADATA == sample.tag & IO_METADATA);
                let start = old.offset() + PATH_LEN;
                if !same && let Some(dst) = self.bytes.get_mut(start..start + data.len()) {
                    dst.copy_from_slice(data);
                }
                sample.span = old.span;
                self.replace(i, sample, same);
                return;
            }
            self.remove(i);
        }
        self.store(path, sample, data, existing);
    }

    fn channel_meta<'a>(s: Sample, previous: &'a [u8], data: &[u8]) -> Option<&'a [u8]> {
        if s.suspect() {
            return None;
        }
        let (at, meta) = if s.id() == reports::IO_DISCOVERY {
            (IO_LABEL_END, previous.get(IO_ADDRESS..IO_LABEL_END)?)
        } else if s.tag & IO_METADATA != 0 {
            (
                IO_ADDRESS,
                previous
                    .last_chunk::<{ IO_LABEL_END - IO_ADDRESS }>()?
                    .as_slice(),
            )
        } else {
            return None;
        };
        (previous.get(at)? == data.get(IO_ADDRESS)?).then_some(meta)
    }

    fn replace(&mut self, i: usize, mut sample: Sample, same_value: bool) {
        let Some(s) = self.slots.get_mut(i) else {
            return;
        };
        let silent = same_value && !s.suspect() && s.id() == sample.id();
        if same_value {
            sample.tag |= UNCHANGED;
        }
        *s = sample;
        if !silent {
            self.changed(i);
        }
    }

    pub(super) fn observe(&mut self, path: Endpoint, id: u32, data: &[u8], now: u32) {
        if id == snowmelt::REPORT {
            if let Some((address, pairs)) = snowmelt::status(data) {
                for (i, &[key, lo, hi]) in pairs.iter().enumerate() {
                    if !pairs
                        .get(i + 1..)
                        .is_some_and(|rest| rest.iter().any(|p| p[0] == key))
                    {
                        self.record(path, id, &[address, 1, key, lo, hi], now);
                    }
                }
            }
        } else {
            self.record(path, id, data, now);
        }
    }
    fn row(&self, reply: &mut Reply, slot: usize, generation: u64) {
        let Some(&s) = self.slots.get(slot).filter(|s| s.tag != 0) else {
            return;
        };
        let path = self.path(s);
        reply.append(&[slot as u8]);
        reply.append(&generation.to_le_bytes());
        reply.append(&s.seen.to_le_bytes());
        let meta = if s.tag & IO_METADATA != 0 {
            IO_META_FLAG
        } else {
            0
        };
        reply.append(&[
            u8::from(s.suspect()) | meta,
            path.port(),
            path.subnet,
            path.node(),
        ]);
        reply.append(&(s.id() as u16).to_le_bytes());
        if let Some(data) = self.snow(s) {
            reply.append(&data);
        } else if let Some(data) = self.payload(s) {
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
                r.append(&(POOL as u16).to_le_bytes());
                r.append(&self.end.to_le_bytes());
                r.append(&self.evictions.to_le_bytes());
                let mut counts = [0u8; reports::Family::Other as usize + 1];
                for s in self.slots.iter().filter(|s| s.tag != 0) {
                    counts[reports::family(s.id()) as usize] += 1;
                }
                r.append(&counts);
                r
            }
            (service::REQUEST, [ROW, cursor]) => {
                let mut r = call.ok(call.body);
                if let Some(i) = (usize::from(*cursor)..CAPACITY)
                    .find(|&i| self.slots.get(i).is_some_and(|s| s.tag != 0))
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
