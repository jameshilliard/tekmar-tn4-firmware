//! Normal-mode inventory. Bus addresses, not product numbers, identify entries.
use crate::device_pool::DevicePool;
use crate::diagnostics::traffic::Traffic;
use crate::report_cursor::ReportCursor;
use crate::tn4::{self, block, message, snowmelt};
use crate::trpc::{BridgeError, Call, GatewayVersion, Reply, method, service};
mod air;
mod broadcast;
mod codes;
mod groups;
mod identity;
mod line;
mod mode_reads;
mod outdoor;
mod reads;
pub use broadcast::Broadcast;
pub use line::{LineProbe, NormalLine};
pub use reads::{BACKGROUND_REPLY_WINDOW_MS, BlockProbe};
mod settings;
mod telemetry;
use crate::tn4::tx::{Outcome, Request};
use identity::Identity;
use settings::{Operation, Setting};
use telemetry::{Field, Telemetry};

pub(crate) const NODES: usize = 24;
const PORTS: usize = tn4::PORT_COUNT;
pub(crate) const SLOTS: usize = PORTS * NODES;
const NETWORK_ERROR_REPORT_CAPACITY: usize = 128;
use method::{
    DEVICE_INVENTORY as INVENTORY, DEVICE_TYPE as PRODUCT, DEVICE_VERSION as VERSION,
    TAKING_ADDRESS,
};
const ADDRESS_PORT_SCALE: u16 = 1000;
const ADDRESS_BUS_SCALE: u16 = 100;
const WATER_SUBNET_BUS_MASK: u8 = 7;
pub(crate) const DEVICE_TTL_SECONDS: u32 = 150;
const PROBE_RETRY_SECONDS: u8 = 60;
const SETPOINT_SETUP_SECONDS: u16 = 300;
const MODE_REFRESH_SECONDS: u16 = 300;
const SENSOR_SETUP_SECONDS: u16 = 3600;
const STEPPED_FAN_PRODUCTS: core::ops::RangeInclusive<u32> = 99201..=99203;
const MAX_FAN_STEP: u8 = 10;
const BLOCK_REQUEST_PAYLOAD_BYTES: usize = 2 + 1 + size_of::<u32>();
const BLOCK_REQUEST_FRAME_BYTES: usize = tn4::HEADER_BYTES + BLOCK_REQUEST_PAYLOAD_BYTES;
const UNKNOWN: u32 = u32::MAX;
const TARGET_WORD_STARTS: u8 = 0b0101_0101; // First byte of each little-endian target word.

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Device {
    last_seen: u32,
    address: u16,
    incarnation: u16,
    // A thermostat rechecks heating mode; a setpoint controller rechecks its
    // application. The latter never exposes a thermostat mode.
    profile_delay: u16,
    sensor_delay: u16,
    live: Telemetry,
    identity: Identity,
    subnet: u8,
    identity_delay: u8,
    mode_evidence: air::ModeEvidence,
    fan_delay: u8,
    rh_delay: u8,
}

const _: () = assert!(size_of::<Device>() == 64);

impl Device {
    pub(crate) const EMPTY: Self = Self {
        address: 0,
        subnet: 0,
        last_seen: 0,
        identity: Identity::EMPTY,
        incarnation: 0,
        identity_delay: 0,
        profile_delay: 0,
        mode_evidence: air::ModeEvidence::EMPTY,
        sensor_delay: 0,
        fan_delay: 0,
        rh_delay: 0,
        live: Telemetry::EMPTY,
    };
    fn present(&self, now: u32) -> bool {
        self.address != 0 && now.wrapping_sub(self.last_seen) <= DEVICE_TTL_SECONDS
    }
    fn cached_mode(&self, now: u32) -> Option<u8> {
        if self.mode_evidence.confirmed()
            && now.wrapping_sub(self.last_seen) < u32::from(self.profile_delay)
        {
            self.live.mode()
        } else {
            None
        }
    }
    fn invalidate_mode(&mut self) {
        self.mode_evidence.set_confirmed(false);
        self.live.dirty &= !Field::Mode.mask();
    }
}

#[derive(Default)]
struct Port {
    link: NormalLine,
    reads: reads::Reads,
    subnet: Option<u8>,
    pending: u32,
    job: Operation,
    native_mode_edit: Option<(u8, u8)>,
}

impl DevicePool {
    fn mode_target(&self, port: usize, subnet: u8, node: u8, now: u32) -> Option<usize> {
        let index = usize::from(node.checked_sub(1)?);
        let row = self.device(port, index)?;
        (row.present(now) && row.subnet == subnet && row.live.configured(Setting::Mode))
            .then_some(index)
    }
}

pub struct Inventory {
    pub traffic: Traffic,
    air_groups: air::AirGroups,
    groups: groups::Groups,
    broadcasts: broadcast::Broadcasts,
    outdoor: outdoor::Outdoor,
    incarnation: u16,
    ports: [Port; PORTS],
    walk: [u16; SLOTS],
    cursor: usize,
    remaining: usize,
    reporting: bool,
    setbacks: bool,
    network_error: u16,
    error_reports: heapless::Deque<u16, NETWORK_ERROR_REPORT_CAPACITY>,
    mode_reads: mode_reads::ModeReads,
    report_cursor: ReportCursor,
}

