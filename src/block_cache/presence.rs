//! Normal-mode directory of actual peer RX, separate from block values and TX counters.
use super::{Cache, Endpoint, Routes};
use crate::device_pool::{DevicePool, PEER, Peer, ROW};
use crate::tn4::PORT_COUNT;
use crate::trpc::{BridgeError, Call, Reply, method, service};

const CAPACITY: usize = crate::device_pool::BYTES / PEER;

impl Peer {
    fn path(&self) -> Endpoint {
        Endpoint {
            route: self.route,
            subnet: self.subnet,
        }
    }
    fn age(&self, now: u32) -> u32 {
        now.wrapping_sub(u32::from_le_bytes(self.last))
    }
}
fn index(pool: &DevicePool, path: Endpoint) -> Option<usize> {
    pool.peers().iter().position(|p| p.path() == path)
}
fn peer_mut(pool: &mut DevicePool, path: Endpoint) -> Option<&mut Peer> {
    pool.peers_mut().iter_mut().find(|p| p.path() == path)
}
// A quiet interval is not a declaration that the device has left the network.
const RETURN_SECONDS: u32 = crate::inventory::DEVICE_TTL_SECONDS;
pub(super) const RETENTION_SECONDS: u32 = 24 * 60 * 60;
const NEEDS_ID: u8 = 1;
const RETRY_ID: u8 = 2;
const INCOMPLETE: u8 = 4;
const REPAIR_IO: u8 = 8;
const PROBE_WAIT_MS: u32 = crate::normal_read::WINDOW_MS;
const RECHECK_MS: u32 = 60_000;

#[derive(Clone, Copy)]
enum Phase {
    Queued,
    Waiting(u32),
    Backoff(u32),
}

#[derive(Clone, Copy)]
struct Verification {
    path: Endpoint,
    phase: Phase,
    missed: bool,
}
const NEW: u8 = 1;
const RETURNED: u8 = 2;
const RESYNC: u8 = 3;

#[derive(Clone, Copy)]
enum Notice {
    None,
    Row(u16, u8),
    Resync,
}

// An empty probe must have an all-zero representation in the reset BSS.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Probe {
    Idle,
    Active(Verification),
}

pub(super) struct Directory {
    probes: u8,
    pub(super) subscribed: bool,
    notice: Notice,
    generation: u32,
    untracked: u32,
    evictions: u32,
    evicted_rows: u32,
    now: u32,
    verify: [Probe; PORT_COUNT],
    pressure: bool,
    refill: u16,
}

impl Directory {
    pub(super) fn seconds(&self) -> u32 {
        self.now
    }

    pub(super) fn recently_heard(&self, pool: &DevicePool, path: Endpoint) -> bool {
        pool.peers()
            .iter()
            .find(|p| p.path() == path)
            .is_some_and(|p| p.age(self.now) < RETURN_SECONDS)
    }
    pub(super) const EMPTY: Self = Self {
        probes: 0,
        subscribed: false,
        notice: Notice::None,
        generation: 0,
        untracked: 0,
        evictions: 0,
        evicted_rows: 0,
        now: 0,
        verify: [Probe::Idle; PORT_COUNT],
        pressure: false,
        refill: 0,
    };

