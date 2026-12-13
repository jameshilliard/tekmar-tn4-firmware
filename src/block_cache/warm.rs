//! Read-only acquisition and repair. Never allocate a list of missing rows.
use super::{Cache, Endpoint, Key, SLOTS};
use crate::inventory::BACKGROUND_REPLY_WINDOW_MS;
use crate::normal_read::{ALL_NODES, Query};
use crate::tn4::tx::{Outcome, Request};
#[path = "catalog.rs"]
mod catalog;

// Spread even successful reads on the slow field bus; examine at most one slot
// or candidate per work slice so a full table cannot stall capture servicing.
const READ_SPACING_MS: u32 = 250;
// Leave the line to peers for their immediate follow-up or reply burst.
const PEER_FIRST_MS: u32 = 250;
const WALK_SLICE_MS: u32 = 2;
const MAX_LINK_RETRIES: u8 = 2;
pub(super) const REPAIR_DELAYS_MS: [u32; 5] = [60_000, 120_000, 240_000, 480_000, 900_000];
const DIRECT: u16 = 1 << 8;
const ZERO: u16 = 1 << 9;

fn survey_mask(direct: u8, loops: &[u8]) -> u8 {
    let mut mask = 0;
    for (i, &subnet) in loops.iter().take(8).enumerate() {
        if subnet != 0 && subnet != direct {
            mask |= 1 << i;
        }
    }
    mask
}

/// One deferred pass per line, not one timer per missing block. Repeated faults
/// do not postpone it. The cursor visits one slot per background work slice.
#[derive(Clone, Copy, Default)]
struct Repair {
    since: Option<u32>,
    step: u8,
    slots: u16,
    surveys: u16,
}

impl Repair {
    fn needed(&mut self, ms: u32) {
        self.since.get_or_insert(ms);
    }
    fn due(&self, ms: u32) -> bool {
        let delay = REPAIR_DELAYS_MS[usize::from(self.step).min(REPAIR_DELAYS_MS.len() - 1)];
        self.since.is_some_and(|t| ms.wrapping_sub(t) >= delay)
    }
}

#[derive(Clone, Copy)]
enum Rule {
    One,
    Pair,
    Four,
    Sixteen,
    Pump,
    PairPump,
    Loop,
    Available(u8),
}

impl Rule {
    fn selector(self, cache: &Cache, path: Endpoint, n: u8) -> Option<u8> {
        let mask = match self {
            Self::One => return (n == 0).then_some(0),
            Self::Pair => return (n < 2).then_some(n),
            Self::Four => return (n < 4).then_some(n),
            Self::Sixteen => return (n < 16).then_some(n),
            Self::Pump => return [0, 129].get(usize::from(n)).copied(),
            Self::PairPump => return [0, 1, 129].get(usize::from(n)).copied(),
            Self::Loop => cache.routes.loop_mask(path),
            Self::Available(parent) => {
                let key = Key {
                    block: [parent, 0],
                    ..Key::identity(path)
                };
                cache
                    .entry(key)
                    .and_then(|i| cache.store.value(i))
                    .and_then(|(mask, bytes, _)| (mask & 1 != 0).then(|| bytes.first()).flatten())
                    .copied()
                    .unwrap_or(1)
            }
        };
        // n is the ordinal among set bits, not the wire selector.
        (0..8).filter(|i| mask & (1 << i) != 0).nth(usize::from(n))
    }
}

fn profile(mask: u8, bytes: &[u8]) -> Option<u8> {
    let id = bytes.first_chunk::<5>()?;
    if mask & 0x1f != 0x1f || id[3..5] == [0, 0] {
        return None;
    }
    catalog::IDENTITIES
        .iter()
        .find_map(|&[a, b, c, j, k, plan]| {
            (id[..3] == [a, b, c] && ([j, k] == [0; 2] || id[3..5] == [j, k])).then_some(plan)
        })
}

#[derive(Clone, Copy)]
pub(super) struct Walk {
    slot: u16,
    left: u16,
    plan: Option<u8>,
    item: u8,
    ordinal: u8,
    master: Option<u8>,
    fallback: Option<u8>,
    loops: u8,
    zero_seen: bool,
    zero_pending: bool,
    pending: Option<Key>, // node zero denotes an identity bitmap request
    sent: bool,
    retries: u8,
    last: u32,
    pub(super) peer_at: u32,
    pub(super) heard_peer: bool,
    delay: u16,
    repair: Repair,
    verifying: bool,
    survey_answered: bool,
}

