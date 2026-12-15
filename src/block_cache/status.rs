//! Last observed operating samples, packed beside blocks, counters and inventory.
use super::{Cache, Endpoint};
use crate::tn4::{PAYLOAD_MASK, PORT_COUNT, snowmelt};
use crate::trpc::{BridgeError, Call, Reply, method, service};

mod reports;
mod sweep;
use reports::{kind, selector};

use super::storage::{GROUP, Page};
const PREFIX: usize = 7; // length, seconds, tag
const HEADER: usize = PREFIX + 2; // path or inline snow word
const PAGES: usize = crate::device_pool::BYTES / (HEADER * GROUP) + 1;
const CAPACITY: usize = PAGES * GROUP;
const _: () = assert!(CAPACITY < 1 << 15);
const GROUPS: usize = 8;
const ROW: u8 = 1;
const VACANT: Endpoint = Endpoint {
    route: 0,
    subnet: 0,
};
const CAPTURE_GAP: u16 = 1 << 15;
const INLINE_SNOW: u16 = 1 << 14;
const IO_METADATA: u16 = 1 << 13;
const UNCHANGED: u16 = 1 << 12;
const BEFORE_RETURN: u16 = 1 << 11;
const SUSPECT: u16 = CAPTURE_GAP | BEFORE_RETURN;
const KEY_BITS: u32 = 8;
const GROUP_MASK: u16 = 7;
const GAP_FLAG: u8 = 1;
const IO_META_FLAG: u8 = 2;
const BEFORE_RETURN_FLAG: u8 = 4;
const IO_ADDRESS: usize = 3;
const IO_LABEL_END: usize = 10;
const _: () = assert!(PAYLOAD_MASK <= 63 && GROUPS <= GROUP_MASK as usize + 1);

#[derive(Clone, Copy)]
struct SnowGroup {
    path: Endpoint,
    address: u8,
    refs: u16,
}

impl SnowGroup {
    const EMPTY: Self = Self {
        path: VACANT,
        address: 0,
        refs: 0,
    };
}

