//! Normal-mode directory of actual peer RX, separate from block values and TX counters.
use super::{Cache, Endpoint, Routes, SLOTS};
use crate::tn4::{NODE_MASK, PORT_COUNT};
use crate::trpc::{BridgeError, Call, Reply, method, service};

pub(super) const CAPACITY: usize = PORT_COUNT * NODE_MASK as usize;
const _: () = assert!(CAPACITY < u8::MAX as usize);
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
    Row(u8, u8),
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
    paths: [Endpoint; CAPACITY],
    last: [u32; CAPACITY],
    flags: [u8; CAPACITY],
    used: u8,
    probes: u8,
    subscribed: bool,
    notice: Notice,
    generation: u32,
    untracked: u32,
    evictions: u32,
    evicted_rows: u32,
    now: u32,
    verify: [Probe; PORT_COUNT],
    pressure: bool,
    refill: u8,
}

impl Directory {
    pub(super) fn seconds(&self) -> u32 {
        self.now
    }

    pub(super) fn recently_heard(&self, path: Endpoint) -> bool {
        self.index(path)
            .and_then(|i| self.last.get(i))
            .is_some_and(|&at| self.now.wrapping_sub(at) < RETURN_SECONDS)
    }
    pub(super) const EMPTY: Self = Self {
        paths: [Endpoint {
            route: 0,
            subnet: 0,
        }; CAPACITY],
        last: [0; CAPACITY],
        flags: [0; CAPACITY],
        used: 0,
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

    #[inline(never)]
    fn index(&self, path: Endpoint) -> Option<usize> {
        self.paths
            .get(..usize::from(self.used))?
            .iter()
            .position(|&p| p == path)
    }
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
    fn remove(&mut self, i: usize) {
        let Some(last) = self.used.checked_sub(1) else {
            return;
        };
        let j = usize::from(last);
        if i > j || j >= CAPACITY {
            return;
        }
        self.cancel(self.paths[i]);
        self.paths[i] = self.paths[j];
        self.flags[i] = self.flags[j];
        self.last[i] = self.last[j];
        self.used = last;
        self.changed(Notice::Resync);
    }
    pub(super) fn forget(&mut self, routes: &Routes, port: u8, address: Option<(u8, u8)>) {
        for i in (0..usize::from(self.used)).rev() {
            if let Some(&p) = self.paths.get(i)
                && address.is_none_or(|a| a == (p.subnet, p.node()))
                && routes.includes_port(p, port)
            {
                self.remove(i);
            }
        }
    }
    pub(super) fn merge(&mut self, home: Endpoint, via: Endpoint) {
        self.cancel(home);
        self.cancel(via);
        if let Some(j) = self.index(via) {
            if j >= CAPACITY {
                return;
            }
            if let Some(i) = self.index(home).filter(|&i| i < CAPACITY) {
                self.flags[i] |= self.flags[j] & (INCOMPLETE | REPAIR_IO);
                if self.now.wrapping_sub(self.last[j]) < self.now.wrapping_sub(self.last[i]) {
                    self.last[i] = self.last[j];
                }
                self.remove(j);
            } else {
                self.paths[j] = home;
            }
        }
        self.changed(Notice::Resync);
    }
    pub(super) fn reset(&mut self) {
        self.verify.fill(Probe::Idle);
        self.pressure = false;
        self.used = 0;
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

    fn oldest(&self) -> Option<Endpoint> {
        self.paths
            .iter()
            .zip(&self.last)
            .take(usize::from(self.used))
            .max_by_key(|(_, last)| self.now.wrapping_sub(**last))
            .map(|(&p, _)| p)
    }

    pub(super) fn need_space(&mut self) {
        self.pressure = true;
    }
    pub(super) fn incomplete(&mut self, path: Endpoint) {
        if let Some(i) = self.index(path)
            && let Some(flags) = self.flags.get_mut(i)
        {
            *flags |= INCOMPLETE;
        }
    }
    pub(super) fn mark_io(&mut self, path: Endpoint) {
        if let Some(i) = self.index(path)
            && let Some(f) = self.flags.get_mut(i)
        {
            *f |= REPAIR_IO;
        }
    }
    pub(super) fn needs_io(&self, path: Endpoint) -> bool {
        self.index(path)
            .and_then(|i| self.flags.get(i))
            .is_some_and(|f| f & REPAIR_IO != 0)
    }
    pub(super) fn io_sent(&mut self, path: Endpoint) {
        if let Some(f) = self.index(path).and_then(|i| self.flags.get_mut(i)) {
            *f &= !REPAIR_IO;
        }
    }
    // Revisit one owner per maintenance tick, not one timer per evicted row.
    fn refill_peer(&mut self) -> Option<Endpoint> {
        if self.used == 0 {
            return None;
        }
        if self.refill >= self.used {
            self.refill = 0;
        }
        let i = usize::from(self.refill);
        self.refill += 1;
        let p = *self.paths.get(i)?;
        if self.flags.get(i)? & INCOMPLETE == 0 || !self.recently_heard(p) {
            return None;
        }
        *self.flags.get_mut(i)? &= !INCOMPLETE;
        Some(p)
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
    fn tick(&mut self, ms: u32) -> Option<Endpoint> {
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
        if let Some((_, &path)) = self
            .last
            .iter()
            .zip(&self.paths)
            .take(usize::from(self.used))
            .map(|(at, p)| (self.now.wrapping_sub(*at), p))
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
    pub(super) fn next_probe(&mut self, port: u8) -> Option<Endpoint> {
        if let Some(target) = self.queued(usize::from(port)) {
            return Some(target);
        }
        if !self.probe_due(usize::from(port)) {
            return None;
        }
        for i in 0..usize::from(self.used) {
            let p = *self.paths.get(i)?;
            let f = self.flags.get_mut(i)?;
            if p.port() == port && *f & NEEDS_ID != 0 {
                *f = (*f & !NEEDS_ID) | RETRY_ID;
                return Some(p);
            }
        }
        self.probes &= !(1 << port);
        None
    }
    pub(super) fn retry_probes(&mut self, port: u8) {
        for (p, f) in self
            .paths
            .iter()
            .zip(&mut self.flags)
            .take(usize::from(self.used))
        {
            if p.port() == port && *f & RETRY_ID != 0 {
                *f |= NEEDS_ID;
                self.probes |= 1 << port;
            }
        }
    }
    fn row(&self, reply: &mut Reply, routes: &Routes, i: usize) {
        if i < usize::from(self.used)
            && let (Some(&p), Some(t)) = (self.paths.get(i), self.last.get(i))
        {
            reply.append(&[p.port(), p.subnet, p.node(), routes.ports(p)]);
            reply.append(&t.to_le_bytes());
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
        let index = self.state.presence.index(ep);
        if index.is_none()
            && usize::from(self.state.presence.used) == CAPACITY
            && let Some(old) = self.state.presence.oldest()
        {
            self.evict_peer(old);
        }
        let route = [path.port(), path.subnet, path.node()];
        if !self.store.inventory.traffic.claim(route)
            && (self.make_room(crate::device_pool::ROW, None).is_none()
                || !self.store.inventory.traffic.claim(route))
        {
            self.state.presence.untracked = self.state.presence.untracked.saturating_add(1);
        }
        let p = &mut self.state.presence;
        p.cancel(ep);
        let i = index.unwrap_or(usize::from(p.used));
        let Some(last) = p.last.get_mut(i) else {
            return false;
        };
        let kind = if index.is_none() {
            p.paths[i] = ep;
            p.flags[i] = 0;
            p.used += 1;
            Some(NEW)
        } else if p.now.wrapping_sub(*last) > RETURN_SECONDS {
            Some(RETURNED)
        } else {
            None
        };
        *last = p.now;
        if identity {
            p.flags[i] &= !(NEEDS_ID | RETRY_ID);
        } else if kind.is_some() {
            p.flags[i] |= NEEDS_ID;
            p.probes |= 1 << ep.port();
        }
        if let Some(kind) = kind {
            p.changed(Notice::Row(i as u8, kind));
            if kind == RETURNED {
                // A peer may have changed while disconnected without generating a line fault.
                let ms = p.now.wrapping_mul(1000);
                self.status_returned(ep);
                for slot in 0..SLOTS {
                    if self.store.keys[slot].endpoint() == ep {
                        self.repair_row(slot, ms);
                    }
                }
            }
        }
        true
    }
    pub(super) fn check_presence(&mut self, ms: u32) {
        if let Some(old) = self.state.presence.tick(ms) {
            self.evict_peer(old);
        }
        if self.refill_ready()
            && let Some(p) = self.state.presence.refill_peer()
        {
            if let Some(i) = self.entry(super::Key::identity(p)) {
                self.schedule_identity(i, p);
            } else if let Some(i) = self.state.presence.index(p)
                && let Some(f) = self.state.presence.flags.get_mut(i)
            {
                *f |= NEEDS_ID;
                self.state.presence.probes |= 1 << p.port();
            }
        }
    }

    fn evict_peer(&mut self, old: Endpoint) {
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
            p.row(&mut r, self.routes, usize::from(i));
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
                let mut r = call.ok(&[0, CAPACITY as u8, p.used]);
                r.append(&p.generation.to_le_bytes());
                r.append(&p.now.to_le_bytes());
                for c in [p.untracked, p.evictions, p.evicted_rows] {
                    r.append(&c.to_le_bytes());
                }
                r.append(&[u8::from(p.subscribed)]);
                r
            }
            (service::REQUEST, [1, i]) => {
                let mut r = call.ok(call.body);
                p.row(&mut r, self.routes, usize::from(*i));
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