impl Walk {
    pub(super) const EMPTY: Self = Self {
        slot: 0,
        left: 0,
        plan: None,
        item: 0,
        ordinal: 0,
        master: None,
        fallback: None,
        loops: 0,
        zero_seen: false,
        zero_pending: false,
        pending: None,
        sent: false,
        retries: 0,
        last: 0,
        peer_at: 0,
        heard_peer: false,
        delay: 0,
        repair: Repair {
            since: None,
            step: 0,
            slots: 0,
            surveys: 0,
        },
        verifying: false,
        survey_answered: false,
    };
    pub(super) fn seen_zero(&mut self) {
        if !self.zero_seen {
            self.discover(0);
        }
    }
    pub(super) fn discover(&mut self, subnet: u8) {
        if subnet == 0 {
            self.zero_seen = true;
            self.zero_pending = true;
        } else {
            self.master = Some(subnet);
        }
    }
    pub(super) fn fallback(&mut self, subnet: u8) {
        if self.fallback.is_none() && subnet != 0 {
            self.fallback = Some(subnet);
            self.discover(subnet);
        }
    }
    pub(super) fn survey_loops(&mut self, direct: u8, loops: &[u8]) {
        self.loops = survey_mask(direct, loops);
        // A replacement map has its own survey; old loop indices are not addresses.
        self.repair.surveys &= DIRECT | ZERO;
    }
    pub(super) fn invalidate(&mut self) {
        if self.pending.is_some() {
            self.repair.needed(self.last);
        }
        self.plan = None;
        self.item = 0;
        self.ordinal = 0;
        self.pending = None;
        self.sent = false;
        self.retries = 0;
    }
    fn next_slot(&mut self) {
        self.invalidate();
        self.slot = (self.slot + 1) % SLOTS as u16;
        self.left = self.left.saturating_sub(1);
    }
    fn pause(&mut self, ms: u32, delay: u32) {
        self.last = ms;
        self.delay = delay as u16;
    }
    pub(super) fn observed(&mut self, key: Key, ms: u32) {
        if self.pending == Some(key) {
            self.pending = None;
            self.retries = 0;
            if self.sent {
                self.sent = false;
                self.pause(ms, READ_SPACING_MS);
            }
        }
    }
    pub(super) fn identity_reply(&mut self, subnet: u8) {
        if self
            .pending
            .is_some_and(|k| k.node() == 0 && k.subnet == subnet)
        {
            self.survey_answered = true;
        }
    }
}