// A regular header precedes [route, subnet, payload...] in the shared pool.
// A snow slot instead holds a group index + key in the tag and the exact
// little-endian word in the span. Timestamps and gap flags stay per key.
#[derive(Clone, Copy)]
struct Sample {
    seen: u32,
    tag: u16,
    span: u16,
    offset: u16,
}
impl Sample {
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
    fn header(self) -> [u8; HEADER] {
        let [a, b, c, d] = self.seen.to_le_bytes();
        let [e, f] = self.tag.to_le_bytes();
        let [g, h] = self.span.to_le_bytes();
        [(self.size() - HEADER) as u8, a, b, c, d, e, f, g, h]
    }
    fn size(self) -> usize {
        if self.group().is_some() {
            HEADER
        } else {
            HEADER + usize::from(self.span)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Priority {
    Suspect,
    Optional,
    Directory,
    Channel,
    Configuration,
    Telemetry,
    Fault,
    Identity,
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
    pages: [Page; PAGES],
    groups: [SnowGroup; GROUPS],
    used: u16,
    pub(super) changes: super::changes::Changes,
    missed: u32,
    probes: u32,
    evictions: u32,
    walks: [sweep::Walk; PORT_COUNT],
}

impl Default for StatusCache {
    fn default() -> Self {
        Self::new()
    }
}
impl StatusCache {
    pub const MAX_ROW: usize = 3 + 2 + 8 + 1 + 3 + 2 + PAYLOAD_MASK as usize;
    pub const fn new() -> Self {
        Self {
            pages: [Page::EMPTY; PAGES],
            groups: [SnowGroup::EMPTY; GROUPS],
            used: 0,
            changes: super::changes::Changes::EMPTY,
            missed: 0,
            probes: 0,
            evictions: 0,
            walks: [sweep::Walk::EMPTY; PORT_COUNT],
        }
    }
    pub fn lost(&mut self) {
        self.changes.lost();
    }
    pub(super) fn clear(&mut self) {
        self.pages.fill(Page::EMPTY);
        self.groups.fill(SnowGroup::EMPTY);
        self.used = 0;
        self.walks.fill(sweep::Walk::EMPTY);
        self.changes.subscribe(false);
        self.changes.invalidated();
    }
    fn group_for(&self, path: Endpoint, address: u8) -> Option<usize> {
        self.groups
            .iter()
            .position(|g| g.refs != 0 && g.path == path && g.address == address)
            .or_else(|| self.groups.iter().position(|g| g.refs == 0))
    }
}

impl Cache<'_> {
    fn before(&self, i: usize) -> Option<u16> {
        let pool = self.store.pool();
        let size = pool.status_used();
        let start = Page::offset(&self.status.pages, pool.status(size)?, i, HEADER)?;
        size.checked_sub(start as u16)
    }

    #[inline(never)]
    fn sample(&self, i: usize) -> Option<Sample> {
        if !Page::occupied(&self.status.pages, i) {
            return None;
        }
        let offset = self.before(i)?;
        let &[len, a, b, c, d, e, f, g, h] =
            self.store.pool().status(offset)?.first_chunk::<HEADER>()?;
        let tag = u16::from_le_bytes([e, f]);
        Some(Sample {
            seen: u32::from_le_bytes([a, b, c, d]),
            tag,
            span: if tag & INLINE_SNOW != 0 {
                u16::from_le_bytes([g, h])
            } else {
                u16::from(len)
            },
            offset,
        })
    }

    fn samples(&self) -> impl Iterator<Item = (usize, Sample)> {
        let mut cursor = 0;
        core::iter::from_fn(move || {
            let i = Page::next(&self.status.pages, cursor)?;
            cursor = i + 1;
            Some((i, self.sample(i)?))
        })
    }

    fn path(&self, s: Sample) -> Endpoint {
        if let Some(group) = s.group() {
            return self.status.groups.get(group).map_or(VACANT, |g| g.path);
        }
        match self
            .store
            .pool()
            .status(s.offset)
            .and_then(|d| d.get(PREFIX..)?.first_chunk())
        {
            Some(&[route, subnet]) => Endpoint { route, subnet },
            None => VACANT,
        }
    }

    fn payload(&self, s: Sample) -> Option<&[u8]> {
        if s.group().is_some() {
            return None;
        }
        self.store.pool().status(s.offset)?.get(HEADER..s.size())
    }

    fn snow(&self, s: Sample) -> Option<[u8; 5]> {
        if s.id() != snowmelt::REPORT {
            return None;
        }
        if let Some(g) = s.group() {
            let [lo, hi] = s.span.to_le_bytes();
            return Some([self.status.groups.get(g)?.address, 1, s.tag as u8, lo, hi]);
        }
        self.payload(s)?.try_into().ok()
    }

    fn remove_sample(&mut self, i: usize) -> Option<()> {
        let s = self.sample(i)?;
        self.invalidate_probe(self.path(s));
        let size = s.size();
        self.store.pool_mut().remove_status(s.offset, size)?;
        Page::resize(&mut self.status.pages, i, size, 0);
        self.release_sample(s);
        Some(())
    }

    fn release_sample(&mut self, s: Sample) {
        if let Some(g) = s.group().and_then(|g| self.status.groups.get_mut(g)) {
            g.refs -= 1;
        }
        self.status.used -= 1;
    }

    pub(super) fn retire_where(&mut self, matches: &dyn Fn(Endpoint, u32, &super::Routes) -> bool) {
        // Descend: earlier offsets remain valid until the final trim.
        let mut removed = 0;
        for i in (0..CAPACITY).rev() {
            let Some(s) = self.sample(i) else { continue };
            if matches(self.path(s), s.id(), self.routes) {
                self.invalidate_probe(self.path(s));
                Page::resize(&mut self.status.pages, i, s.size(), 0);
                self.release_sample(s);
                removed += s.size() as u16;
            } else if removed != 0 {
                self.store
                    .pool_mut()
                    .pack_status(s.offset, s.size(), removed);
            }
        }
        if removed != 0 {
            self.store.pool_mut().trim_status(removed);
            self.status.changes.invalidated();
        }
    }

    pub(super) fn readdress_snowmelt(&mut self, path: Endpoint) {
        self.retire_where(&|p, id, _| p == path && id == snowmelt::REPORT);
    }

    fn air_role(&self, path: Endpoint) -> Option<u8> {
        self.samples().find_map(|(_, s)| {
            if self.path(s) != path {
                return None;
            }
            reports::air_role(s.id(), self.payload(s)?)
        })
    }

    // A forwarding path can be confirmed after discovery. Reuse both sets of
    // packed records without allocating or manufacturing a new observation.
    #[inline(never)]
    pub(super) fn merge_status(&mut self, home: Endpoint, via: Endpoint) {
        if let (Some(a), Some(b)) = (self.air_role(home), self.air_role(via))
            && a != b
        {
            self.retire_where(&|p, id, _| (p == home || p == via) && reports::is_air(id));
        }
        let mut changed = false;
        let mut cursor = 0;
        while let Some(i) = Page::next(&self.status.pages, cursor) {
            cursor = i + 1;
            let Some(s) = self.sample(i).filter(|s| self.path(*s) == via) else {
                continue;
            };
            changed = true;
            let snow = self.snow(s);
            let data = snow
                .as_ref()
                .map(|v| v.as_slice())
                .or_else(|| self.payload(s));
            let other = data
                .and_then(|d| selector(s.id(), d))
                .and_then(|key| self.find_sample(home, s.id(), key));
            if let Some(j) = other
                && let Some(mut direct) = self.sample(j)
            {
                let same = s.id() == direct.id()
                    && (s.tag ^ direct.tag) & IO_METADATA == 0
                    && if let Some(d) = snow {
                        self.snow(direct) == Some(d)
                    } else {
                        self.payload(direct) == data
                    };
                if same {
                    let now = self.state.presence.seconds();
                    if now.wrapping_sub(s.seen) < now.wrapping_sub(direct.seen) {
                        direct.seen = s.seen;
                    }
                    direct.tag |= s.tag & SUSPECT;
                } else {
                    // No trustworthy ordering across formerly independent paths.
                    direct.tag |= CAPTURE_GAP;
                }
                self.write_header(direct);
                self.remove_sample(i);
                if direct.suspect() {
                    self.queue_repair(home, j, direct.id());
                }
            } else if s.group().is_none()
                && let Some(route) = self
                    .store
                    .pool_mut()
                    .status_mut(s.offset)
                    .and_then(|d| d.get_mut(PREFIX))
            {
                *route = home.route;
            }
            if other.is_none() && s.suspect() {
                self.queue_repair(home, i, s.id());
            }
        }
        // Inline snow keys share a path. Move it only after checking every key.
        for group in &mut self.status.groups {
            if group.path == via {
                group.path = home;
            }
        }
        if changed {
            self.status.changes.invalidated();
        }
    }

    pub(super) fn status_gap(&mut self, port: usize) {
        self.mark_status(CAPTURE_GAP, &|p, routes| {
            routes.includes_port(p, port as u8)
        });
    }

    pub(super) fn status_returned(&mut self, path: Endpoint) {
        self.mark_status(BEFORE_RETURN, &|p, _| p == path);
    }

    fn mark_status(&mut self, reason: u16, affected: &dyn Fn(Endpoint, &super::Routes) -> bool) {
        let mut changed = false;
        for i in 0..CAPACITY {
            if let Some(mut s) = self.sample(i)
                && (reason == BEFORE_RETURN || s.tag & reason == 0)
                && affected(self.path(s), self.routes)
            {
                if s.tag & reason == 0 {
                    s.tag |= reason;
                    self.write_header(s);
                    changed = true;
                }
                self.queue_repair(self.path(s), i, s.id());
            }
        }
        if changed {
            self.status.changes.invalidated();
        }
    }

    fn queue_repair(&mut self, path: Endpoint, i: usize, id: u32) {
        if kind(id) == reports::IO_REPLY {
            self.state.presence.mark_io(self.store.pool_mut(), path);
        }
        self.prioritize(path, i);
    }

    fn find_sample(&self, path: Endpoint, id: u32, key: u32) -> Option<usize> {
        let family = kind(id);
        self.samples().find_map(|(i, s)| {
            if let Some(index) = s.group() {
                return (id == snowmelt::REPORT
                    && s.tag as u8 == key as u8
                    && self.status.groups.get(index).is_some_and(|g| {
                        g.path == path && u32::from(g.address) == key >> KEY_BITS
                    }))
                .then_some(i);
            }
            let stored = s.id();
            (kind(stored) == family
                && self.path(s) == path
                && self.payload(s).and_then(|p| selector(stored, p)) == Some(key))
            .then_some(i)
        })
    }

    // Priority orders victims; it never pins an entry against all future traffic.
    pub(super) fn status_victim(&self) -> Option<(Priority, usize)> {
        let now = self.state.presence.seconds();
        self.samples()
            .filter_map(|(i, s)| {
                let class = if s.suspect() {
                    Priority::Suspect
                } else if let Some(data) = self.snow(s) {
                    priority(snowmelt::REPORT, &data)
                } else {
                    priority(s.id(), self.payload(s)?)
                };
                Some((
                    class,
                    s.tag & UNCHANGED == 0,
                    core::cmp::Reverse(now.wrapping_sub(s.seen)),
                    s.offset, // oldest insertion first even within the same second
                    i,
                ))
            })
            .min()
            .map(|(class, .., i)| (class, i))
    }

    pub(super) fn evict_sample(&mut self, i: usize) -> Option<()> {
        self.remove_sample(i)?;
        self.status.evictions = self.status.evictions.saturating_add(1);
        self.status.changes.changed(i, true);
        Some(())
    }

    fn write_header(&mut self, sample: Sample) -> Option<()> {
        let h = self
            .store
            .pool_mut()
            .status_mut(sample.offset)?
            .first_chunk_mut::<HEADER>()?;
        let header = sample.header();
        h[..PREFIX].copy_from_slice(&header[..PREFIX]);
        if sample.group().is_some() {
            h[PREFIX..].copy_from_slice(&header[PREFIX..]);
        }
        Some(())
    }

    fn store_sample(
        &mut self,
        path: Endpoint,
        mut sample: Sample,
        data: &[u8],
        old: Option<usize>,
    ) -> Option<()> {
        let group = if let (snowmelt::REPORT, &[address, 1, key, lo, hi]) = (sample.id(), data)
            && let Some(g) = self.status.group_for(path, address)
        {
            sample.tag = INLINE_SNOW | (g as u16) << KEY_BITS | u16::from(key);
            sample.span = u16::from_le_bytes([lo, hi]);
            Some((g, address))
        } else {
            sample.span = data.len() as u16;
            None
        };
        let size = sample.size();
        self.reserve(size, None, Some(path))?;
        let i = old.or_else(|| Page::vacant(&self.status.pages))?;
        let before = self.before(i)?;
        let group = match group {
            Some((g, address)) => Some((self.status.groups.get_mut(g)?, address)),
            None => None,
        };
        self.store.pool_mut().add_status(before, size, |dst| {
            let (header, body) = dst.split_first_chunk_mut::<HEADER>()?;
            *header = sample.header();
            if let Some((entry, address)) = group {
                *entry = SnowGroup {
                    path,
                    address,
                    refs: entry.refs + 1,
                };
            } else {
                header[PREFIX..].copy_from_slice(&[path.route, path.subnet]);
                body.get_mut(..data.len())?.copy_from_slice(data);
            }
            Some(())
        })?;
        Page::resize(&mut self.status.pages, i, 0, size);
        self.status.used += 1;
        self.invalidate_probe(path);
        self.status.changes.changed(i, false);
        Some(())
    }
    fn record(&mut self, path: Endpoint, id: u32, data: &[u8], now: u32) {
        let Some(key) = selector(id, data) else {
            return;
        };
        if let Some(role) = reports::air_role(id, data) {
            self.retire_prior_role(path, role);
        }
        let existing = self.find_sample(path, id, key);
        self.check_reading(path, id, data, existing);
        let mut sample = Sample {
            seen: now,
            tag: id as u16,
            span: 0,
            offset: 0,
        };
        let mut channel = heapless::Vec::<u8, { PAYLOAD_MASK as usize }>::new();
        let mut data = data;
        if let Some(i) = existing {
            let Some(old) = self.sample(i) else {
                return;
            };
            if let (Some(_), &[_, _, _, lo, hi]) = (old.group(), data) {
                let span = u16::from_le_bytes([lo, hi]);
                sample.tag = old.tag & !(SUSPECT | UNCHANGED);
                sample.span = span;
                self.replace_sample(i, old, sample, old.span == span);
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
                let start = HEADER;
                if !same
                    && let Some(dst) = self
                        .store
                        .pool_mut()
                        .status_mut(old.offset)
                        .and_then(|d| d.get_mut(start..start + data.len()))
                {
                    dst.copy_from_slice(data);
                }
                sample.span = old.span;
                self.replace_sample(i, old, sample, same);
                return;
            }
            self.remove_sample(i);
        }
        if self.store_sample(path, sample, data, existing).is_none() {
            self.status.missed = self.status.missed.saturating_add(1);
            if existing.is_some() {
                self.status.changes.invalidated();
            }
        }
    }

    fn retire_prior_role(&mut self, path: Endpoint, role: u8) {
        let mut cursor = 0;
        while let Some(i) = Page::next(&self.status.pages, cursor) {
            cursor = i + 1;
            if let Some(s) = self.sample(i)
                && self.path(s) == path
                && let Some(data) = self.payload(s)
                && reports::air_role(s.id(), data).is_some_and(|old| old != role)
            {
                self.remove_sample(i);
                self.status.changes.changed(i, true);
            }
        }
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

    fn replace_sample(&mut self, i: usize, s: Sample, mut sample: Sample, same_value: bool) {
        sample.offset = s.offset;
        let silent = same_value && !s.suspect() && s.id() == sample.id();
        if same_value {
            sample.tag |= UNCHANGED;
        }
        self.write_header(sample);
        if !silent {
            self.invalidate_probe(self.path(sample));
            self.status.changes.changed(i, false);
        }
    }

    pub(super) fn observe_status(&mut self, path: Endpoint, id: u32, data: &[u8], now: u32) {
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
    fn status_row(&self, reply: &mut Reply, slot: usize, generation: u32) {
        let Some(s) = self.sample(slot) else {
            return;
        };
        let path = self.path(s);
        reply.append(&(slot as u16).to_le_bytes());
        reply.append(&generation.to_le_bytes());
        reply.append(&s.seen.to_le_bytes());
        let flags = (u8::from(s.tag & CAPTURE_GAP != 0) * GAP_FLAG)
            | (u8::from(s.tag & IO_METADATA != 0) * IO_META_FLAG)
            | (u8::from(s.tag & BEFORE_RETURN != 0) * BEFORE_RETURN_FLAG);
        reply.append(&[flags, path.port(), path.subnet, path.node()]);
        reply.append(&(s.id() as u16).to_le_bytes());
        if let Some(data) = self.snow(s) {
            reply.append(&data);
        } else if let Some(data) = self.payload(s) {
            reply.append(data);
        }
    }
    pub fn status_report(&mut self) -> Option<Reply> {
        let (mut r, row) = self.status.changes.next(method::NORMAL_STATUS_CACHE)?;
        if let Some((i, generation)) = row {
            self.status_row(&mut r, i, generation);
        }
        Some(r)
    }
    pub fn status_handle(&mut self, call: &Call<'_>, now: u32) -> Reply {
        match (call.service, call.body) {
            (service::REQUEST, []) => {
                let mut r = call.ok(&[0]);
                r.append(&(CAPACITY as u16).to_le_bytes());
                r.append(&self.status.used.to_le_bytes());
                r.append(&self.status.changes.generation.to_le_bytes());
                r.append(&now.to_le_bytes());
                r.append(&self.status.missed.to_le_bytes());
                r.append(&self.status.probes.to_le_bytes());
                r.append(&[u8::from(self.status.changes.subscribed)]);
                let used = self.store.pool().status_used();
                r.append(&(used + self.store.pool().free() as u16).to_le_bytes());
                r.append(&used.to_le_bytes());
                r.append(&self.status.evictions.to_le_bytes());
                r.append(&(crate::device_pool::BYTES as u16).to_le_bytes());
                let mut counts = [0u16; reports::Family::Other as usize + 1];
                for (_, s) in self.samples() {
                    counts[reports::family(s.id()) as usize] += 1;
                }
                for count in counts {
                    r.append(&count.to_le_bytes());
                }
                r
            }
            (service::REQUEST, [ROW, lo, hi]) => {
                let cursor = u16::from_le_bytes([*lo, *hi]);
                let mut r = call.ok(call.body);
                if let Some(i) = Page::next(&self.status.pages, usize::from(cursor)) {
                    self.status_row(&mut r, i, self.status.changes.generation);
                }
                r
            }
            (service::UPDATE, [on @ 0..=1]) => {
                self.status.changes.subscribe(*on != 0);
                call.ok(call.body)
            }
            _ => call.error(BridgeError::InvalidRequest),
        }
    }
}
