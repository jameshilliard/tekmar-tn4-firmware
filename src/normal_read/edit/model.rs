//! Model-qualified block updates. Bind the product and J from one peer block-zero report.
use super::Guard;
use crate::tn4::block;
use core::ops::RangeInclusive;

pub(super) const PREFERENCES: u16 = block::DEVICE_PREFERENCES as u16;
const MANUAL_MELT_TIME: u16 = 0x74;
const ADDITIONAL_MELT_TIME: u16 = 0x75;
const STORM_RUN_TIME: u16 = 0x79;
const MINUTES_SUPPORT: u8 = 0x03;
const MODEL_SUPPORT: u8 = 0x1f;
const MODEL_654: (u32, u16) = (105801, 1226);
const ACCESS_SUPPORT: u8 = 1;
const UNITS_SUPPORT: u8 = 1 << 1;
const FAHRENHEIT: u8 = 0;
const CELSIUS: u8 = 1;
const SECURE: u8 = 0;
const USER: u8 = 2;
const INSTALLER: u8 = 3;
const ADVANCED: u8 = 4;

pub(super) fn timer_range(block: u16) -> Option<RangeInclusive<u16>> {
    match block {
        MANUAL_MELT_TIME | STORM_RUN_TIME => Some(30..=1440),
        ADDITIONAL_MELT_TIME => Some(0..=360),
        _ => None,
    }
}

pub(super) fn guard(block: u16, support: u8, before: &[u8], proposed: &[u8]) -> Option<Guard> {
    if block == PREFERENCES {
        let [access, FAHRENHEIT | CELSIUS, siblings @ ..] = before else {
            return None;
        };
        let [new_access, FAHRENHEIT | CELSIUS, new_siblings @ ..] = proposed else {
            return None;
        };
        (support & UNITS_SUPPORT != 0 && access == new_access && siblings == new_siblings)
            .then_some(Guard::Model)
    } else if let Some(range) = timer_range(block) {
        let valid = |fields: &[u8]| {
            fields
                .try_into()
                .is_ok_and(|word| range.contains(&u16::from_le_bytes(word)))
        };
        (support == MINUTES_SUPPORT && valid(before) && valid(proposed)).then_some(Guard::Model)
    } else {
        Some(Guard::Baseline)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Model([u8; 5]);

impl Model {
    pub(super) fn reported(report: &[u8]) -> Option<Self> {
        let (&support, data) = report.split_first()?;
        block::report_layout(support, data.len())?;
        (support & MODEL_SUPPORT == MODEL_SUPPORT).then_some(Self(*data.first_chunk()?))
    }

    pub(super) fn permits(self, block: u16, support: u8, before: &[u8]) -> bool {
        let [lo, mid, hi, j, k] = self.0;
        let model = (
            u32::from_le_bytes([lo, mid, hi, 0]),
            u16::from_le_bytes([j, k]),
        );
        if block != PREFERENCES {
            return model == MODEL_654 && timer_range(block).is_some();
        }
        let Some(&access) = before.first() else {
            return false;
        };
        let access_ok = match model {
            (103301 | 104103, 1191 | 1206) // 402 including its product alias
            | (102304, 1182) // 530
            | (105102, 1222 | 1336) // 553
            | MODEL_654 => matches!(access, USER | INSTALLER),
            (99202, 1128) => matches!(access, USER | INSTALLER | ADVANCED), // 545
            (107201, 1234) => (SECURE..=ADVANCED).contains(&access), // 532: locked or unlocked
            _ => return false,
        };
        support & ACCESS_SUPPORT == 0 || access_ok
    }
}
