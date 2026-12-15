//! Cooperating UART clients can protect streams without owning the whole link.
use super::{BridgeError, Call, Reply, announcement, method::*, service::*};
use crate::{diagnostics, diagnostics::errors::ALL_SOURCES, tn4::ALL_PORTS_MASK};

const REPORTS: u8 = 1;
const BLOCKS: u8 = 1 << 1;
const STATUS: u8 = 1 << 2;
const PRESENCE: u8 = 1 << 3;
const SETBACKS: u8 = 1 << 4;
const LEASE_SECONDS: u32 = 90;
const TRACKED_CLIENTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Streams {
    flags: u8,
    trace: u8,
    errors: u8,
}

impl Streams {
    pub const NONE: Self = Self {
        flags: 0,
        trace: 0,
        errors: 0,
    };

    pub(super) fn parse([flags, trace, errors]: [u8; 3]) -> Option<Self> {
        (flags & !(REPORTS | BLOCKS | STATUS | PRESENCE | SETBACKS) == 0
            && trace & !ALL_PORTS_MASK == 0
            && errors & !ALL_SOURCES == 0)
            .then_some(Self {
                flags,
                trace,
                errors,
            })
    }

    pub(crate) fn active(
        reporting: bool,
        blocks: bool,
        status: bool,
        presence: bool,
        setbacks: bool,
        trace: u8,
        errors: u8,
    ) -> Self {
        Self {
            flags: (u8::from(reporting) * REPORTS)
                | (u8::from(blocks) * BLOCKS)
                | (u8::from(status) * STATUS)
                | (u8::from(presence) * PRESENCE)
                | (u8::from(setbacks) * SETBACKS),
            trace,
            errors,
        }
    }

    fn include(&mut self, other: Self) {
        self.flags |= other.flags;
        self.trace |= other.trace;
        self.errors |= other.errors;
    }
}

#[derive(Clone, Copy)]
struct Lease {
    seen: u32,
    id: [u8; 8],
    wanted: Streams,
}

impl Lease {
    const EMPTY: Self = Self {
        seen: 0,
        id: [0; 8],
        wanted: Streams::NONE,
    };
}

pub struct Claims {
    leases: [Lease; TRACKED_CLIENTS],
    overflow: Lease,
}

impl Claims {
    pub const EMPTY: Self = Self {
        leases: [Lease::EMPTY; TRACKED_CLIENTS],
        overflow: Lease::EMPTY,
    };

    fn record(&mut self, seen: u32, id: [u8; 8], wanted: Streams) {
        self.required(seen);
        if let Some(slot) = self.leases.iter_mut().find(|s| s.id == id) {
            *slot = Lease { seen, id, wanted };
        } else if wanted != Streams::NONE {
            if let Some(slot) = self.leases.iter_mut().find(|s| s.wanted == Streams::NONE) {
                *slot = Lease { seen, id, wanted };
            } else {
                // Never evict a live protection. Overflow can delay release
                // but cannot let a concurrent stop silently win.
                self.overflow.seen = seen;
                self.overflow.wanted.include(wanted);
            }
        }
    }

    fn required(&mut self, now: u32) -> Streams {
        let mut result = Streams::NONE;
        for s in self.leases.iter_mut().chain([&mut self.overflow]) {
            if now.wrapping_sub(s.seen) >= LEASE_SECONDS {
                s.wanted = Streams::NONE;
            }
            result.include(s.wanted);
        }
        result
    }