impl Default for Inventory {
    fn default() -> Self {
        Self::new()
    }
}

impl Inventory {
    pub const fn new() -> Self {
        Self {
            traffic: Traffic::EMPTY,
            air_groups: air::AirGroups::EMPTY,
            groups: groups::Groups::EMPTY,
            broadcasts: broadcast::Broadcasts::EMPTY,
            outdoor: outdoor::Outdoor::EMPTY,
            incarnation: 0,
            ports: [const {
                Port {
                    link: NormalLine::COLD,
                    reads: reads::Reads::EMPTY,
                    subnet: None,
                    pending: 0,
                    job: Operation::IDLE,
                    native_mode_edit: None,
                }
            }; PORTS],
            walk: [0; SLOTS],
            cursor: 0,
            remaining: 0,
            reporting: false,
            setbacks: false,
            network_error: 0,
            error_reports: heapless::Deque::new(),
            mode_reads: mode_reads::ModeReads::EMPTY,
            report_cursor: ReportCursor::START,
        }
    }
}

fn location(address: u16) -> Option<(usize, usize)> {
    let port = usize::from(address / ADDRESS_PORT_SCALE);
    let node = NODES.checked_sub(usize::from(address % ADDRESS_BUS_SCALE))?;
    (port < PORTS && node < NODES).then_some((port, node))
}

fn node_index(node: u8) -> Option<usize> {
    (node & tn4::NODE_MASK)
        .checked_sub(1)
        .map(usize::from)
        .filter(|&n| n < NODES)
}

fn block_request(block: u8, subnet: u8, node_index: usize) -> [u8; BLOCK_REQUEST_FRAME_BYTES] {
    let mut frame = [0; BLOCK_REQUEST_FRAME_BYTES];
    frame[..tn4::HEADER_BYTES].copy_from_slice(&tn4::gateway_header(
        message::BLOCK_REQUEST,
        BLOCK_REQUEST_PAYLOAD_BYTES,
    ));
    let payload = &mut frame[tn4::HEADER_BYTES..];
    payload[0] = block;
    payload[2] = subnet;
    payload[3..].copy_from_slice(&(1u32 << node_index).to_le_bytes());
    frame
}

fn block_byte(mask: u8, data: &[u8], index: usize) -> Option<u8> {
    let bit = 1u8.checked_shl(index as u32)?;
    if mask & bit == 0 {
        return None;
    }
    let offset = match block::report_layout(mask, data.len())? {
        block::ReportLayout::Positional => index,
        block::ReportLayout::Compact => (mask & (bit - 1)).count_ones() as usize,
    };
    data.get(offset).copied()
}

fn setpoint_configuration(data: &[u8]) -> bool {
    let [id, 0, support, fields @ ..] = data else {
        return false;
    };
    match *id {
        block::SETPOINT_SETUP => block_byte(*support, fields, 0)
            .and_then(|app| Setting::DeviceTarget.block(Some(app)))
            .is_some(),
        block::SETPOINT_TARGETS
        | block::HOT_TUB_TARGETS
        | block::DHW_TARGETS
        | block::FLOOR_TARGETS
        | block::POOL_TARGETS => support & (support >> 1) & TARGET_WORD_STARTS != 0,
        _ => false,
    }
}

pub enum Answer {
    Unhandled,
    Silent,
    Reply(Reply),
}

pub(crate) enum Observation {
    Moved(AddressMove),
    NeedSpace,
}

pub struct AddressMove {
    old: u16,
    new: u16,
}

impl AddressMove {
    pub fn report(self) -> Reply {
        let [a, b] = self.old.to_le_bytes();
        let [c, d] = self.new.to_le_bytes();
        Reply::report(TAKING_ADDRESS, &[a, b, c, d])
    }
}