impl Cache<'_> {
    pub(super) fn repair_row(&mut self, slot: usize, ms: u32) {
        let key = self.store.key(slot);
        if key.route <= super::TOMBSTONE {
            return;
        };
        self.invalidate_probe(key.endpoint());
        self.store.trust(slot, false);
        if key.node() != 0 {
            self.repair_missing(key, ms);
        }
    }

    pub(super) fn repair_missing(&mut self, key: Key, ms: u32) {
        if let Some(w) = self.state.walks.get_mut(usize::from(key.port())) {
            w.repair.needed(ms);
        }
    }

    pub(super) fn repair_line(&mut self, port: usize, ms: u32) {
        if let Some(w) = self.state.walks.get_mut(port) {
            if !w.zero_seen
                && w.fallback.is_none()
                && self.routes.direct(port).is_none()
                && self.state.clean_ports & (1 << port) == 0
            {
                return;
            }
            w.repair.needed(ms);
            if w.zero_seen {
                w.repair.surveys |= ZERO;
            }
            if self.routes.direct(port).or(w.fallback).is_some() {
                w.repair.surveys |= DIRECT;
            }
            if let Some(loops) = self.routes.loops(port) {
                w.repair.surveys |=
                    u16::from(survey_mask(self.routes.direct(port).unwrap_or(0), loops));
            }
        }
    }
    pub(super) fn newly_available(&self, key: Key, mask: u8, body: &[u8]) -> bool {
        // Only reconsider a completed or bypassed dependency. An on-time answer
        // to our own parent read will be used later in this same pass.
        if !matches!(key.block, [0x35 | 0x50 | 0x5b | 0x97, 0])
            || mask & 1 == 0
            || self
                .state
                .walks
                .get(usize::from(key.port()))
                .is_some_and(|w| w.pending == Some(key))
        {
            return false;
        }
        let previous = self
            .entry(key)
            .and_then(|i| self.store.value(i))
            .and_then(|(m, b, _)| (m & 1 != 0).then(|| b.first()).flatten())
            .copied()
            .unwrap_or(1); // With no availability value only selector zero was probed.
        body.first().is_some_and(|bits| bits & !previous != 0)
    }

    pub(super) fn schedule_identity(&mut self, i: usize, path: Endpoint) {
        self.store.walk_flag(i, true);
        if let Some(w) = self.state.walks.get_mut(usize::from(path.port())) {
            w.left = SLOTS as u16;
            if usize::from(w.slot) == i {
                w.invalidate();
            }
        }
    }

    pub fn warm_due(&self, port: usize, ms: u32) -> bool {
        if self.stage_replies_pending(port, ms) {
            return false;
        }
        self.state.walks.get(port).is_some_and(|w| {
            (w.left != 0
                || w.master.is_some()
                || w.zero_pending
                || w.loops != 0
                || self.state.presence.probe_due(port)
                || w.repair.slots != 0
                || w.repair.due(ms)
                || w.pending.is_some())
                && ms.wrapping_sub(w.last) >= u32::from(w.delay)
                && ms.wrapping_sub(w.peer_at) >= PEER_FIRST_MS
        })
    }

    pub fn warm_quiet(&self, port: usize, ms: u32) -> bool {
        self.state
            .walks
            .get(port)
            .is_some_and(|w| ms.wrapping_sub(w.peer_at) >= PEER_FIRST_MS)
    }

    pub fn warm_current(&self, port: usize) -> bool {
        self.state
            .walks
            .get(port)
            .is_some_and(|w| w.pending.is_some() && !w.sent)
    }

    pub(super) fn background_reply_pending(&self, port: usize, ms: u32) -> bool {
        self.state
            .walks
            .get(port)
            .is_some_and(|w| w.sent && ms.wrapping_sub(w.last) < u32::from(w.delay))
    }

    #[inline(never)]
    pub fn next_warm(&mut self, port: usize, ms: u32) -> Option<Request> {
        let mut w = *self.state.walks.get(port)?;
        if w.sent {
            w.sent = false;
            if let Some(k) = w.pending.take()
                && (k.node() != 0 || !w.survey_answered)
            {
                w.repair.needed(ms);
                if k.node() == 0 {
                    if k.subnet == 0 {
                        w.repair.surveys |= ZERO;
                    } else if Some(k.subnet) == self.routes.direct(port).or(w.fallback) {
                        w.repair.surveys |= DIRECT;
                    } else if let Some(i) =
                        self.routes.loops(port)?.iter().position(|&s| s == k.subnet)
                    {
                        w.repair.surveys |= 1 << i;
                    }
                }
            }
        }
        if w.left == 0 && w.pending.is_none() && w.repair.due(ms) {
            w.repair.since = None;
            w.repair.step = w
                .repair
                .step
                .saturating_add(1)
                .min((REPAIR_DELAYS_MS.len() - 1) as u8);
            w.repair.slots = SLOTS as u16;
            w.left = SLOTS as u16;
            let surveys = core::mem::take(&mut w.repair.surveys);
            w.zero_pending |= surveys & ZERO != 0;
            if surveys & DIRECT != 0 {
                w.master = w.master.or(self.routes.direct(port)).or(w.fallback);
            }
            w.loops |= surveys as u8;
            self.state
                .presence
                .retry_probes(self.store.pool_mut(), port as u8);
        }
        w.pause(ms, WALK_SLICE_MS);
        if w.pending.is_none() {
            w.verifying = false;
            w.survey_answered = false;
            w.pending = self.choose(port as u8, &mut w);
            if w.left == 0 && w.pending.is_none() && w.repair.since.is_none() {
                w.repair.step = 0;
            }
        }
        *self.state.walks.get_mut(port)? = w;
        let key = w.pending?;
        let nodes = key.node().checked_sub(1).map_or(ALL_NODES, |n| 1 << n);
        Query::new(key.subnet, nodes, key.block, u8::MAX, key.instance)?
            .background_frame(port as u8)
    }

    fn choose(&mut self, port: u8, w: &mut Walk) -> Option<Key> {
        if let Some(subnet) = w.master.or(w.zero_pending.then_some(0)).or_else(|| {
            self.routes
                .loops(usize::from(port))?
                .get(w.loops.trailing_zeros() as usize)
                .copied()
        }) {
            return Some(Key::identity(Endpoint::at(port, subnet, 0)));
        }
        if let Some(path) = self.state.presence.next_probe(self.store.pool_mut(), port) {
            return Some(Key::identity(path));
        }
        if w.repair.slots != 0 {
            let Some(i) = self.store.next(SLOTS - usize::from(w.repair.slots)) else {
                w.repair.slots = 0;
                return None;
            };
            w.repair.slots = (SLOTS - i - 1) as u16;
            let key = self.store.key(i);
            if key.route > super::TOMBSTONE && key.port() == port && key.node() != 0 {
                if key == Key::identity(key.endpoint()) {
                    self.store.walk_flag(i, true);
                }
                if !self.store.trusted(i) {
                    w.verifying = true;
                    return Some(key);
                }
            }
            return None;
        }
        if w.left == 0 {
            return None;
        }
        let start = usize::from(w.slot);
        let i = self.store.next(start).unwrap_or(SLOTS);
        if start != i {
            w.invalidate();
            w.left = w.left.saturating_sub((i - start) as u16);
            w.slot = (i % SLOTS) as u16;
            if w.left == 0 || i == SLOTS {
                return None;
            }
        }
        let key = self.store.key(i);
        if !self.store.needs_walk(i) || key.port() != port {
            w.next_slot();
            return None;
        }
        let path = key.endpoint();
        let plan = w.plan.or_else(|| {
            let (mask, data, _) = self.store.value(i)?;
            profile(mask, data)
        });
        w.plan = plan;
        let Some(&(block, rule)) = plan
            .and_then(|p| catalog::PLANS.get(usize::from(p)))
            .and_then(|plan| plan.get(usize::from(w.item)))
        else {
            self.store.walk_flag(i, false);
            w.next_slot();
            return None;
        };
        let Some(instance) = rule.selector(self, path, w.ordinal) else {
            w.item += 1;
            w.ordinal = 0;
            return None;
        };
        let candidate = Key {
            block: [block, 0],
            instance,
            ..key
        };
        if self.entry(candidate).is_some() {
            w.ordinal += 1;
            return None;
        }
        Some(candidate)
    }

    pub fn warm_finished(&mut self, port: usize, ms: u32, outcome: Option<Outcome>) {
        if let Some(w) = self.state.walks.get_mut(port)
            && let Some(key) = w.pending
        {
            // NoAck still means a complete request. A truncated frame (or an
            // unavailable driver) did not ask the peer for anything.
            if !matches!(outcome, Some(Outcome::Ack | Outcome::NoAck))
                && w.retries < MAX_LINK_RETRIES
            {
                w.retries += 1;
                w.pause(ms, BACKGROUND_REPLY_WINDOW_MS * u32::from(w.retries));
                return;
            }
            w.retries = 0;
            if key == Key::identity(key.endpoint())
                && self.state.presence.completed(
                    key.endpoint(),
                    ms,
                    matches!(outcome, Some(Outcome::Ack | Outcome::NoAck)),
                )
            {
                w.pending = None;
                w.pause(ms, BACKGROUND_REPLY_WINDOW_MS);
                return;
            }
            if key.node() != 0 {
                // A directed identity read is independent of the catalog cursor.
                if !w.verifying && key != Key::identity(key.endpoint()) {
                    w.ordinal += 1;
                }
            } else if key.subnet == 0 {
                w.zero_pending = false;
            } else if w.master == Some(key.subnet) {
                w.master = None;
            } else if let Some(loops) = self.routes.loops(port) {
                for (i, &subnet) in loops.iter().enumerate() {
                    if subnet == key.subnet {
                        w.loops &= !(1 << i);
                    }
                }
            }
            w.sent = true;
            w.pause(ms, BACKGROUND_REPLY_WINDOW_MS);
        }
    }
}