    fn changed(&mut self, notice: Notice) {
        self.generation = self.generation.wrapping_add(1);
        if self.subscribed {
            self.notice = if matches!(self.notice, Notice::None) {
                notice
            } else {
                Notice::Resync
            };
        }
    }
    fn remove(&mut self, pool: &mut DevicePool, i: usize) {
        if let Some(peer) = pool.peers().get(i) {
            self.cancel(peer.path());
            pool.remove_peer(i);
            self.changed(Notice::Resync);
        }
    }
    pub(super) fn forget(
        &mut self,
        pool: &mut DevicePool,
        routes: &Routes,
        port: u8,
        address: Option<(u8, u8)>,
    ) {
        for i in (0..pool.peers().len()).rev() {
            if let Some(p) = pool.peers().get(i).map(Peer::path)
                && address.is_none_or(|a| a == (p.subnet, p.node()))
                && routes.includes_port(p, port)
            {
                self.remove(pool, i);
            }
        }
    }
    pub(super) fn merge(&mut self, pool: &mut DevicePool, home: Endpoint, via: Endpoint) {
        self.cancel(home);
        self.cancel(via);
        if let Some(j) = index(pool, via)
            && let Some(&other) = pool.peers().get(j)
        {
            if let Some(row) = peer_mut(pool, home) {
                row.flags |= other.flags & (INCOMPLETE | REPAIR_IO);
                if other.age(self.now) < row.age(self.now) {
                    row.last = other.last;
                }
                self.remove(pool, j);
            } else if let Some(row) = pool.peers_mut().get_mut(j) {
                row.route = home.route;
                row.subnet = home.subnet;
            }
        }
        self.changed(Notice::Resync);
    }
    pub(super) fn reset(&mut self) {
        self.verify.fill(Probe::Idle);
        self.pressure = false;
        self.probes = 0;
        self.subscribed = false;
        self.notice = Notice::None;
        self.changed(Notice::Resync);
    }
    fn cancel(&mut self, path: Endpoint) {
        if let Some(probe) = self.verify.get_mut(usize::from(path.port()))
            && matches!(probe, Probe::Active(v) if v.path == path)
        {
            *probe = Probe::Idle;
        }
    }
    pub(super) fn reclaimed(&mut self, count: u16) {
        self.evicted_rows = self.evicted_rows.saturating_add(u32::from(count));
    }

    pub(super) fn oldest(&self, pool: &DevicePool, keep: Option<Endpoint>) -> Option<Endpoint> {
        pool.peers()
            .iter()
            .filter(|p| Some(p.path()) != keep)
            .max_by_key(|p| p.age(self.now))
            .map(Peer::path)
    }

    pub(super) fn need_space(&mut self) {
        self.pressure = true;
    }
    pub(super) fn incomplete(&mut self, pool: &mut DevicePool, path: Endpoint) {
        if let Some(row) = peer_mut(pool, path) {
            row.flags |= INCOMPLETE;
        }
    }
    pub(super) fn mark_io(&mut self, pool: &mut DevicePool, path: Endpoint) {
        if let Some(row) = peer_mut(pool, path) {
            row.flags |= REPAIR_IO;
        }
    }
    pub(super) fn needs_io(&self, pool: &DevicePool, path: Endpoint) -> bool {
        pool.peers()
            .iter()
            .any(|p| p.path() == path && p.flags & REPAIR_IO != 0)
    }
    pub(super) fn io_sent(&mut self, pool: &mut DevicePool, path: Endpoint) {
        if let Some(row) = peer_mut(pool, path) {
            row.flags &= !REPAIR_IO;
        }
    }
    fn refill_peer(&mut self, pool: &mut DevicePool) -> Option<Endpoint> {
        if usize::from(self.refill) >= pool.peers().len() {
            self.refill = 0;
        }
        let row = pool.peers_mut().get_mut(usize::from(self.refill))?;
        self.refill += 1;
        if row.flags & INCOMPLETE == 0 || row.age(self.now) >= RETURN_SECONDS {
            return None;
        }
        row.flags &= !INCOMPLETE;
        Some(row.path())
    }
    pub(super) fn gap(&mut self, routes: &Routes, port: usize, ms: u32) {
        for probe in &mut self.verify {
            if let Probe::Active(v) = probe
                && routes.includes_port(v.path, port as u8)
            {
                v.phase = Phase::Backoff(ms);
                v.missed = false;
            }
        }
    }

