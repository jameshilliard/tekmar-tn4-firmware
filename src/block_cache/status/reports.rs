//! Only peer state, not operations, may enter the operating directory.
use crate::tn4::{message, snowmelt, status};

pub(super) const TANK: u32 = 0x173;
pub(super) const IO_CHANGE: u32 = 0x1f2;
pub(super) const IO_REPLY: u32 = 0x1f3;
pub(super) const IO_DISCOVERY: u32 = 0x1f5;
const ACCESS: u32 = status::StatusService::Access as u32;
const DHW: u32 = 0x23f;
const PLANT_OUTPUT: u32 = 0x24f;
const WWSD: u32 = 0x30f;
const MIXING_PRESENT: u32 = 0x347;
const MIXING: u32 = 0x34f;
const DEMAND: u32 = 0x363;
const STAGE: u32 = 0x367;
const MODE_SYNC: u32 = 0x303;
const FC_MEMBER: u32 = 0x393;
const FC_MASTER: u32 = 0x394;
const HEARTBEAT: u32 = 0x3c7;
const LOOP: u32 = 0x3ce;
const MASTER: u32 = 0x3cf;

pub(super) fn kind(id: u32) -> u32 {
    match id {
        IO_CHANGE | IO_DISCOVERY => IO_REPLY,
        _ => id,
    }
}

/// Wire order of the occupancy counters in the Normal status header.
#[repr(usize)]
pub(super) enum Family {
    Snowmelt,
    Io,
    Air,
    Demand,
    Plant,
    Line,
    Other,
}

pub(super) fn family(id: u32) -> Family {
    match id {
        snowmelt::REPORT => Family::Snowmelt,
        IO_CHANGE | IO_REPLY | IO_DISCOVERY => Family::Io,
        message::AIR_GROUP_MEMBER_STATUS
        | message::AIR_GROUP_MASTER_STATUS
        | message::AIR_GROUP_CONFIG
        | message::RH_REPORT
        | MODE_SYNC => Family::Air,
        STAGE | DEMAND | HEARTBEAT => Family::Demand,
        TANK | DHW | PLANT_OUTPUT | MIXING_PRESENT | MIXING | LOOP | MASTER => Family::Plant,
        message::ZONE_SYNC_ADJUSTMENT
        | message::OUTDOOR_TEMPERATURE_REPORT
        | message::REAL_TIME_CLOCK_REPORT
        | message::MASTER_PRESENT
        | message::NETWORK_ERROR
        | ACCESS
        | WWSD => Family::Line,
        _ => Family::Other,
    }
}

pub(in crate::block_cache) fn eligible(id: u32) -> bool {
    matches!(
        id,
        snowmelt::REPORT
            | TANK
            | IO_CHANGE
            | IO_REPLY
            | IO_DISCOVERY
            | ACCESS
            | DHW
            | PLANT_OUTPUT
            | WWSD
            | MIXING_PRESENT
            | MIXING
            | DEMAND
            | STAGE
            | MODE_SYNC
            | FC_MEMBER
            | FC_MASTER
            | HEARTBEAT
            | LOOP
            | MASTER
            | message::ZONE_SYNC_ADJUSTMENT
            | message::RH_REPORT
            | message::REAL_TIME_CLOCK_REPORT
            | message::OUTDOOR_TEMPERATURE_REPORT
            | message::MASTER_PRESENT
            | message::NETWORK_ERROR
            | message::SETPOINT_ENABLE_REPORT
            | message::SETPOINT_STATUS
            | message::FAN_DUCT_STATUS
            | message::SLAB_STATUS
            | message::SCHEDULE_STATUS
            | message::AIR_GROUP_MEMBER_STATUS
            | message::AIR_GROUP_MASTER_STATUS
            | message::AIR_GROUP_CONFIG
    )
}

// Discriminate only fields that identify a concurrent value on a given route.
// When an output's device count changes, its device number and subtype do not.
pub(super) fn selector(id: u32, data: &[u8]) -> Option<u32> {
    use message::payload_bytes as size;
    let n = data.len();
    Some(match (id, data) {
        (snowmelt::REPORT, [address, 1, key, _, _]) => u32::from_be_bytes([0, 0, *address, *key]),
        (IO_CHANGE | IO_REPLY, [s, d, c, ..]) if n >= status::IO_VALUE_BYTES => {
            u32::from_be_bytes([0, *s, *d, *c])
        }
        (IO_DISCOVERY, [s, d, c, ..]) if n >= status::IO_DISCOVERY_BYTES => {
            u32::from_be_bytes([0, *s, *d, *c])
        }
        (TANK, [tank, ..]) if n >= 4 => u32::from(*tank),
        (STAGE, [subnet, flags, output, ..]) if output & 0x80 == 0 || n >= 5 => {
            u32::from_be_bytes([0, 0, *subnet, flags & 1])
        }
        (MODE_SYNC | FC_MEMBER, [group, _, _, ..]) | (FC_MASTER, [group, _, ..]) => {
            u32::from(*group)
        }
        (DEMAND | message::SETPOINT_ENABLE_REPORT, [group, _, ..]) | (HEARTBEAT, [group, ..]) => {
            u32::from(*group)
        }
        (PLANT_OUTPUT, [device, ty, ..]) if n >= plant_minimum(*ty) => {
            u32::from_be_bytes([0, 0, device >> 4, *ty])
        }
        (message::SCHEDULE_STATUS, [flags, ..]) if n >= size::SCHEDULE_STATUS => {
            u32::from(flags & 3)
        }
        (ACCESS, [flags, ..]) if flags & status::ACCESS_QUERY == 0 => 0,
        (WWSD, [_, ..]) | (DHW, [_, _, _, _, ..]) | (MIXING_PRESENT, [_, _, ..]) => 0,
        (LOOP | MASTER, _) if n >= 9 => 0,
        (MIXING, _) if n >= 7 => 0,
        (message::RH_REPORT, [sensors, ..])
            if n >= size::RH_REPORT_PREFIX + usize::from(*sensors) =>
        {
            0
        }
        (message::AIR_GROUP_CONFIG | message::NETWORK_ERROR, [_, _, ..])
        | (message::ZONE_SYNC_ADJUSTMENT, [_, _, _, ..])
        | (message::REAL_TIME_CLOCK_REPORT, [_, _, _, _, _, ..])
        | (message::OUTDOOR_TEMPERATURE_REPORT, [_, _] | [_, _, _, _, ..]) => 0,
        (message::MASTER_PRESENT, _) if n <= message::MASTER_LOOP_SLOTS => u32::from(n != 0),
        (message::SETPOINT_STATUS, _) if n >= size::SETPOINT_STATUS => 0,
        (message::FAN_DUCT_STATUS, _) if n >= size::FAN_DUCT_STATUS => 0,
        (message::SLAB_STATUS, _) if n >= size::SLAB_STATUS => 0,
        (message::AIR_GROUP_MEMBER_STATUS, _) if n >= size::AIR_GROUP_MEMBER_STATUS => 0,
        (message::AIR_GROUP_MASTER_STATUS, _) if n >= size::AIR_GROUP_MASTER_STATUS => 0,
        _ => return None,
    })
}

fn plant_minimum(subtype: u8) -> usize {
    // Minimum complete base report, including device and subtype. Other
    // layouts have only these two established fields; retain their extension.
    const BASE: [u8; 19] = [3, 3, 5, 5, 7, 6, 9, 2, 5, 9, 10, 10, 6, 6, 11, 11, 7, 5, 5];
    BASE.get(usize::from(subtype)).copied().unwrap_or(2).into()
}