impl Inventory {
    /// Consume a validated native frame. Never initiate an application write.
    pub(crate) fn observe(&mut self, port: usize, frame: &[u8], now: u32) -> Option<Observation> {
        let (&[a, b, c, d], data) = frame.split_first_chunk::<4>()?;
        let header = u32::from_be_bytes([a, b, c, d]);
        if data.len() != usize::from(d & tn4::PAYLOAD_MASK) {
            return None;
        }
        let message = (header >> tn4::MESSAGE_SHIFT) & tn4::MESSAGE_MASK;
        let subnet = (header >> tn4::SUBNET_SHIFT) as u8;
        let bus = self.ports.get_mut(port)?;
        let pool = &mut self.traffic.pool;
        bus.link.peer(message);
        if message == message::BLOCK_UPDATE {
            let update = block::Update::parse(data)?;
            bus.job.competing_update(&update);
            if update.block == [block::HEATING_SETUP, 0]
                && let Some(i) = pool.mode_target(port, update.subnet, update.node, now)
                && let Some(row) = pool.device_mut(port, i)
            {
                row.invalidate_mode();
                bus.reads.mode_changed(i);
            }
            return None;
        }
        if message == message::WATER_CYCLE_START {
            // Native plant telemetry, not a tHA report or a bus lock.
            return None;
        }
        if message == message::OUTDOOR_TEMPERATURE_REPORT {
            self.outdoor
                .observe(data, now, self.reporting, &mut self.broadcasts);
            return None;
        }
        if message == message::OUTDOOR_TEMPERATURE_REQUEST && data.is_empty() {
            let _ = self.broadcasts.push(
                broadcast::Value::RequestedOutdoor(self.outdoor.value()),
                now,
            );
            return None;
        }
        if message == message::SETPOINT_ENABLE_REPORT {
            self.groups.observe(data, now, self.reporting);
            return None;
        }
        if message == message::NETWORK_ERROR {
            let [lo, hi, ..] = data else { return None };
            self.network_error = u16::from_le_bytes([*lo, *hi]);
            if self.reporting {
                // A clear or a different source's fault must not replace an
                // undelivered alarm. On overflow retain the most recent events.
                if self.error_reports.is_full() {
                    self.error_reports.pop_front();
                }
                let _ = self.error_reports.push_back(self.network_error);
            }
            return None;
        }
        if message == message::MASTER_PRESENT {
            let moved = bus.subnet.replace(subnet).is_some_and(|old| old != subnet);
            bus.link.master_present(subnet, data, moved);
            if moved {
                self.air_groups.retain(|s| usize::from(s.port) != port);
                self.mode_reads.forget_port(port);
                if bus.job.active() {
                    bus.job.fail();
                }
                for i in 0..NODES {
                    pool.remove_device(port, i);
                }
                bus.pending = 0;
                bus.reads = reads::Reads::EMPTY;
            }
            return None;
        }
        let node = node_index((header >> tn4::NODE_SHIFT) as u8)?;
        let source = air::Source {
            port: port as u8,
            node: node as u8,
        };
        if message == message::AIR_GROUP_CONFIG {
            let row = pool.device_mut(port, node)?;
            if row.present(now) && row.subnet == subnet {
                self.air_groups.configuration(source, data);
                if row.live.configured(Setting::Mode) && row.mode_evidence.role_changed(data) {
                    // The role is a hint; only a HeatingSetup report confirms the setting.
                    row.invalidate_mode();
                    row.live.forget_air_mode_hint();
                    bus.reads.mode_changed(node);
                }
            }
            return None;
        }
        let address = port as u16 * ADDRESS_PORT_SCALE
            + u16::from(subnet & WATER_SUBNET_BUS_MASK) * ADDRESS_BUS_SCALE
            + (NODES - node) as u16;
        if message == message::TAKING_ADDRESS {
            let [old_subnet, old_node, ..] = data else {
                return None;
            };
            let old = node_index(*old_node)?;
            let previous = pool.device(port, old)?;
            if !previous.present(now) || previous.subnet != *old_subnet {
                return None;
            }
            let moved = AddressMove {
                old: previous.address,
                new: address,
            };
            self.mode_reads.forget(moved.old);
            let replaced_address = pool.device(port, node).map_or(0, |d| d.address);
            self.mode_reads.forget(replaced_address);
            let previous_source = air::Source {
                node: old as u8,
                ..source
            };
            self.air_groups
                .retain(|s| s != previous_source && s != source);
            if bus.job.active() && [moved.old, replaced_address].contains(&bus.job.address) {
                bus.job.fail();
            }
            pool.move_device(port, old, node)?;
            bus.reads.forget(old);
            bus.reads.forget(node);
            self.incarnation = self.incarnation.wrapping_add(1);
            bus.pending &= !(1 << old | 1 << node);
            let row = pool.device_mut(port, node)?;
            row.incarnation = self.incarnation;
            row.invalidate_mode();
            row.live.forget_air_mode_hint();
            if !row.live.is_setpoint_device() {
                row.profile_delay = 0;
            }
            row.mode_evidence = air::ModeEvidence::EMPTY;
            row.live.dirty = 0;
            row.address = address;
            row.subnet = subnet;
            row.last_seen = now;
            return Some(Observation::Moved(moved));
        }
        let required = match message {
            snowmelt::REPORT
                if snowmelt::status(data).is_some_and(|(_, pairs)| !pairs.is_empty()) =>
            {
                // Presence only. These words are not thermostat temperature, mode or demand.
                0
            }
            message::SETPOINT_STATUS => message::payload_bytes::SETPOINT_STATUS,
            message::FAN_DUCT_STATUS => message::payload_bytes::FAN_DUCT_STATUS,
            message::SLAB_STATUS => message::payload_bytes::SLAB_STATUS,
            message::BLOCK_REPORT => {
                let [_, _, support, fields @ ..] = data else {
                    return None;
                };
                if block::report_layout(*support, fields.len()).is_none() {
                    // A malformed matching setting reply can fail the operation,
                    // but it is not evidence for the device cache or background reads.
                    if let Some(row) = pool.device(port, node) {
                        bus.job.sample(address, subnet, data, &row.live);
                    }
                    return None;
                }
                message::payload_bytes::BLOCK_REPORT_PREFIX
            }
            message::SCHEDULE_STATUS if pool.device(port, node)?.present(now) => {
                message::payload_bytes::SCHEDULE_STATUS
            }
            message::RH_REPORT => {
                message::payload_bytes::RH_REPORT_PREFIX + usize::from(*data.first()?)
            }
            message::AIR_GROUP_MEMBER_STATUS => message::payload_bytes::AIR_GROUP_MEMBER_STATUS,
            message::AIR_GROUP_MASTER_STATUS => message::payload_bytes::AIR_GROUP_MASTER_STATUS,
            _ => return None,
        };
        if data.len() < required {
            return None;
        }
        let existing = pool.device(port, node).filter(|row| row.present(now));
        let present = existing.is_some();
        let expected_subnet =
            existing.map_or_else(|| *bus.subnet.get_or_insert(subnet), |row| row.subnet);
        if expected_subnet != subnet {
            return None;
        }
        let Some(row) = pool.admit(port, node) else {
            return Some(Observation::NeedSpace);
        };
        let identity = match (message, data) {
            (message::BLOCK_REPORT, [block::DEVICE_INFO, 0, mask, values @ ..]) => {
                Identity::read(*mask, values)
            }
            _ => None,
        };
        if !present || identity.is_some_and(|id| row.identity.conflicts(id)) {
            self.air_groups.retain(|s| s != source);
            self.mode_reads.forget(row.address);
            if bus.job.active() && bus.job.address == address {
                bus.job.fail();
            }
            bus.reads.forget(node);
            self.incarnation = self.incarnation.wrapping_add(1);
            *row = Device {
                incarnation: self.incarnation,
                live: Telemetry::UNKNOWN,
                ..Device::EMPTY
            };
            bus.pending &= !(1 << node);
        } else {
            // A present row was observed within 150 seconds, including at clock wrap.
            let elapsed = now.wrapping_sub(row.last_seen) as u8;
            row.identity_delay = row.identity_delay.saturating_sub(elapsed);
            row.profile_delay = row.profile_delay.saturating_sub(u16::from(elapsed));
            row.sensor_delay = row.sensor_delay.saturating_sub(u16::from(elapsed));
            row.fan_delay = row.fan_delay.saturating_sub(elapsed);
            row.rh_delay = row.rh_delay.saturating_sub(elapsed);
        }
        row.address = address;
        row.subnet = subnet;
        row.last_seen = now;
        let previous_attributes = row.live.attributes();
        if message == message::BLOCK_REPORT
            && let [id, 0, _, ..] = data
        {
            bus.reads.reported(node, *id);
            if *id == block::DEVICE_PREFERENCES {
                row.live.mark_preferences_seeded();
                bus.reads.discard(node, *id);
            }
        }
        let setpoint_running = message == message::SETPOINT_STATUS
            && data.get(1).is_some_and(|mode| {
                mode & codes::setpoint::STATUS_MODE_MASK == codes::setpoint::STATUS_RUNNING
            });
        if setpoint_running || message == message::BLOCK_REPORT && setpoint_configuration(data) {
            if !row.live.is_setpoint_device() {
                row.profile_delay = 0;
            }
            row.live.mark_setpoint_device();
            row.invalidate_mode();
            self.mode_reads
                .sample(address, row.incarnation, codes::UNAVAILABLE);
        }
        if message == message::BLOCK_REPORT
            && let [block::SETPOINT_SETUP, 0, mask, values @ ..] = data
            && row.live.is_setpoint_device()
            && let Some(app) = block_byte(*mask, values, 0)
        {
            row.profile_delay = if Setting::DeviceTarget.block(Some(app)).is_some() {
                SETPOINT_SETUP_SECONDS
            } else {
                0
            };
            bus.reads.discard(node, block::SETPOINT_SETUP);
        }
        if let Some(id) = identity {
            row.identity.merge(id);
        }
        let mut air_hint_changed = None;
        let mut changed = if message == message::BLOCK_REPORT
            && let [block::SENSOR_SETUP, 0, mask, values @ ..] = data
            && let Some(changed) = row.live.sensor_setup(*mask, values)
        {
            row.sensor_delay = SENSOR_SETUP_SECONDS;
            bus.reads.discard(node, block::SENSOR_SETUP);
            changed
        } else if message == message::BLOCK_REPORT {
            row.live.setting_report(data)
        } else if let Some(air) = self.air_groups.observe(source, message, data) {
            let (fields, hint_changed) = row.live.air_status(air, self.setbacks);
            air_hint_changed = Some(hint_changed);
            fields
        } else {
            row.live.observe(message, data)
        };
        let changing_mode = bus.job.changing_mode(address);
        if bus.job.active() && bus.job.address == address {
            if matches!(
                bus.job.setting,
                Setting::Mode | Setting::Heat | Setting::Cool
            ) && !row.live.configured(bus.job.setting)
            {
                bus.job.fail();
            } else if message == message::BLOCK_REPORT {
                bus.job.sample(address, subnet, data, &row.live);
            }
        }
        if message == message::BLOCK_REPORT
            && let [block::HEATING_SETUP, 0, mask, values @ ..] = data
            && let Some(mode) = block_byte(*mask, values, 0)
            && row.live.configured(Setting::Mode)
            && bus.native_mode_edit != Some((subnet, node as u8 + 1))
            && (!changing_mode || bus.job.confirmed_write())
        {
            changed |= row.live.confirm_mode(mode);
            row.mode_evidence.set_confirmed(row.live.mode().is_some());
            row.profile_delay = if row.mode_evidence.confirmed() {
                MODE_REFRESH_SECONDS
            } else {
                u16::from(PROBE_RETRY_SECONDS)
            };
            bus.reads.discard(node, block::HEATING_SETUP);
            self.mode_reads.sample(address, row.incarnation, mode);
        }
        if !self.setbacks {
            changed &= !Field::Setback.mask();
        }
        if row.live.attributes() != previous_attributes {
            changed |= Field::Attributes.mask();
        }
        if self.reporting && changed != 0 {
            row.live.dirty |= changed;
            bus.pending |= 1 << node;
        }
        if row.profile_delay == 0
            && (setpoint_running
                || message == message::BLOCK_REPORT
                    && data.starts_with(&[block::DEVICE_INFO, 0])
                    && row.live.is_setpoint_device())
        {
            bus.reads.queue(node, block::SETPOINT_SETUP);
            row.profile_delay = u16::from(PROBE_RETRY_SECONDS);
        }
        if message == message::SLAB_STATUS && row.sensor_delay == 0 {
            bus.reads.queue(node, block::SENSOR_SETUP);
            row.sensor_delay = u16::from(PROBE_RETRY_SECONDS);
        }
        if !row.identity.complete() && row.identity_delay == 0 {
            bus.reads.queue(node, block::DEVICE_INFO);
            row.identity_delay = PROBE_RETRY_SECONDS;
        }
        if let Some(hint_changed) = air_hint_changed {
            if !row.live.preferences_seeded() {
                bus.reads.queue(node, block::DEVICE_PREFERENCES);
                row.live.mark_preferences_seeded();
            }
            for id in [block::HEAT_SETPOINTS, block::COOL_SETPOINTS] {
                if row.live.missing_target(id) {
                    bus.reads.queue(node, id);
                }
            }
            if row.live.configured(Setting::Mode) && (row.profile_delay == 0 || hint_changed) {
                row.invalidate_mode();
                if row.live.mode().is_some() && hint_changed {
                    bus.reads.mode_changed(node);
                } else {
                    bus.reads.queue(node, block::HEATING_SETUP);
                }
                row.profile_delay = u16::from(PROBE_RETRY_SECONDS);
            }
        }
        if message == message::SLAB_STATUS && row.live.missing_target(block::SLAB_SETPOINTS) {
            bus.reads.queue(node, block::SLAB_SETPOINTS);
        }
        if message == message::FAN_DUCT_STATUS
            && row.fan_delay == 0
            && row.live.missing_target(block::FAN_PERCENT)
        {
            bus.reads.queue(node, block::FAN_PERCENT);
            row.fan_delay = PROBE_RETRY_SECONDS;
        }
        if message == message::RH_REPORT && row.rh_delay == 0 {
            bus.reads.queue(node, block::HUMIDITY_SETUP);
            row.rh_delay = PROBE_RETRY_SECONDS;
        }
        if message == message::RH_REPORT
            || message == message::BLOCK_REPORT && data.starts_with(&[block::HUMIDITY_SETUP, 0])
        {
            for id in [block::HUMIDIFY_TARGETS, block::DEHUMIDIFY_TARGETS] {
                if row.live.missing_target(id) {
                    bus.reads.queue(node, id);
                }
            }
        }
        None
    }

