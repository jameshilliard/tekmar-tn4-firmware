//! Normal-mode directory of actual peer RX, separate from block values and TX counters.
use super::{Cache, Endpoint, Key, Routes, SLOTS, TOMBSTONE};
use crate::tn4::{NODE_MASK, PORT_COUNT};
use crate::trpc::{BridgeError, Call, Reply, method, service};

const CAPACITY: usize = PORT_COUNT * NODE_MASK as usize;
const _: () = assert!(CAPACITY < u8::MAX as usize);
// A quiet interval is not a declaration that the device has left the network.
const RETURN_SECONDS: u32 = crate::inventory::DEVICE_TTL_SECONDS;
pub(super) const RETENTION_SECONDS: u32 = 24 * 60 * 60;
const NEEDS_ID: u8 = 1;
const HAS_ROWS: u8 = 2;
const HAS_BYTES: u8 = 4;
const REWARM: u8 = 8;
const RETRY_ID: u8 = 16;
const NEW: u8 = 1;
const RETURNED: u8 = 2;
const RESYNC: u8 = 3;

#[derive(Clone, Copy)]
enum Notice {
    None,
    Row(u8, u8),
    Resync,
}

pub(super) struct Directory {
    paths: [Endpoint; CAPACITY],
    last: [u32; CAPACITY],
    flags: [u8; CAPACITY],
    used: u8,
    probes: u8,
    subscribed: bool,
    notice: Notice,
    generation: u64,
    untracked: u64,
    evictions: u64,
    evicted_rows: u64,
    now: u32,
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
    };

    fn index(&self, path: Endpoint) -> Option<usize> {
        self.paths
            .get(..usize::from(self.used))?
            .iter()
            .position(|&p| p == path)
    }
    fn changed(&mut self, notice: Notice) {
        self.generation = self.generation.saturating_add(1);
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
        if let Some(j) = self.index(via) {
            if j >= CAPACITY {
                return;
            }
            if let Some(i) = self.index(home).filter(|&i| i < CAPACITY) {
                if self.now.wrapping_sub(self.last[j]) < self.now.wrapping_sub(self.last[i]) {
                    self.last[i] = self.last[j];
                }
                self.flags[i] |= self.flags[j] & (HAS_ROWS | HAS_BYTES | REWARM);
                self.remove(j);
            } else {
                self.paths[j] = home;
            }
        }
        self.changed(Notice::Resync);
    }
    pub(super) fn reset(&mut self) {
        self.used = 0;
        self.probes = 0;
        self.subscribed = false;
        self.notice = Notice::None;
        self.changed(Notice::Resync);
    }
    fn oldest(&self, except: Endpoint, required: u8) -> Option<usize> {
        (0..usize::from(self.used))
            .filter_map(|i| {
                let age = self.now.wrapping_sub(*self.last.get(i)?);
                (age >= RETENTION_SECONDS
                    && *self.paths.get(i)? != except
                    && self.flags.get(i)? & required == required)
                    .then_some((age, i))
            })
            .max()
            .map(|(_, i)| i)
    }
    pub(super) fn probe_due(&self, port: usize) -> bool {
        port < PORT_COUNT && self.probes & (1 << port) != 0
    }
    pub(super) fn next_probe(&mut self, port: u8) -> Option<Endpoint> {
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

    pub(super) fn heard(&mut self, path: Endpoint, identity: bool) {
        if path.node() == 0 {
            return;
        }
        let ep = self.routes.resolve(path);
        let index = self.state.presence.index(ep);
        if index.is_none() && usize::from(self.state.presence.used) == CAPACITY {
            if let Some(i) = self.state.presence.oldest(ep, 0)
                && let Some(&old) = self.state.presence.paths.get(i)
            {
                let before = self.state.used;
                self.forget(old.port(), Some((old.subnet, old.node())));
                self.count_eviction(before - self.state.used);
            } else {
                let p = &mut self.state.presence;
                p.untracked = p.untracked.saturating_add(1);
                return;
            }
        }
        let p = &mut self.state.presence;
        let i = index.unwrap_or(usize::from(p.used));
        let Some(last) = p.last.get_mut(i) else {
            return;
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
                for slot in 0..SLOTS {
                    if self.store.keys[slot].endpoint() == ep {
                        self.repair_row(slot, ms);
                    }
                }
            }
        }
    }
    pub(super) fn has_value(&mut self, key: Key, bytes: bool) {
        if key != Key::identity(key.endpoint())
            && let Some(i) = self.state.presence.index(key.endpoint())
            && let Some(f) = self.state.presence.flags.get_mut(i)
        {
            *f |= HAS_ROWS | if bytes { HAS_BYTES } else { 0 };
        }
    }
    pub(super) fn rewarm_slot(&mut self, key: Key) -> Option<usize> {
        let p = &mut self.state.presence;
        let i = p.index(key.endpoint())?;
        let f = p.flags.get_mut(i)?;
        if *f & REWARM == 0 {
            return None;
        }
        *f &= !REWARM;
        self.entry(key)
    }
    fn count_eviction(&mut self, n: u16) {
        if n != 0 {
            let p = &mut self.state.presence;
            p.evictions = p.evictions.saturating_add(1);
            p.evicted_rows = p.evicted_rows.saturating_add(u64::from(n));
        }
    }
    pub(super) fn reclaim_quiet(&mut self, except: Endpoint, bytes: bool) -> bool {
        while let Some(i) = self
            .state
            .presence
            .oldest(except, if bytes { HAS_BYTES } else { HAS_ROWS })
        {
            let p = &mut self.state.presence;
            let Some(&victim) = p.paths.get(i) else {
                return false;
            };
            let identity = Key::identity(victim);
            if bytes
                && !self.store.keys.iter().enumerate().any(|(slot, k)| {
                    k.endpoint() == victim && *k != identity && self.store.has_payload(slot)
                })
            {
                // Its formerly nonempty values may all have shrunk. Reclaiming
                // empty rows cannot make room in the payload pool.
                p.flags[i] &= !HAS_BYTES;
                continue;
            }
            p.flags[i] &= !(HAS_ROWS | HAS_BYTES);
            p.flags[i] |= REWARM;
            let mut n = 0;
            for k in self.store.keys.iter_mut() {
                if k.endpoint() == victim && *k != identity {
                    k.route = TOMBSTONE;
                    n += 1;
                }
            }
            if n != 0 {
                if let Some(slot) = self.entry(identity) {
                    self.store.walk_flag(slot, false);
                }
                self.retired(n);
                self.count_eviction(n);
                return true;
            }
        }
        false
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