    /// Check at the same serialization point as the actual subscription change.
    /// Claims alone never turn on a report, link ACK or field-bus operation.
    #[inline(never)]
    pub fn check(&mut self, call: &Call<'_>, now: u32, active: Streams) -> Option<Reply> {
        if call.method == NORMAL_SUBSCRIPTIONS {
            if call.service != REQUEST || !call.body.is_empty() {
                return Some(call.error(BridgeError::InvalidRequest));
            }
            let need = self.required(now);
            return Some(call.ok(&[
                active.flags,
                active.trace,
                active.errors,
                need.flags,
                need.trace,
                need.errors,
            ]));
        }
        if call.service != UPDATE {
            return None;
        }
        if call.method == CLIENT_PRESENCE {
            if let Some((id, wanted)) = announcement(call.body) {
                self.record(now, id, wanted);
            }
            return None; // The management dispatcher emits the announcement or error.
        }
        let remove = match (call.method, call.body) {
            (REPORTING_STATE, [0]) => REPORTS,
            (SETBACK_ENABLE, [0]) => SETBACKS,
            (NORMAL_BLOCK_CACHE, [0]) => BLOCKS,
            (NORMAL_STATUS_CACHE, [0]) => STATUS,
            (NORMAL_PRESENCE, [0]) => PRESENCE,
            (NORMAL_TRACE, [mask]) => {
                let next = diagnostics::subscription_mask(active.trace, *mask, ALL_PORTS_MASK)?;
                return (active.trace & !next & self.required(now).trace != 0)
                    .then(|| call.error(BridgeError::Busy));
            }
            (ERROR_REPORTING, [mask]) => {
                let next = diagnostics::subscription_mask(active.errors, *mask, ALL_SOURCES)?;
                return (active.errors & !next & self.required(now).errors != 0)
                    .then(|| call.error(BridgeError::Busy));
            }
            (SET_BRIDGE_MODE, body) => {
                use crate::tpck::mode::Profile;
                return (Profile::parse(body)? != Profile::Normal
                    && self.required(now) != Streams::NONE)
                    .then(|| call.error(BridgeError::Busy));
            }
            _ => return None,
        };
        if remove & active.flags & self.required(now).flags == 0 {
            return None;
        }
        Some(if matches!(call.method, REPORTING_STATE | SETBACK_ENABLE) {
            call.ok(&[1]) // Stock command replies show the actual state.
        } else {
            call.error(BridgeError::Busy)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIVE: Streams = Streams {
        flags: 31,
        trace: 7,
        errors: 0x23,
    };

    fn update(method: u32, body: &[u8]) -> Call<'_> {
        Call {
            method,
            service: UPDATE,
            body,
        }
    }

    #[test]
    fn normal_protects_only_required_streams_and_returns_actual_stock_state() {
        let mut claims = Claims::EMPTY;
        let query = Call {
            service: REQUEST,
            method: NORMAL_SUBSCRIPTIONS,
            body: &[],
        };
        for body in [
            b"\x01\x01abcdefgh\x1f\x01\x20v",
            b"\x02\x01abcdefgi\0\x02\0v",
        ] {
            assert!(
                claims
                    .check(&update(CLIENT_PRESENCE, body), 1, ACTIVE)
                    .is_none()
            );
        }
        assert_eq!(
            claims.check(&query, 2, ACTIVE).unwrap().payload(),
            query.ok(&[31, 7, 35, 31, 3, 32]).payload()
        );
        for method in [
            NORMAL_TRACE,
            ERROR_REPORTING,
            NORMAL_BLOCK_CACHE,
            NORMAL_STATUS_CACHE,
            NORMAL_PRESENCE,
            SET_BRIDGE_MODE,
        ] {
            let call = update(
                method,
                if method == SET_BRIDGE_MODE {
                    &[1, 0]
                } else {
                    &[0]
                },
            );
            assert_eq!(
                claims.check(&call, 2, ACTIVE).unwrap().payload(),
                call.error(BridgeError::Busy).payload()
            );
        }
        for method in [SETBACK_ENABLE, REPORTING_STATE] {
            let call = update(method, &[0]);
            assert_eq!(
                claims.check(&call, 2, ACTIVE).unwrap().payload(),
                call.ok(&[1]).payload()
            );
        }
        for call in [
            update(NORMAL_TRACE, &[3]),
            update(NORMAL_TRACE, &[0x84]),
            update(ERROR_REPORTING, &[32]),
            update(NORMAL_PRESENCE, &[1]),
        ] {
            assert!(claims.check(&call, 2, ACTIVE).is_none());
        }
        let _ = claims.check(
            &update(CLIENT_PRESENCE, b"\x03\x01abcdefgh\0\0\0v"),
            3,
            ACTIVE,
        );
        assert_eq!(
            claims.check(&query, 3, ACTIVE).unwrap().payload(),
            query.ok(&[31, 7, 35, 0, 2, 0]).payload()
        );
        assert!(
            claims
                .check(&update(NORMAL_TRACE, &[1]), 3, ACTIVE)
                .is_some()
        );
        assert!(
            claims
                .check(&update(NORMAL_TRACE, &[2]), 3, ACTIVE)
                .is_none()
        );
    }

    #[test]
    fn renewal_expiry_rollover_and_full_roster_fail_closed() {
        let mut claims = Claims::EMPTY;
        let start = u32::MAX - 40;
        for id in 1..=TRACKED_CLIENTS {
            claims.record(start, [id as u8; 8], ACTIVE);
        }
        let extra = Streams {
            flags: 0,
            trace: 8,
            errors: 0,
        };
        claims.record(start, [90; 8], extra);
        claims.record(start + 1, [91; 8], ACTIVE);
        assert_eq!(claims.required(48).trace, 15);
        claims.record(48, [1; 8], extra);
        assert_eq!(claims.required(50), extra);
        assert_eq!(claims.required(138), Streams::NONE);
    }
}