    pub(crate) fn retire(&mut self, ports: u8, subnet: u8, node: u8) {
        let Some(i) = node_index(node) else { return };
        for (p, bus) in self.ports.iter_mut().enumerate() {
            if ports & (1 << p) == 0 {
                continue;
            }
            let Some(row) = self
                .traffic
                .pool
                .device(p, i)
                .filter(|d| d.subnet == subnet)
            else {
                continue;
            };
            if bus.job.active() && bus.job.address == row.address {
                bus.job.fail();
            }
            self.mode_reads.forget(row.address);
            self.air_groups
                .retain(|s| usize::from(s.port) != p || usize::from(s.node) != i);
            bus.reads.forget(i);
            bus.pending &= !(1 << i);
            self.traffic.pool.remove_device(p, i);
        }
    }

    pub fn reset(&mut self) {
        self.traffic.pool.clear_devices();
        self.mode_reads = mode_reads::ModeReads::EMPTY;
        self.air_groups = air::AirGroups::EMPTY;
        self.groups = groups::Groups::EMPTY;
        self.broadcasts = broadcast::Broadcasts::EMPTY;
        self.outdoor = outdoor::Outdoor::EMPTY;
        for port in &mut self.ports {
            port.reads = reads::Reads::EMPTY;
            port.link = NormalLine::COLD;
            port.subnet = None;
            port.pending = 0;
            port.job = Operation::IDLE;
            port.native_mode_edit = None;
        }
        self.remaining = 0;
        self.error_reports.clear();
        self.network_error = 0;
    }

