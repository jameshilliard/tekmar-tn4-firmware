//! One candidate per idle work slice. Verification reads are independent of recent broadcasts.
use super::{
    CAPACITY, Page, VACANT,
    reports::{IO_CHANGE, IO_DISCOVERY, IO_REPLY},
};
use crate::block_cache::{Cache, Endpoint, Key, SLOTS, TOMBSTONE, warm::REPAIR_DELAYS_MS};
use crate::inventory::DEVICE_TTL_SECONDS;
use crate::normal_read::Query;
use crate::tn4::{
    block, message, snowmelt,
    status::{ACCESS_QUERY, StatusService},
    tx::Request,
};

const VERIFY_MS: u32 = 300_000;
// Give the two initial 30-second master-discovery windows priority; peer
// reports are cached immediately, including those heard during discovery.
const STARTUP_MS: u32 = 60_000;
const SLOT_MS: u32 = 8;
// Bound work between bus service opportunities. Most identity slots are
// other blocks, and a busy bus may only offer a few quiet slices a second.
const IDENTITY_SLICE: usize = 16;
const SNOW_STARTUP_MS: u32 = 40_000;
const REQUEST_SPACING_MS: u32 = 2_000;
// A single selection can elicit a whole line of staggered, multi-stage reports.
const STAGE_REPLY_MS: u32 = 15_000;
const BLOCK_SPACING_MS: u32 = 12_000;
const BLOCK_START_MS: u32 = 180_000;
const THERMOSTAT_NODES: u8 = 24;
const IO_RELAY: u8 = 1;
const W1_CHANNEL: u8 = 0;
const ROOM_SENSOR: u8 = 1;
const SENSOR_ROLE_AND_VALUE: u8 = 0b111;
const FIRST_RELAY: u8 = 1;
const HUMIDITY_SENSOR_ENABLE: u8 = 0xa8;
const ZONE_ID: u8 = 0xc0;
const SENSOR_ID: u8 = 0xc1;
const APPLICATION: u8 = 0xd0;
const SENSOR_ONLY: u8 = 4;
const SENSOR_ROLE: u8 = 2;
const ZONE_ROLE: u8 = 1;
const WATER: u8 = 0x19;
const STATE: u8 = 0x1b;
const SLAB: u8 = 0x22;
const TARGET: u8 = 0x23;
const BOILER: u8 = 0x27;
const MIX: u8 = 0x28;
const PWM: u8 = 0x29;
const PUMP: u8 = 0x2a;
const SUPPLY: u8 = 0x2d;
const SUPPLY_TARGET: u8 = 0x2e;
const SNOW_BATCH: usize = 8;
const LINE: [StatusService; 6] = [
    StatusService::ZoneSync,
    StatusService::Wwsd,
    StatusService::Clock,
    StatusService::Outdoor,
    StatusService::Access,
    StatusService::Master,
];
const STAGE_START: usize = LINE.len();
const DEVICE_START: usize = STAGE_START + SLOTS;
const OBSERVED_START: usize = DEVICE_START + 2 * SLOTS;
const END: usize = OBSERVED_START + CAPACITY;

#[derive(Clone, Copy, PartialEq)]
enum Reading {
    Air([u8; 2]),
    Relay(bool),
}

impl Reading {
    fn parse(path: Endpoint, id: u32, data: &[u8]) -> Option<Self> {
        if let (message::AIR_GROUP_MEMBER_STATUS, [_, _, _, lo, hi, ..]) = (id, data) {
            return Some(Self::Air([*lo, *hi]));
        }
        let [subnet, node, W1_CHANNEL, rest @ ..] = data else {
            return None;
        };
        if *subnet != path.subnet || *node != path.node() {
            return None;
        }
        let value = match id {
            IO_REPLY | IO_CHANGE => rest,
            IO_DISCOVERY => rest.get(super::IO_LABEL_END - super::IO_ADDRESS..)?,
            _ => return None,
        };
        match value {
            [IO_RELAY, active @ 0..=1, 0, ..] => Some(Self::Relay(*active != 0)),
            _ => None,
        }
    }