    // A busy line must not block verification on other ports. Limit the
    // cost of compaction to one whole-device retirement per tick.
    fn tick(&mut self, pool: &DevicePool, ms: u32) -> Option<Endpoint> {
        for probe in &mut self.verify {
            let Probe::Active(v) = probe else { continue };
            match v.phase {
                Phase::Waiting(at) if ms.wrapping_sub(at) >= PROBE_WAIT_MS => {
                    if v.missed {
                        let path = v.path;
                        *probe = Probe::Idle;
                        return Some(path);
                    }
                    v.missed = true;
                    v.phase = Phase::Backoff(ms);
                }
                Phase::Backoff(at) if ms.wrapping_sub(at) >= RECHECK_MS => {
                    v.phase = Phase::Queued;
                }
                _ => {}
            }
        }
        let min_age = if core::mem::take(&mut self.pressure) {
            RETURN_SECONDS + 1
        } else {
            RETENTION_SECONDS
        };
        if let Some((_, path)) = pool
            .peers()
            .iter()
            .map(|p| (p.age(self.now), p.path()))
            .filter(|(age, p)| {
                *age >= min_age
                    && matches!(self.verify.get(usize::from(p.port())), Some(Probe::Idle))
            })
            .max_by_key(|(age, _)| *age)
            && let Some(slot) = self.verify.get_mut(usize::from(path.port()))
        {
            *slot = Probe::Active(Verification {
                path,
                phase: Phase::Queued,
                missed: false,
            });
        }
        None
    }
    fn queued(&self, port: usize) -> Option<Endpoint> {
        match self.verify.get(port)? {
            Probe::Active(v) if matches!(v.phase, Phase::Queued) => Some(v.path),
            _ => None,
        }
    }

    pub(super) fn completed(&mut self, path: Endpoint, ms: u32, sent: bool) -> bool {
        if let Some(Probe::Active(v)) = self.verify.get_mut(usize::from(path.port()))
            && v.path == path
            && matches!(v.phase, Phase::Queued)
        {
            v.phase = if sent {
                Phase::Waiting(ms)
            } else {
                Phase::Backoff(ms)
            };
            return true;
        }
        false
    }
    pub(super) fn probe_due(&self, port: usize) -> bool {
        port < PORT_COUNT && (self.probes & (1 << port) != 0 || self.queued(port).is_some())
    }
    pub(super) fn next_probe(&mut self, pool: &mut DevicePool, port: u8) -> Option<Endpoint> {
        if let Some(target) = self.queued(usize::from(port)) {
            return Some(target);
        }
        if !self.probe_due(usize::from(port)) {
            return None;
        }
        for peer in pool.peers_mut() {
            let p = peer.path();
            let f = &mut peer.flags;
            if p.port() == port && *f & NEEDS_ID != 0 {
                *f = (*f & !NEEDS_ID) | RETRY_ID;
                return Some(p);
            }
        }
        self.probes &= !(1 << port);
        None
    }
    pub(super) fn retry_probes(&mut self, pool: &mut DevicePool, port: u8) {
        for peer in pool.peers_mut() {
            let p = peer.path();
            let f = &mut peer.flags;
            if p.port() == port && *f & RETRY_ID != 0 {
                *f |= NEEDS_ID;
                self.probes |= 1 << port;
            }
        }
    }
    fn row(&self, pool: &DevicePool, reply: &mut Reply, routes: &Routes, i: usize) {
        if let Some(peer) = pool.peers().get(i) {
            let p = peer.path();
            reply.append(&[p.port(), p.subnet, p.node(), routes.ports(p)]);
            reply.append(&peer.last);
        }
    }
}