    pub fn has_command(&self, p: usize) -> bool {
        self.ports.get(p).is_some_and(|port| port.job.active())
    }
    pub fn has_mode_requests(&self) -> bool {
        self.mode_reads.pending()
    }
    pub fn next_mode_reply(&mut self) -> Option<Reply> {
        self.mode_reads.next()
    }
    pub fn begin_native_mode_edit(&mut self, p: usize, subnet: u8, node: u8, now: u32) -> bool {
        let Some(bus) = self.ports.get_mut(p) else {
            return false;
        };
        if let Some(i) = self.traffic.pool.mode_target(p, subnet, node, now) {
            let Some(row) = self.traffic.pool.device_mut(p, i) else {
                return false;
            };
            if bus.job.changing_mode(row.address) {
                return false;
            }
            row.invalidate_mode();
        }
        bus.native_mode_edit = Some((subnet, node));
        true
    }
    pub fn end_native_edit(&mut self, p: usize, now: u32) {
        let Some(bus) = self.ports.get_mut(p) else {
            return;
        };
        if let Some((subnet, node)) = bus.native_mode_edit.take()
            && let Some(i) = self.traffic.pool.mode_target(p, subnet, node, now)
        {
            bus.reads.mode_changed(i);
        }
    }
    pub fn tick(&mut self, now: u32) {
        self.broadcasts.retry_unclaimed();
        self.air_groups.retain(|s| {
            self.traffic
                .pool
                .device(usize::from(s.port), usize::from(s.node))
                .is_some_and(|row| row.present(now))
        });
        self.mode_reads.expire(now, |address, incarnation| {
            if let Some((p, i)) = location(address)
                && let Some(bus) = self.ports.get_mut(p)
                && let Some(row) = self.traffic.pool.device_mut(p, i)
                && row.address == address
                && row.incarnation == incarnation
                && row.present(now)
                && row.live.configured(Setting::Mode)
            {
                // The unavailable reply is final. Only peer evidence can restore a subscriber.
                row.live.forget_mode_report();
                bus.reads.mode_changed(i);
            }
        });
        for (p, port) in self.ports.iter_mut().enumerate() {
            for i in 0..NODES {
                if self
                    .traffic
                    .pool
                    .device(p, i)
                    .is_some_and(|d| !d.present(now))
                {
                    self.traffic.pool.remove_device(p, i);
                    port.reads.forget(i);
                    port.pending &= !(1 << i);
                }
            }
            port.link.tick(now);
        }
        self.outdoor.tick(now, self.reporting, &mut self.broadcasts);
    }
    pub fn line(&mut self, p: usize) -> &mut NormalLine {
        &mut self.ports[p].link
    }
    pub fn has_broadcast(&self, p: usize) -> bool {
        self.broadcasts.pending(p)
    }
    pub fn claim_broadcast<T>(
        &mut self,
        p: usize,
        now: u32,
        acquire: impl FnOnce(Broadcast) -> Option<T>,
    ) -> Option<T> {
        self.broadcasts.claim(p, now, &self.outdoor, acquire)
    }
    pub fn stale_broadcast(&self, p: usize, tx: Broadcast, now: u32) -> bool {
        self.broadcasts.stale(p, tx, now) || broadcast::Broadcasts::stale_outdoor(tx, &self.outdoor)
    }
    pub fn command_frame_current(&self, p: usize) -> bool {
        self.ports[p].job.frame_current()
    }
    pub fn command_started(&mut self, p: usize) {
        self.ports[p].job.started();
    }
    pub fn command_expire(&mut self, p: usize, now: u32) {
        self.ports[p].job.expire(now);
    }
    pub fn command_frame(&mut self, p: usize) -> Option<Request> {
        self.ports[p].job.take_frame(p as u8)
    }
    pub fn command_sent(&mut self, p: usize, outcome: Outcome) {
        self.ports[p].job.sent(outcome);
    }
    pub fn command_unavailable(&mut self, p: usize) {
        self.ports[p].job.fail();
    }
    pub fn command_reply(&mut self, p: usize) -> Option<Reply> {
        let slot = &mut self.ports[p].job;
        let reply = slot.reply()?;
        *slot = Operation::IDLE;
        Some(reply)
    }

