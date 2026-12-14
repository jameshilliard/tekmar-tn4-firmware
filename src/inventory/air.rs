//! Air-group master/member observations. The master's inhibit code is gateway-wide.
use super::codes::{demand, setback};
use crate::tn4::message;
use message::{
    AIR_CONFIG_MASTER as GROUP_MASTER, AIR_GROUP_MASK as GROUP_MASK, AIR_MEMBER_COOL as MEMBER_COOL,
};
const INDEXED_GROUPS: usize = 17;
const ROLE_MASK: u8 = GROUP_MASK | GROUP_MASTER;
const MASTER_INHIBIT_SHIFT: u8 = 5;
const MASTER_INHIBIT_MASK: u8 = 3;
const INHIBIT_HEAT: u8 = 1;
const INHIBIT_COOL: u8 = 2;
const ENABLED: u8 = 1;
const DEMAND: u8 = 1 << 1;
const CALLING: u8 = ENABLED | DEMAND;
const SETBACK_SHIFT: u8 = 2;
const MODE_HINT_FLAGS: u8 = CALLING | (setback::MASK << SETBACK_SHIFT);
const MODE_HINT_OBSERVED: u8 = 1 << 5; // Local marker, not a wire flag.
const OPTIMUM_START_HIGH: u8 = 1 << 6;
const WEATHER_SHUTDOWN: u8 = 1 << 7;

/// Pack the last role and mode confirmation into one byte per device.
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct ModeEvidence(u8);

impl ModeEvidence {
    pub const EMPTY: Self = Self(0);
    // These occupy bits outside ROLE_MASK and are not copied from the wire.
    const ROLE_OBSERVED: u8 = 1 << 5;
    const MODE_CONFIRMED: u8 = 1 << 6;

    pub fn confirmed(self) -> bool {
        self.0 & Self::MODE_CONFIRMED != 0
    }

    pub fn set_confirmed(&mut self, confirmed: bool) {
        if confirmed {
            self.0 |= Self::MODE_CONFIRMED;
        } else {
            self.0 &= !Self::MODE_CONFIRMED;
        }
    }

    pub fn role_changed(&mut self, data: &[u8]) -> bool {
        let [role, previous, ..] = data else {
            return false;
        };
        let prior = if self.0 & Self::ROLE_OBSERVED != 0 {
            self.0
        } else {
            *previous
        } & ROLE_MASK;
        let current = role & ROLE_MASK;
        self.0 = (self.0 & Self::MODE_CONFIRMED) | Self::ROLE_OBSERVED | current;
        prior != current
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Heat,
    Cool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct AirModeHint {
    role: u8,
    channels: [u8; 2],
}

impl AirModeHint {
    pub const EMPTY: Self = Self {
        role: 0,
        channels: [0; 2],
    };

    fn update(&mut self, report: Self) -> bool {
        let previous = *self;
        if self.role != report.role {
            *self = report;
        } else {
            // A member reports one channel, not a change to the other one.
            for (old, new) in self.channels.iter_mut().zip(report.channels) {
                if new != 0 {
                    *old = new;
                }
            }
        }
        *self != previous
    }
}

pub(super) struct AirStatus {
    pub temperature: [u8; 2],
    pub setback: u8,
    pub demand: u8,
    pub cool_capable: bool,
    pub target: Option<(Side, u8)>,
    mode_hint: AirModeHint,
}

impl AirStatus {
    pub fn update_mode_hint(&self, previous: &mut AirModeHint) -> bool {
        previous.update(self.mode_hint)
    }
}

/// Physical inventory slot. Subnet changes retire all slots on that port.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Source {
    pub port: u8,
    pub node: u8,
}

pub(super) struct AirGroups([Option<(Source, u8)>; INDEXED_GROUPS]);

impl AirGroups {
    pub const EMPTY: Self = Self([None; INDEXED_GROUPS]);

    pub fn retain(&mut self, mut valid: impl FnMut(Source) -> bool) {
        for gate in &mut self.0 {
            if gate.is_some_and(|(source, _)| !valid(source)) {
                *gate = None;
            }
        }
    }

    fn role(&mut self, source: Source, group: Option<usize>) {
        for (i, gate) in self.0.iter_mut().enumerate() {
            if Some(i) != group && gate.is_some_and(|(owner, _)| owner == source) {
                *gate = None;
            }
        }
    }

    pub fn configuration(&mut self, source: Source, data: &[u8]) {
        if let [role, _, ..] = data {
            self.role(
                source,
                (role & GROUP_MASTER != 0).then_some(usize::from(role & GROUP_MASK)),
            );
        }
    }

    pub fn observe(&mut self, source: Source, message: u32, data: &[u8]) -> Option<AirStatus> {
        let (&group, rest) = data.split_first()?;
        let index = usize::from(group & GROUP_MASK);
        let master = message == message::AIR_GROUP_MASTER_STATUS;
        let member_cool = group & MEMBER_COOL != 0;
        let (heat, cool, setback, temperature, cool_capable) = match (message, rest) {
            (message::AIR_GROUP_MEMBER_STATUS, &[flags, target, lo, hi, _, _, _, ..]) => {
                let side = (flags, target);
                (
                    if member_cool { (0, 0) } else { side },
                    if member_cool { side } else { (0, 0) },
                    flags,
                    [lo, hi],
                    member_cool && flags & ENABLED != 0,
                )
            }
            (message::AIR_GROUP_MASTER_STATUS, &[_, h, ht, lo, hi, c, ct, _, _, _, _, _, ..]) => {
                ((h, ht), (c, ct), h, [lo, hi], true)
            }
            _ => return None,
        };
        self.role(source, master.then_some(index));
        if master && let Some(gate) = self.0.get_mut(index) {
            *gate = Some((
                source,
                (group >> MASTER_INHIBIT_SHIFT) & MASTER_INHIBIT_MASK,
            ));
        }
        let inhibit = self
            .0
            .get(index)
            .copied()
            .flatten()
            .map_or(0, |(_, code)| code);
        let calling_heat = heat.0 & CALLING == CALLING;
        let calling_cool = cool.0 & CALLING == CALLING;
        // When only one side is enabled it supplies the target even without demand.
        // When both are enabled and idle neither does. Heat wins simultaneous calls.
        let selected = if heat.0 & ENABLED != 0 && (cool.0 & ENABLED == 0 || calling_heat) {
            Some((Side::Heat, heat, INHIBIT_HEAT))
        } else if cool.0 & ENABLED != 0 && (heat.0 & ENABLED == 0 || calling_cool) {
            Some((Side::Cool, cool, INHIBIT_COOL))
        } else {
            None
        };
        Some(AirStatus {
            temperature,
            mode_hint: AirModeHint {
                role: (group & GROUP_MASK) | if master { GROUP_MASTER } else { 0 },
                channels: [
                    if master || !member_cool {
                        (heat.0 & MODE_HINT_FLAGS) | MODE_HINT_OBSERVED
                    } else {
                        0
                    },
                    if master || member_cool {
                        (cool.0 & MODE_HINT_FLAGS) | MODE_HINT_OBSERVED
                    } else {
                        0
                    },
                ],
            },
            setback: (setback >> SETBACK_SHIFT) & setback::MASK,
            demand: if calling_heat {
                demand::HEAT
            } else if calling_cool {
                demand::COOL
            } else {
                demand::NONE
            },
            cool_capable,
            target: selected.and_then(|(side, (flags, value), denied)| {
                (inhibit != denied
                    && flags & (OPTIMUM_START_HIGH | WEATHER_SHUTDOWN) == 0
                    && value != 0)
                    .then_some((side, value))
            }),
        })
    }
}
