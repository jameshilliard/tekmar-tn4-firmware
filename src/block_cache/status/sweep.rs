//! Work only from a recent peer, a confirmed configuration, or an observed I/O channel.
use super::{IO_CHANGE, IO_REPLY, REPORTS};
use crate::block_cache::{Cache, Endpoint, Key, SLOTS, TOMBSTONE};
use crate::tn4::{block, message, snowmelt, tx::Request};

const RETRY_MS: u32 = 60_000;
const STALE_SECONDS: u32 = 300;
const SLOT_MS: u32 = 8;
const REQUEST_SPACING_MS: u32 = 1000;
const THERMOSTAT_NODES: u8 = 24;
const RH_QUERY: u32 = 0x322;
const IO_READ: u32 = 0x1f4;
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

#[derive(Clone, Copy)]
pub(super) struct Walk {
    cursor: u16,
    after: u32,
    block_generation: u32,
    status_generation: u32,
}
impl Walk {
    pub(super) const EMPTY: Self = Self {
        cursor: 0,
        after: 0,
        block_generation: 0,
        status_generation: 0,
    };
}

impl Cache<'_> {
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
        Request::gateway_class_zero(path.port(), RH_QUERY, &body)
    }
    fn snow_request(&self, path: Endpoint, now: u32) -> Option<Request> {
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
        let number = self.supported_byte(path, id)?;
        let dest = number.checked_sub(1)?.checked_mul(8)? | role;
        let address = snowmelt::expected_report_address(dest, keys)?;
        let mut body = heapless::Vec::<u8, 10>::from_slice(&[dest, 0]).ok()?;
        for &key in keys {
            if !self.status.snow.iter().any(|p| {
                p.sample.path == path
                    && p.address == address
                    && p.key == key
                    && !p.sample.suspect
                    && now.wrapping_sub(p.sample.seen) < STALE_SECONDS
            }) {
                body.push(key).ok()?;
            }
        }
        let n = body.len().checked_sub(2)? as u8;
        if n == 0 {
            return None;
        }
        *body.get_mut(1)? = n;
        Request::gateway_class_zero(path.port(), snowmelt::REQUEST, &body)
    }
    fn status_request(&self, port: usize, i: usize, now: u32) -> Option<Request> {
        if let Some(&key) = self.store.keys.get(i) {
            let path = key.endpoint();
            if key.route <= TOMBSTONE
                || key.block != [block::DEVICE_INFO, 0]
                || usize::from(path.port()) != port
                || !self.state.presence.recently_heard(path)
                || !self.store.trusted(i)
            {
                return None;
            }
            let [a, b, c, j, k, _] = self.identity(path)?;
            if (u32::from_le_bytes([a, b, c, 0]), u16::from_le_bytes([j, k])) == snowmelt::MODEL_654
            {
                return self.snow_request(path, now);
            }
            if self.supported_byte(path, HUMIDITY_SENSOR_ENABLE) == Some(1)
                && !self
                    .status
                    .reports
                    .iter()
                    .any(|r| r.sample.path == path && u32::from(r.id) == message::RH_REPORT)
            {
                return Self::humidity_request(path);
            }
            return None;
        }
        let r = *self.status.reports.get(i.checked_sub(SLOTS)?)?;
        let path = r.sample.path;
        if path == super::VACANT
            || usize::from(path.port()) != port
            || !self.state.presence.recently_heard(path)
            || (!r.sample.suspect && now.wrapping_sub(r.sample.seen) < STALE_SECONDS)
        {
            return None;
        }
        match u32::from(r.id) {
            IO_REPLY | IO_CHANGE => {
                Request::gateway_class_zero(path.port(), IO_READ, self.status.payload(r)?.get(..3)?)
            }
            message::RH_REPORT => Self::humidity_request(path),
            _ => None,
        }
    }
    /// Advance one candidate, never a directory scan, between pin-service rounds.
    pub fn next_status_probe(&mut self, port: usize, ms: u32) -> Option<Request> {
        let w = self.status.walks.get_mut(port)?;
        if (ms.wrapping_sub(w.after) as i32) < 0 {
            return None;
        }
        let slot = w.cursor;
        w.cursor += 1;
        if usize::from(w.cursor) == SLOTS + REPORTS {
            w.cursor = 0;
            w.after = ms.wrapping_add(RETRY_MS);
        } else {
            w.after = ms.wrapping_add(SLOT_MS);
        }
        let req = self.status_request(port, usize::from(slot), self.state.presence.seconds())?;
        let w = self.status.walks.get_mut(port)?;
        w.after = ms.wrapping_add(REQUEST_SPACING_MS);
        w.block_generation = self.state.generation as u32;
        w.status_generation = self.status.generation as u32;
        Some(req)
    }
    pub fn status_probe_current(&self, port: usize) -> bool {
        self.status.walks.get(port).is_some_and(|w| {
            w.block_generation == self.state.generation as u32
                && w.status_generation == self.status.generation as u32
        })
    }
    pub fn status_probe_sent(&mut self) {
        self.status.probes = self.status.probes.saturating_add(1);
    }
}