    pub fn set_reporting(&mut self, on: bool, now: u32) {
        if on && !self.reporting {
            for (p, port) in self.ports.iter_mut().enumerate() {
                for i in 0..NODES {
                    let Some(row) = self.traffic.pool.device_mut(p, i) else {
                        continue;
                    };
                    row.live.forget_mode_report();
                    if row.present(now) && row.cached_mode(now).is_some() {
                        row.live.dirty |= Field::Mode.mask();
                        port.pending |= 1 << i;
                    }
                }
            }
        }
        self.reporting = on;
        if !on {
            self.groups.clear_reports();
            self.outdoor.dirty = false;
            self.error_reports.clear();
            self.discard_fields(u16::MAX);
        }
    }

    fn discard_fields(&mut self, mask: u16) {
        for (p, port) in self.ports.iter_mut().enumerate() {
            let mut pending = port.pending;
            while pending != 0 {
                let i = pending.trailing_zeros() as usize;
                pending &= pending - 1;
                let Some(row) = self.traffic.pool.device_mut(p, i) else {
                    port.pending &= !(1 << i);
                    continue;
                };
                row.live.dirty &= !mask;
                if row.live.dirty == 0 {
                    port.pending &= !(1 << i);
                }
            }
        }
    }
    pub fn has_reports(&self) -> bool {
        !self.error_reports.is_empty()
            || self.outdoor.dirty
            || self.groups.has_reports()
            || self.ports.iter().any(|p| p.pending != 0)
    }
    pub fn next_report(&mut self, now: u32) -> Option<Reply> {
        if let Some(word) = self.error_reports.pop_front() {
            return Some(Reply::report(method::NETWORK_ERROR, &word.to_le_bytes()));
        }
        if let Some(report) = self.outdoor.report() {
            return Some(report);
        }
        if let Some(report) = self.groups.next_report(now) {
            return Some(report);
        }
        let banks = self.ports.each_ref().map(|p| p.pending);
        self.report_cursor.select(&banks, |(port, node)| {
            let p = self.ports.get_mut(port)?;
            let row = self.traffic.pool.device_mut(port, node)?;
            let r = if row.present(now) {
                // Do not send a new mode Report ahead of an older explicit reply.
                if row.live.dirty & Field::Mode.mask() != 0
                    && self.mode_reads.ready_for(row.address)
                {
                    return None;
                }
                row.live.report(row.address)
            } else {
                row.live.dirty = 0;
                None
            };
            if row.live.dirty == 0 {
                p.pending &= !(1 << node);
            }
            r
        })
    }