    fn block(self) -> u8 {
        match self {
            Self::Air(_) => block::ONBOARD_SENSOR,
            Self::Relay(_) => block::RELAY_STATUS,
        }
    }

    fn differs(self, mask: u8, data: &[u8]) -> bool {
        match (self, data) {
            (Self::Air(word), [ROOM_SENSOR, lo, hi, ..]) => {
                mask & SENSOR_ROLE_AND_VALUE == SENSOR_ROLE_AND_VALUE && word != [*lo, *hi]
            }
            (Self::Relay(on), [level @ 0..=100, ..]) => {
                mask & FIRST_RELAY != 0 && on != (*level != 0)
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockPace {
    Startup,
    Scanning,
    Spaced,
}

#[derive(Clone, Copy)]
enum Pending {
    Idle,
    Read(Endpoint),
    Repair(Endpoint),
    IoRepair(Endpoint),
    Refill(Endpoint),
}

impl Pending {
    fn owner(self) -> Option<Endpoint> {
        match self {
            Self::Idle => None,
            Self::Read(p) | Self::Repair(p) | Self::IoRepair(p) | Self::Refill(p) => Some(p),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Walk {
    cursor: u16,
    block_cursor: u16,
    last: u32,
    delay: u32,
    block_last: u32,
    block_pace: BlockPace,
    queued: Pending,
    repair: u16,
    resume_wait: bool,
    wait_start: u32,
    displaced: Option<Key>,
    refill_sent: u32,
    refill_step: u8,
    init_at: u32,
    initializing: Endpoint,
    postponed: u16,
    snow_only: bool,
    stage_candidate: u16,
}
impl Walk {
    pub(super) const EMPTY: Self = Self {
        cursor: 0,
        block_cursor: 0,
        last: 0,
        delay: 0,
        block_last: 0,
        block_pace: BlockPace::Startup,
        queued: Pending::Idle,
        repair: 0,
        resume_wait: false,
        wait_start: 0,
        displaced: None,
        refill_sent: 0,
        refill_step: 0,
        init_at: 0,
        initializing: VACANT,
        postponed: 0,
        snow_only: false,
        stage_candidate: 0,
    };

    fn cancel(&mut self) {
        if matches!(self.queued, Pending::IoRepair(_) | Pending::Repair(_)) {
            // Requalify the sample, not a possibly obsolete request body.
            self.repair = self.repair.saturating_add(1);
        }
        self.queued = Pending::Idle;
    }

    fn refill_due(&self, ms: u32) -> bool {
        let Some(step) = self.refill_step.checked_sub(1) else {
            return true;
        };
        REPAIR_DELAYS_MS
            .get(usize::from(step))
            .is_some_and(|&delay| ms.wrapping_sub(self.refill_sent) >= delay)
    }
}

impl Cache<'_> {
    pub(in crate::block_cache) fn network_init(&mut self, path: Endpoint, ms: u32) {
        let port = usize::from(path.port());
        let Some(w) = self.status.walks.get(port) else {
            return;
        };
        // One startup timer per line. A different peer must not steal an
        // outstanding retry or shorten a known controller's settling time.
        if w.initializing != VACANT
            && w.initializing != path
            && (w.postponed != 0
                || w.snow_only
                || (ms.wrapping_sub(w.init_at) < SNOW_STARTUP_MS
                    && self.product_and_j(w.initializing) == Some(snowmelt::MODEL_654)))
        {
            return;
        }
        let Some(w) = self.status.walks.get_mut(port) else {
            return;
        };
        w.init_at = ms;
        w.initializing = path;
        // A read still queued at the arbitration boundary must requalify.
        w.cancel();
    }

    fn supported_byte(&self, path: Endpoint, block: u8) -> Option<u8> {
        let key = Key {
            block: [block, 0],
            ..Key::identity(path)
        };
        let (mask, data, trusted) = self.store.value(self.entry(key)?)?;
        (trusted && mask & 1 != 0)
            .then(|| data.first().copied())
            .flatten()
    }
    fn humidity_request(path: Endpoint) -> Option<Request> {
        let node = path.node();
        if !(1..=THERMOSTAT_NODES).contains(&node) {
            return None;
        }
        let mut body = [0; 9];
        body[0] = path.subnet;
        body[1..5].copy_from_slice(&(1u32 << (THERMOSTAT_NODES - node)).to_le_bytes());
        body[5..].copy_from_slice(&(1u32 << node).to_le_bytes());
        Request::gateway_class_zero(path.port(), StatusService::Humidity as u32, &body)
    }
    fn live_identity(&self, port: usize, slot: usize) -> Option<Endpoint> {
        let key = self.store.key(slot);
        let p = key.endpoint();
        (key.route > TOMBSTONE
            && key == Key::identity(p)
            && self.store.trusted(slot)
            && usize::from(p.port()) == port
            && p.node() != 0
            && self.state.presence.recently_heard(self.store.pool(), p))
        .then_some(p)
    }
    fn product_and_j(&self, path: Endpoint) -> Option<(u32, u16)> {
        let [a, b, c, j, k, _] = self.identity(path)?;
        Some((u32::from_le_bytes([a, b, c, 0]), u16::from_le_bytes([j, k])))
    }
    fn known_thermostat(&self, path: Endpoint) -> bool {
        matches!(
            self.product_and_j(path),
            Some((107201, 1234) | (105102, 1222 | 1336))
        )
    }

    /// A changed reading can precede the corresponding addressed block.
    /// Recheck that block through the normal paced repair path, never edit it.
    pub(super) fn check_reading(
        &mut self,
        path: Endpoint,
        id: u32,
        data: &[u8],
        old: Option<usize>,
    ) {
        if path.node() == 0
            || !matches!(
                id,
                message::AIR_GROUP_MEMBER_STATUS | IO_CHANGE | IO_REPLY | IO_DISCOVERY
            )
            || !self.known_thermostat(path)
        {
            return;
        }
        let Some(reading) = Reading::parse(path, id, data) else {
            return;
        };
        if old.and_then(|i| self.sample(i)).is_some_and(|s| {
            !s.suspect()
                && self
                    .payload(s)
                    .and_then(|d| Reading::parse(path, s.id(), d))
                    == Some(reading)
        }) {
            return;
        }
        let key = Key {
            block: [reading.block(), 0],
            ..Key::identity(path)
        };
        if let Some(i) = self.entry(key)
            && let Some((mask, bytes, true)) = self.store.value(i)
            && reading.differs(mask, bytes)
        {
            self.repair_row(i, self.state.presence.seconds().wrapping_mul(1000));
        }
    }

    fn stage_refresh(&self, port: usize, slot: usize) -> Option<Request> {
        let p = self.live_identity(port, slot)?;
        if p.node() > THERMOSTAT_NODES
            || self.routes.direct(port).is_some_and(|s| s != p.subnet)
            || !self.known_thermostat(p)
        {
            return None;
        }
        // Only the observed refresh form: subnet, stage and level all zero.
        // Select one actual thermostat, never an all-nodes mask or an override.
        let [a, b, c, _] = (1u32 << (p.node() - 1)).to_le_bytes();
        Request::gateway_class_zero(
            p.port(),
            message::STAGE_HEAT_DEMAND_REQUEST,
            &[0, 0, a, b, c],
        )
    }
    fn snow_profile(&self, path: Endpoint) -> Option<(u8, &'static [u8])> {
        if self.product_and_j(path)? != snowmelt::MODEL_654
            || !self.store.trusted(self.entry(Key::identity(path))?)
        {
            return None;
        }
        let app = self.supported_byte(path, APPLICATION)?;
        let keys: &[u8] = match app {
            0 => &[WATER, SLAB, STATE, TARGET, SUPPLY, PUMP, PWM],
            1 => &[
                WATER,
                SLAB,
                STATE,
                TARGET,
                SUPPLY,
                PUMP,
                SUPPLY_TARGET,
                BOILER,
            ],
            2 => &[WATER, SLAB, STATE, TARGET, SUPPLY, PUMP, SUPPLY_TARGET, MIX],
            3 => &[WATER, SLAB, STATE, TARGET, PWM],
            SENSOR_ONLY | 5 | 6 => &[WATER, SLAB],
            _ => return None,
        };
        let (id, role) = if app == SENSOR_ONLY {
            (SENSOR_ID, SENSOR_ROLE)
        } else {
            (ZONE_ID, ZONE_ROLE)
        };
        let dest = self
            .supported_byte(path, id)?
            .checked_sub(1)?
            .checked_mul(8)?
            | role;
        Some((snowmelt::expected_report_address(dest, keys)?, keys))
    }
    fn snow_probe(port: u8, address: u8, keys: &[u8]) -> Option<Request> {
        let dest = address.checked_sub(8)?;
        if keys.is_empty() || snowmelt::expected_report_address(dest, keys) != Some(address) {
            return None;
        }
        let mut args =
            heapless::Vec::<u8, { SNOW_BATCH + 2 }>::from_slice(&[dest, keys.len() as u8]).ok()?;
        args.extend_from_slice(keys).ok()?;
        Request::gateway_class_zero(port, StatusService::Snowmelt as u32, &args)
    }
    // Measured keys outside the model table are also readable by their observed
    // role/number. Elect the first slot of each bounded batch, not a query per key.
    fn observed_snow(
        &self,
        i: usize,
        path: Endpoint,
        address: u8,
        repair: bool,
    ) -> Option<Request> {
        let profile = (!repair)
            .then(|| self.snow_profile(path))
            .flatten()
            .filter(|(a, _)| *a == address)
            .map_or(&[][..], |p| p.1);
        let mut ordinal = 0;
        let mut keys = heapless::Vec::<u8, SNOW_BATCH>::new();
        for (j, s) in self.samples() {
            if s.id() != snowmelt::REPORT || self.path(s) != path || (repair && !s.suspect()) {
                continue;
            }
            let Some([a, 1, k, _, _]) = self.snow(s) else {
                continue;
            };
            if a != address || !super::measured_key(k) || profile.contains(&k) {
                continue;
            }
            if j < i {
                ordinal += 1;
                continue;
            }
            if keys.is_empty() && (i != j || ordinal % SNOW_BATCH != 0) {
                return None;
            }
            if keys.push(k).is_err() {
                break;
            }
        }
        Self::snow_probe(path.port(), address, &keys)
    }
    fn snow_ready(&mut self, path: Endpoint, index: usize, ms: u32) -> bool {
        let Some(w) = self.status.walks.get_mut(usize::from(path.port())) else {
            return false;
        };
        if w.initializing != path {
            return !w.snow_only;
        }
        if ms.wrapping_sub(w.init_at) >= SNOW_STARTUP_MS {
            return true;
        }
        if w.postponed == 0 && !w.snow_only {
            w.postponed = index as u16;
        }
        false
    }
    fn status_request(&mut self, port: usize, i: usize, ms: u32) -> Option<Request> {
        let snow_only = self.status.walks.get(port)?.snow_only;
        if let Some(&service) = LINE.get(i) {
            let body: &[u8] = if service == StatusService::Access {
                &[ACCESS_QUERY]
            } else {
                &[]
            };
            return Request::gateway_class_zero(port as u8, service as u32, body);
        }
        if i < DEVICE_START {
            return self.stage_refresh(port, i.checked_sub(STAGE_START)?);
        }
        if i < OBSERVED_START {
            let slot = i - DEVICE_START;
            let p = self.live_identity(port, slot / 2)?;
            if slot % 2 == 1 {
                if snow_only {
                    return None;
                }
                return Request::gateway_class_zero(
                    p.port(),
                    StatusService::IoDiscovery as u32,
                    &[p.subnet, p.node()],
                );
            }
            if let Some((address, keys)) = self.snow_profile(p) {
                if !self.snow_ready(p, i, ms) {
                    return None;
                }
                return Self::snow_probe(p.port(), address, keys);
            }
            if !snow_only && self.supported_byte(p, HUMIDITY_SENSOR_ENABLE) == Some(1) {
                return Self::humidity_request(p);
            }
            return None;
        }
        let i = i - OBSERVED_START;
        let s = self.sample(i)?;
        let p = self.path(s);
        if p == VACANT
            || usize::from(p.port()) != port
            || !self.state.presence.recently_heard(self.store.pool(), p)
        {
            return None;
        }
        if let Some([address, _, key, ..]) = self.snow(s) {
            if !super::measured_key(key) || !self.snow_ready(p, i + OBSERVED_START, ms) {
                return None;
            }
            return self.observed_snow(i, p, address, false);
        }
        if snow_only {
            return None;
        }
        let data = self.payload(s)?;
        match s.id() {
            IO_REPLY | IO_CHANGE | IO_DISCOVERY if super::active_channel(s.id(), data) => {
                let channel = data.get(..3)?;
                Request::gateway_class_zero(p.port(), StatusService::IoChannel as u32, channel)
            }
            message::RH_REPORT if self.supported_byte(p, HUMIDITY_SENSOR_ENABLE) != Some(1) => {
                Self::humidity_request(p)
            }
            _ => None,
        }
    }
    fn line_active(&self, port: usize, ms: u32) -> bool {
        self.state
            .walks
            .get(port)
            .is_some_and(|w| w.heard_peer && ms.wrapping_sub(w.peer_at) < DEVICE_TTL_SECONDS * 1000)
            && !self.background_reply_pending(port, ms)
    }
    #[inline(never)]
    pub(in crate::block_cache) fn invalidate_probe(&mut self, path: Endpoint) {
        if let Some(w) = self.status.walks.get_mut(usize::from(path.port()))
            && w.queued.owner() == Some(path)
        {
            w.cancel();
        }
    }

    pub(in crate::block_cache) fn invalidate_line(&mut self, port: u8) {
        for (i, w) in self.status.walks.iter_mut().enumerate() {
            if i == usize::from(port)
                || w.queued
                    .owner()
                    .is_some_and(|p| p != VACANT && self.routes.includes_port(p, port))
            {
                w.cancel();
            }
        }
    }

    // The peer's normal profile repairs its catalog. Also keep a bounded
    // read hint for the last instance, even for an unrecognized model.
    pub(in crate::block_cache) fn remember_displaced(&mut self, key: Key) {
        if key.node() != 0
            && let Some(w) = self.status.walks.get_mut(usize::from(key.port()))
        {
            w.displaced = Some(key);
            w.refill_step = 0;
            if matches!(w.queued, Pending::Refill(_)) {
                w.cancel();
            }
        }
    }

    pub(in crate::block_cache) fn forget_hints(&mut self, port: u8, address: Option<(u8, u8)>) {
        for w in &mut self.status.walks {
            if w.displaced.is_some_and(|k| {
                self.routes.includes_port(k.endpoint(), port)
                    && address.is_none_or(|a| a == (k.subnet, k.node()))
            }) {
                w.displaced = None;
            }
        }
    }

    pub(super) fn prioritize(&mut self, path: Endpoint, slot: usize) {
        if let Some(w) = self.status.walks.get_mut(usize::from(path.port())) {
            // A later invalidation can precede the current cursor.
            w.repair = w.repair.max((CAPACITY - slot) as u16);
            if w.delay == VERIFY_MS {
                w.resume_wait = true;
                w.wait_start = w.last;
                w.delay = REQUEST_SPACING_MS;
            }
        }
    }

    fn probe_owner(&self, i: usize) -> Option<Endpoint> {
        let slot = if i < STAGE_START {
            return Some(VACANT); // line query, not derived from a peer
        } else if i < DEVICE_START {
            i - STAGE_START
        } else if i < OBSERVED_START {
            (i - DEVICE_START) / 2
        } else {
            return Some(self.path(self.sample(i - OBSERVED_START)?));
        };
        Some(self.store.key(slot).endpoint())
    }

    // Spend one slice on suspect values before resuming the ordinary cursor.
    // One discovery per peer also repairs channel names and inactive entries.
    fn repair_status(&mut self, port: usize, i: usize, ms: u32) -> Option<(Request, Pending)> {
        let s = self.sample(i)?;
        let path = self.path(s);
        if !s.suspect()
            || usize::from(path.port()) != port
            || !self.state.presence.recently_heard(self.store.pool(), path)
        {
            return None;
        }
        if super::kind(s.id()) == IO_REPLY && self.entry(Key::identity(path)).is_some() {
            if !self.state.presence.needs_io(self.store.pool(), path) {
                return None;
            }
            let req = Request::gateway_class_zero(
                path.port(),
                StatusService::IoDiscovery as u32,
                &[path.subnet, path.node()],
            )?;
            return Some((req, Pending::IoRepair(path)));
        }
        let req = if s.id() == message::RH_REPORT {
            Self::humidity_request(path)
        } else if let Some([address, _, _, ..]) = self.snow(s) {
            if !self.snow_ready(path, OBSERVED_START + i, ms) {
                return None;
            }
            self.observed_snow(i, path, address, true)
        } else if let Some(service) = LINE.iter().position(|k| k.report() == s.id()) {
            self.status_request(port, service, ms)
        } else {
            self.status_request(port, OBSERVED_START + i, ms)
        }?;
        Some((req, Pending::Repair(path)))
    }
    pub fn next_status_probe(&mut self, port: usize, ms: u32) -> Option<Request> {
        let w = self.status.walks.get_mut(port)?;
        if ms.wrapping_sub(w.last) < if w.delay == 0 { STARTUP_MS } else { w.delay }
            || (w.block_pace == BlockPace::Spaced
                && ms.wrapping_sub(w.block_last) < REQUEST_SPACING_MS)
        {
            return None;
        }
        if w.repair == 0 && w.resume_wait {
            w.resume_wait = false;
            w.last = w.wait_start;
            w.delay = VERIFY_MS;
            return None;
        }
        w.last = ms;
        w.delay = SLOT_MS;
        w.stage_candidate = 0;
        if !self.line_active(port, ms) {
            return None;
        }
        let w = self.status.walks.get_mut(port)?;
        if w.repair != 0 && !w.snow_only {
            let Some(i) = Page::next(&self.status.pages, CAPACITY - usize::from(w.repair)) else {
                w.repair = 0;
                return None;
            };
            w.repair = (CAPACITY - i - 1) as u16;
            let (req, pending) = self.repair_status(port, i, ms)?;
            let w = self.status.walks.get_mut(port)?;
            w.queued = pending;
            w.delay = REQUEST_SPACING_MS;
            return Some(req);
        }
        for _ in 0..IDENTITY_SLICE {
            let mut i = usize::from(self.status.walks.get(port)?.cursor);
            if i >= OBSERVED_START {
                i = OBSERVED_START
                    + Page::next(&self.status.pages, i - OBSERVED_START).unwrap_or(CAPACITY - 1);
            } else if i >= DEVICE_START {
                let from = (i - DEVICE_START) / 2;
                if let Some(slot) = self.store.next(from) {
                    if slot != from {
                        i = DEVICE_START + slot * 2;
                    }
                } else {
                    i = OBSERVED_START - 1;
                }
            } else if i >= STAGE_START {
                i = STAGE_START + self.store.next(i - STAGE_START).unwrap_or(SLOTS - 1);
            }
            let req = self.status_request(port, i, ms);
            let w = self.status.walks.get_mut(port)?;
            w.cursor = i as u16 + 1;
            if usize::from(w.cursor) == END {
                if w.postponed != 0 {
                    // Finish other endpoints before one bounded snow-only catch-up.
                    w.cursor = core::mem::take(&mut w.postponed);
                    w.snow_only = true;
                    w.delay = SNOW_STARTUP_MS
                        .saturating_sub(ms.wrapping_sub(w.init_at))
                        .max(SLOT_MS);
                } else {
                    w.cursor = 0;
                    w.snow_only = false;
                    w.initializing = VACANT;
                    w.delay = VERIFY_MS;
                }
            }
            if let Some(req) = req {
                if (STAGE_START..DEVICE_START).contains(&i) {
                    w.stage_candidate = i as u16;
                    w.cursor = DEVICE_START as u16;
                    w.delay = STAGE_REPLY_MS;
                } else {
                    w.delay = w.delay.max(REQUEST_SPACING_MS);
                }
                let owner = self.probe_owner(i)?;
                self.status.walks.get_mut(port)?.queued = Pending::Read(owner);
                return Some(req);
            }
            // Never walk multiple variable-cost status rows in a slice.
            if i >= OBSERVED_START {
                break;
            }
        }
        None
    }

    pub fn status_probe_cancelled(&mut self, port: usize) {
        let Some(w) = self.status.walks.get_mut(port) else {
            return;
        };
        w.cancel();
        if w.stage_candidate != 0 {
            // Never drove SOF. Give the remaining eligible nodes a turn.
            w.cursor = w.stage_candidate + 1;
            w.stage_candidate = 0;
            w.delay = SLOT_MS;
        }
    }
    pub(in crate::block_cache) fn stage_replies_pending(&self, port: usize, ms: u32) -> bool {
        self.status
            .walks
            .get(port)
            .is_some_and(|w| w.stage_candidate != 0 && ms.wrapping_sub(w.last) < STAGE_REPLY_MS)
    }
    pub fn next_block_verify(&mut self, port: usize, ms: u32) -> Option<Request> {
        if self.stage_replies_pending(port, ms) {
            return None;
        }
        let w = self.status.walks.get_mut(port)?;
        let delay = match w.block_pace {
            BlockPace::Startup => BLOCK_START_MS,
            BlockPace::Scanning => SLOT_MS,
            BlockPace::Spaced => BLOCK_SPACING_MS,
        };
        if ms.wrapping_sub(w.block_last) < delay
            || ms.wrapping_sub(w.last) < REQUEST_SPACING_MS && w.delay == REQUEST_SPACING_MS
        {
            return None;
        }
        w.block_last = ms;
        w.block_pace = BlockPace::Scanning;
        if !self.line_active(port, ms) {
            return None;
        }
        let refill = self.refill_ready();
        let w = self.status.walks.get_mut(port)?;
        let (key, pending) = if refill
            && let Some(k) = w.displaced
            && w.refill_due(ms)
            && self
                .state
                .presence
                .recently_heard(self.store.pool(), k.endpoint())
        {
            if self.entry(k).is_some() {
                self.status.walks.get_mut(port)?.displaced = None;
                return None;
            }
            (k, Pending::Refill(k.endpoint()))
        } else {
            let i = self
                .store
                .next(usize::from(w.block_cursor))
                .unwrap_or(SLOTS - 1);
            w.block_cursor = (i as u16 + 1) % SLOTS as u16;
            let k = self.store.key(i);
            if k.route <= TOMBSTONE
                || usize::from(k.port()) != port
                || k.node() == 0
                || !self.store.trusted(i)
            {
                return None;
            }
            (k, Pending::Read(k.endpoint()))
        };
        if !self
            .state
            .presence
            .recently_heard(self.store.pool(), key.endpoint())
        {
            return None;
        }
        let req = Query::new(
            key.subnet,
            1u32 << (key.node() - 1),
            key.block,
            u8::MAX,
            key.instance,
        )?
        .background_frame(port as u8)?;
        let w = self.status.walks.get_mut(port)?;
        w.block_pace = BlockPace::Spaced;
        w.queued = pending;
        Some(req)
    }
    pub fn status_probe_current(&self, port: usize) -> bool {
        self.status
            .walks
            .get(port)
            .is_some_and(|w| w.queued.owner().is_some())
    }
    pub fn block_verify_sent(&mut self, port: usize, ms: u32) {
        if let Some(w) = self.status.walks.get_mut(port) {
            if matches!(w.queued, Pending::Refill(_)) {
                w.refill_sent = ms;
                w.refill_step = w
                    .refill_step
                    .saturating_add(1)
                    .min(REPAIR_DELAYS_MS.len() as u8);
            }
            w.queued = Pending::Idle;
        }
    }
    pub fn status_probe_sent(&mut self, port: usize, ms: u32) {
        self.status.probes = self.status.probes.saturating_add(1);
        if let Some(w) = self.status.walks.get_mut(port) {
            if let Pending::IoRepair(path) = w.queued {
                self.state.presence.io_sent(self.store.pool_mut(), path);
            }
            w.queued = Pending::Idle;
            if w.stage_candidate != 0 {
                w.last = ms;
            }
        }
    }
}
