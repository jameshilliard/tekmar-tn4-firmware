//! Low byte of the little-endian configuration block ID (high byte zero).
pub const DEVICE_INFO: u8 = 0x00;
pub const HEATING_SETUP: u8 = 0x03;
pub const HEAT_SETPOINTS: u8 = 0x05;
pub const COOL_SETPOINTS: u8 = 0x06;
pub const SLAB_SETPOINTS: u8 = 0x07;
pub const FAN_PERCENT: u8 = 0x09;
pub const SENSOR_SETUP: u8 = 0x0d;
pub const DEVICE_PREFERENCES: u8 = 0x14;
pub const ONBOARD_SENSOR: u8 = 0x16;
pub const RELAY_STATUS: u8 = 0x1b;
pub const SETPOINT_SETUP: u8 = 0x26;
pub const SETPOINT_TARGETS: u8 = 0x28;
pub const HOT_TUB_TARGETS: u8 = 0x2a;
pub const DHW_TARGETS: u8 = 0x2c;
pub const FLOOR_TARGETS: u8 = 0x2e;
pub const POOL_TARGETS: u8 = 0x30;
pub const HUMIDITY_SETUP: u8 = 0xa3;
pub const HUMIDIFY_TARGETS: u8 = 0xa4;
pub const DEHUMIDIFY_TARGETS: u8 = 0xa5;

/// BlockUpdate addresses its recipient in the payload, not in the source header.
pub(crate) struct Update<'a> {
    pub subnet: u8,
    pub node: u8,
    pub block: [u8; 2],
    pub fields: &'a [u8],
}

impl<'a> Update<'a> {
    pub fn parse(payload: &'a [u8]) -> Option<Self> {
        let [subnet, node, lo, hi, fields @ ..] = payload else {
            return None;
        };
        (!fields.is_empty()).then_some(Self {
            subnet: *subnet,
            node: *node,
            block: [*lo, *hi],
            fields,
        })
    }
}

pub enum ReportLayout {
    Positional,
    Compact,
}

/// Match the supported bytes before using any of them as application evidence.
pub fn report_layout(support: u8, bytes: usize) -> Option<ReportLayout> {
    let span = (u8::BITS - support.leading_zeros()) as usize;
    if bytes >= span {
        Some(ReportLayout::Positional)
    } else if bytes == support.count_ones() as usize {
        Some(ReportLayout::Compact)
    } else {
        None
    }
}