    pub fn walking(&self) -> bool {
        self.remaining != 0
    }

    pub fn walk_next(&mut self) -> Option<Reply> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let address = if self.remaining == 0 {
            0
        } else {
            let Some(value) = self.walk.get(self.cursor).copied() else {
                self.remaining = 0;
                return None;
            };
            self.cursor += 1;
            value
        };
        Some(
            Call {
                service: service::REQUEST,
                method: INVENTORY,
                body: &[],
            }
            .ok(&address.to_le_bytes()),
        )
    }

    pub fn handle(&mut self, call: &Call<'_>, now: u32) -> Answer {
        if let Some(version) = GatewayVersion::from_method(call.method) {
            return if call.service == service::REQUEST {
                Answer::Reply(call.ok(&version.word()))
            } else {
                Answer::Silent
            };
        }
        if call.method == method::DATE_TIME {
            if call.service != service::UPDATE {
                return Answer::Silent;
            }
            // J1196J checks native TX mailbox depth, not an active driver or pending serial reply.
            if let Some(value) = broadcast::Value::clock(call.body)
                && self.broadcasts.is_empty()
                && !self.ports.iter().any(|p| p.job.frame_waiting())
                && self.broadcasts.push(value, now)
            {
                return Answer::Reply(call.ok(call.body));
            }
            return Answer::Reply(call.ok(&[codes::UNAVAILABLE; broadcast::THA_CLOCK_BYTES]));
        }
        if call.method == groups::METHOD {
            return self.groups.handle(call, now, &mut self.broadcasts);
        }
        if call.method == outdoor::METHOD {
            return self
                .outdoor
                .handle(call, now, self.reporting, &mut self.broadcasts);
        }
        if let Some(setting) = Setting::from_method(call.method) {
            let Some((&a, tail)) = call.body.split_first_chunk::<2>() else {
                return Answer::Silent;
            };
            let address = u16::from_le_bytes(a);
            let Some((p, i)) = location(address) else {
                return Answer::Silent;
            };
            let Some(bus) = self.ports.get_mut(p) else {
                return Answer::Silent;
            };
            let Some(row) = self
                .traffic
                .pool
                .device_mut(p, i)
                .filter(|r| r.address == address && r.present(now))
            else {
                return Answer::Silent;
            };
            if setting == Setting::Mode && call.service == service::REQUEST {
                if !matches!(tail, [] | [_] | [_, 0]) {
                    return Answer::Silent;
                }
                let cached = if row.live.configured(setting) {
                    row.cached_mode(now)
                } else {
                    Some(codes::UNAVAILABLE)
                };
                return self.mode_reads.request(
                    call,
                    address,
                    row.incarnation,
                    cached,
                    now,
                    || bus.reads.mode_changed(i),
                );
            }
            let Some(mut op) = Operation::begin(
                call,
                setting,
                row.subnet,
                i as u8 + 1,
                row.live.setback(),
                self.setbacks,
                now,
            ) else {
                return Answer::Silent;
            };
            if matches!(
                setting,
                Setting::Mode | Setting::Heat | Setting::Cool | Setting::DeviceTarget
            ) && !row.live.configured(setting)
                || matches!(setting, Setting::HumidityMin | Setting::HumidityMax)
                    && !row.live.has_rh()
                || setting == Setting::Fan
                    && STEPPED_FAN_PRODUCTS.contains(&row.identity.product())
                    && call.service == service::UPDATE
                    && call.body.last().is_some_and(|v| *v > MAX_FAN_STEP)
            {
                op.fail();
            }
            let changes_mode = setting == Setting::Mode && !op.terminal();
            if changes_mode && bus.native_mode_edit == Some((row.subnet, i as u8 + 1)) {
                return Answer::Reply(call.error(BridgeError::Busy));
            }
            let answer = settings::accept(&mut bus.job, op, call);
            if changes_mode && matches!(answer, Answer::Silent) {
                row.invalidate_mode();
            }
            return answer;
        }
        match call.method {
            method::REPORTING_STATE | method::SETBACK_ENABLE => {
                match (call.service, call.body) {
                    (service::UPDATE, [v]) if call.method == method::REPORTING_STATE => {
                        self.set_reporting(*v != 0, now)
                    }
                    (service::UPDATE, [v]) => {
                        self.setbacks = *v != 0;
                        if !self.setbacks {
                            self.discard_fields(Field::Setback.mask());
                        }
                    }
                    (service::REQUEST, [] | [_]) => {}
                    _ => return Answer::Silent,
                }
                return Answer::Reply(call.ok(&[u8::from(
                    if call.method == method::REPORTING_STATE {
                        self.reporting
                    } else {
                        self.setbacks
                    },
                )]));
            }
            method::NETWORK_ERROR
                if matches!(call.body, [_, _])
                    || call.service == service::REQUEST && call.body.is_empty() =>
            {
                return Answer::Reply(call.ok(&self.network_error.to_le_bytes()));
            }
            method::NETWORK_ERROR => return Answer::Silent,
            _ => {}
        }
        let field = Field::from_method(call.method);
        if !matches!(call.method, INVENTORY | PRODUCT | VERSION) && field.is_none() {
            return Answer::Unhandled;
        }
        if (matches!(call.method, PRODUCT | VERSION) || field == Some(Field::Humidity))
            && call.service != service::REQUEST
        {
            return Answer::Silent;
        }
        let Some((&address, tail)) = call.body.split_first_chunk::<2>() else {
            return Answer::Silent;
        };
        if call.service == service::UPDATE && field.is_some() && tail.is_empty()
            || !tail.is_empty()
                && (call.method == INVENTORY || tail.len() != field.map_or(4, Field::width))
        {
            return Answer::Silent;
        }
        let address = u16::from_le_bytes(address);
        if call.method == INVENTORY && self.remaining != 0 {
            return Answer::Reply(call.error(BridgeError::Busy));
        }
        if call.method == INVENTORY && call.service == service::UPDATE {
            self.air_groups.retain(|s| {
                address != 0
                    && self
                        .traffic
                        .pool
                        .device(usize::from(s.port), usize::from(s.node))
                        .is_some_and(|row| row.address != address)
            });
            if address == 0 {
                self.mode_reads.forget_all();
            } else {
                self.mode_reads.forget(address);
            }
            for p in &mut self.ports {
                if p.job.active() && (address == 0 || address == p.job.address) {
                    p.job.fail();
                }
            }
        }
        let pool = &mut self.traffic.pool;
        if call.method == INVENTORY && address == 0 {
            if call.service == service::UPDATE {
                pool.clear_devices();
                for p in &mut self.ports {
                    p.pending = 0;
                    p.reads = reads::Reads::EMPTY;
                }
                return Answer::Reply(call.ok(&[0, 0]));
            }
            self.cursor = 0;
            self.remaining = 1; // terminator, including for an empty inventory
            for row in (0..SLOTS)
                .filter_map(|i| pool.device(i / NODES, i % NODES))
                .filter(|r| r.present(now))
            {
                let Some(slot) = self.walk.get_mut(self.remaining - 1) else {
                    break;
                };
                *slot = row.address;
                self.remaining += 1;
            }
            return Answer::Reply(self.walk_next().unwrap_or_else(|| call.ok(&[0, 0])));
        }
        let row = location(address)
            .and_then(|(p, i)| pool.device(p, i))
            .filter(|r| r.address == address && r.present(now));
        if call.method == INVENTORY {
            let result = row.map_or(u16::MAX, |_| address);
            if row.is_some()
                && call.service == service::UPDATE
                && let Some((p, i)) = location(address)
                && let Some(port) = self.ports.get_mut(p)
            {
                pool.remove_device(p, i);
                port.pending &= !(1 << i);
                port.reads.forget(i);
            }
            Answer::Reply(call.ok(&result.to_le_bytes()))
        } else {
            let Some(row) = row else {
                return Answer::Silent;
            };
            if let Some(field) = field {
                return Answer::Reply(row.live.reply(address, field, call));
            }
            let value = if call.method == PRODUCT {
                row.identity.product()
            } else {
                row.identity.version()
            };
            let mut body = [0; 6];
            body[..2].copy_from_slice(&address.to_le_bytes());
            body[2..].copy_from_slice(&value.to_le_bytes());
            Answer::Reply(call.ok(&body))
        }
    }
}

#[cfg(test)]
mod tests;
