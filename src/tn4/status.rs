//! Verified read-only tN4 status exchanges, shared by host reads and autonomous sweeps.
use super::{message, snowmelt};

pub(crate) const ACCESS_QUERY: u8 = 1;
pub(crate) const IO_DISCOVERY_BYTES: usize = 13;
pub(crate) const IO_VALUE_BYTES: usize = 6;
const RH_QUERY_SINGLE: usize = 1 + size_of::<u32>();
const RH_QUERY_DUAL: usize = RH_QUERY_SINGLE + size_of::<u32>();

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub(crate) enum StatusService {
    ZoneSync = 0x011,
    Snowmelt = snowmelt::REQUEST as u16,
    IoChannel = 0x1f4,
    IoDiscovery = 0x1f6,
    Access = 0x200,
    Wwsd = 0x307,
    Clock = 0x317,
    Humidity = 0x322,
    Outdoor = 0x327,
    Master = 0x3f7,
}

impl StatusService {
    pub(crate) fn from_request(id: u16, args: &[u8]) -> Option<Self> {
        use StatusService::*;
        [
            ZoneSync,
            Snowmelt,
            IoChannel,
            IoDiscovery,
            Access,
            Wwsd,
            Clock,
            Humidity,
            Outdoor,
            Master,
        ]
        .into_iter()
        .find(|&k| {
            k as u16 == id
                && match (k, args) {
                    (Snowmelt, [addr, len, keys @ ..]) => {
                        !keys.is_empty()
                            && usize::from(*len) == keys.len()
                            && snowmelt::expected_report_address(*addr, keys).is_some()
                    }
                    (Humidity, _) => matches!(args.len(), RH_QUERY_SINGLE | RH_QUERY_DUAL),
                    (IoChannel, [_, _, _])
                    | (IoDiscovery, [_, _])
                    | (Access, [ACCESS_QUERY])
                    | (ZoneSync | Wwsd | Clock | Outdoor | Master, []) => true,
                    _ => false,
                }
        })
    }
    pub(crate) fn report(self) -> u32 {
        match self {
            Self::ZoneSync => message::ZONE_SYNC_ADJUSTMENT,
            Self::Snowmelt => snowmelt::REPORT,
            Self::IoChannel => 0x1f3,
            Self::IoDiscovery => 0x1f5,
            Self::Access => Self::Access as u32,
            Self::Wwsd => 0x30f,
            Self::Clock => message::REAL_TIME_CLOCK_REPORT,
            Self::Humidity => message::RH_REPORT,
            Self::Outdoor => message::OUTDOOR_TEMPERATURE_REPORT,
            Self::Master => message::MASTER_PRESENT,
        }
    }
}