impl Cache<'_> {
    pub fn presence_time(&mut self, seconds: u32) {
        self.state.presence.now = seconds;
    }

    pub(super) fn heard(&mut self, path: Endpoint, identity: bool) -> bool {
        if path.node() == 0 {
            return true;
        }
        let ep = self.routes.resolve(path);
        // A physical counter may already have been admitted by RX.
        // Claim it before reclaiming unowned routes, then reserve both
        // missing records together. Re-find the dense row after compaction.
        let route = [path.port(), path.subnet, path.node()];
        let fresh = index(self.store.pool(), ep).is_none();
        let claimed = self.store.inventory.traffic.claim(route);
        let needed = if fresh { PEER } else { 0 } + if claimed { 0 } else { ROW };
        if self.reserve(needed, None, Some(ep)).is_none()
            || (!claimed && !self.store.inventory.traffic.claim(route))
        {
            self.state.presence.untracked = self.state.presence.untracked.saturating_add(1);
            return false;
        }
        let p = &mut self.state.presence;
        p.cancel(ep);
        let pool = self.store.pool_mut();
        let (i, kind) = if fresh {
            let i = pool.peers().len();
            if pool
                .push_peer(Peer {
                    route: ep.route,
                    subnet: ep.subnet,
                    flags: 0,
                    last: p.now.to_le_bytes(),
                })
                .is_none()
            {
                return false;
            }
            (i, Some(NEW))
        } else if let Some(i) = index(pool, ep) {
            let returned = pool
                .peers()
                .get(i)
                .is_some_and(|peer| peer.age(p.now) > RETURN_SECONDS);
            (i, returned.then_some(RETURNED))
        } else {
            return false;
        };
        let Some(row) = pool.peers_mut().get_mut(i) else {
            return false;
        };
        row.last = p.now.to_le_bytes();
        if identity {
            row.flags &= !(NEEDS_ID | RETRY_ID);
        } else if kind.is_some() {
            row.flags |= NEEDS_ID;
            p.probes |= 1 << ep.port();
        }
        if let Some(kind) = kind {
            p.changed(Notice::Row(i as u16, kind));
            if kind == RETURNED {
                // A peer may have changed while disconnected without generating a line fault.
                let ms = p.now.wrapping_mul(1000);
                self.status_returned(ep);
                let mut cursor = 0;
                while let Some(slot) = self.store.next(cursor) {
                    cursor = slot + 1;
                    if self.store.key(slot).endpoint() == ep {
                        self.repair_row(slot, ms);
                    }
                }
            }
        }
        true
    }
    pub(super) fn check_presence(&mut self, ms: u32) {
        if let Some(old) = self.state.presence.tick(self.store.pool(), ms) {
            self.evict_peer(old);
        }
        if self.refill_ready()
            && let Some(p) = self.state.presence.refill_peer(self.store.pool_mut())
        {
            if let Some(i) = self.entry(super::Key::identity(p)) {
                self.schedule_identity(i, p);
            } else if let Some(row) = peer_mut(self.store.pool_mut(), p) {
                row.flags |= NEEDS_ID;
                self.state.presence.probes |= 1 << p.port();
            }
        }
    }

    pub(super) fn evict_peer(&mut self, old: Endpoint) {
        let before = self.state.used;
        self.store
            .inventory
            .retire(self.routes.ports(old), old.subnet, old.node());
        self.forget(old.port(), Some((old.subnet, old.node())));
        let p = &mut self.state.presence;
        p.evictions = p.evictions.saturating_add(1);
        p.reclaimed(before - self.state.used);
    }

    pub fn presence_report(&mut self) -> Option<Reply> {
        let p = &mut self.state.presence;
        let notice = core::mem::replace(&mut p.notice, Notice::None);
        let kind = match notice {
            Notice::None => return None,
            Notice::Resync => RESYNC,
            Notice::Row(_, k) => k,
        };
        let mut r = Reply::report(method::NORMAL_PRESENCE, &[kind]);
        r.append(&p.generation.to_le_bytes());
        r.append(&p.now.to_le_bytes());
        if let Notice::Row(i, _) = notice {
            p.row(self.store.pool(), &mut r, self.routes, usize::from(i));
        }
        Some(r)
    }
    pub fn presence_lost(&mut self) {
        self.state.presence.notice = Notice::Resync;
    }
    pub fn presence_request(&mut self, call: &Call<'_>) -> Reply {
        let p = &mut self.state.presence;
        match (call.service, call.body) {
            (service::REQUEST, []) => {
                let mut r = call.ok(&[0]);
                r.append(&(CAPACITY as u16).to_le_bytes());
                r.append(&(self.store.pool().peers().len() as u16).to_le_bytes());
                r.append(&p.generation.to_le_bytes());
                r.append(&p.now.to_le_bytes());
                for c in [p.untracked, p.evictions, p.evicted_rows] {
                    r.append(&c.to_le_bytes());
                }
                r.append(&[u8::from(p.subscribed)]);
                r
            }
            (service::REQUEST, [1, a, b]) => {
                let i = u16::from_le_bytes([*a, *b]);
                let mut r = call.ok(call.body);
                p.row(self.store.pool(), &mut r, self.routes, usize::from(i));
                r
            }
            (service::UPDATE, [on @ 0..=1]) => {
                p.subscribed = *on != 0;
                if !p.subscribed {
                    p.notice = Notice::None;
                }
                call.ok(call.body)
            }
            _ => call.error(BridgeError::InvalidRequest),
        }
    }
}
