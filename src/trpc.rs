//! Normal-mode gateway identification and optional update management.
//! Device methods belong to the tN4 dispatcher, not to this layer.
use crate::tpck::{Packet, TRPC};
pub mod method;
use method::*;

pub mod service {
    pub const UPDATE: u8 = 0;
    pub const REQUEST: u8 = 1;
    pub const REPORT: u8 = 2;
    pub const RESPONSE_UPDATE: u8 = 3;
    pub const RESPONSE_REQUEST: u8 = 4;
}
use service::*;

#[repr(u8)]
#[derive(Debug)]
pub enum BridgeError {
    Busy = 1,
    InvalidRequest = 2,
    WrongMode = 3,
}

const THA_VERSION: u16 = 3;
const UNNUMBERED_FIRMWARE: u16 = 0;
const BRIDGE_VERSION: u8 = 7;
const FEATURE_BIDIRECTIONAL_RAW: u8 = 1;
const FEATURE_ROM_UPDATE: u8 = 1 << 1;
const FEATURE_NORMAL_TRACE: u8 = 1 << 2;
const FEATURE_ERROR_REPORTING: u8 = 1 << 3;
const FEATURE_NORMAL_IDENTITY: u8 = 1 << 4;
const FEATURE_TRAFFIC_COUNTS: u8 = 1 << 5;
const FEATURE_NORMAL_STATUS_READ: u8 = 1 << 7;
// Feature bits 8 and above continue in subsequent little-endian octets.
const FEATURE_BLOCK_TRANSFERS: u16 = 1 << 10;
const FEATURE_NORMAL_ANNOUNCE: u16 = 1 << 9;
const FEATURE_ORDERED_TRACE_GAPS: u16 = 1 << 11;
const FEATURE_NORMAL_DISCOVER: u16 = 1 << 12;
const FEATURE_ORDERED_NATIVE_RESULTS: u16 = 1 << 13;
const FEATURE_LINK_TIMING: u16 = 1 << 14;
const FEATURE_NORMAL_STAGE_COMMAND: u16 = 1 << 15;
const FEATURE_NORMAL_SERVICE_FRAME: u32 = 1 << 16;
const FEATURE_BLOCK_CACHE: u32 = 1 << 17;
const FEATURE_PRESENCE: u32 = 1 << 18;
const FEATURE_STATUS_CACHE: u32 = 1 << 19;
const HEADER_BYTES: usize = 1 + size_of::<u32>();
const IMAGE_MAGIC: &[u8; 8] = b"TEKMARFW";
const GIT_REVISION_BYTES: usize = 40;
const IMAGE_INFO_BYTES: usize = IMAGE_MAGIC.len() + 2 * size_of::<u16>() + GIT_REVISION_BYTES;
pub const MAX_REPLY_BYTES: usize = HEADER_BYTES + crate::block_cache::StatusCache::MAX_ROW;
const _: () = assert!(crate::block_cache::StatusCache::MAX_ROW >= crate::block_cache::MAX_ROW);
const _: () = assert!(crate::block_cache::MAX_ROW >= crate::normal_read::MAX_RESULT);
const _: () = assert!(crate::normal_read::MAX_RESULT >= crate::diagnostics::CAPTURE_BYTES);

const _: () = assert!(crate::normal_read::MAX_RESULT >= IMAGE_INFO_BYTES);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum GatewayVersion {
    Firmware = FIRMWARE_REVISION,
    Protocol = PROTOCOL_VERSION,
}

impl GatewayVersion {
    pub(crate) fn from_method(method: u32) -> Option<Self> {
        match method {
            FIRMWARE_REVISION => Some(Self::Firmware),
            PROTOCOL_VERSION => Some(Self::Protocol),
            _ => None,
        }
    }

    pub(crate) fn word(self) -> [u8; 2] {
        match self {
            Self::Firmware => UNNUMBERED_FIRMWARE,
            Self::Protocol => THA_VERSION,
        }
        .to_le_bytes()
    }
}

// FirmwareBuild serves the installer's fixed-offset image stamp itself.
#[used]
#[unsafe(link_section = ".firmware_info")]
static FIRMWARE_INFO: [u8; IMAGE_INFO_BYTES] = {
    let mut field = [0; IMAGE_INFO_BYTES];
    let (magic, target) = field.split_at_mut(IMAGE_MAGIC.len());
    magic.copy_from_slice(IMAGE_MAGIC);
    let (model, rest) = target.split_at_mut(size_of::<u16>());
    let (model_id, profile_id) = crate::hardware::BOARD.identity();
    model.copy_from_slice(&model_id.to_le_bytes());
    let (profile, text) = rest.split_at_mut(size_of::<u16>());
    profile.copy_from_slice(&profile_id.to_le_bytes());
    text.split_at_mut(env!("TEKMAR_BUILD_REVISION").len())
        .0
        .copy_from_slice(env!("TEKMAR_BUILD_REVISION").as_bytes());
    field
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterDrain {
    Continue,
    EnterRom,
}

/// The caller must send the entire response and drain the UART before EnterRom.
pub struct Reply {
    bytes: heapless::Vec<u8, MAX_REPLY_BYTES, u8>,
    pub after_drain: AfterDrain,
}

impl Reply {
    pub fn report(method: u32, body: &[u8]) -> Self {
        Self::new(REPORT, method, body)
    }

    pub fn payload(&self) -> &[u8] {
        &self.bytes
    }

    #[inline(never)]
    pub(crate) fn append(&mut self, body: &[u8]) -> bool {
        self.bytes.extend_from_slice(body).is_ok()
    }

    #[inline(never)]
    pub(crate) fn new(service: u8, method: u32, body: &[u8]) -> Self {
        let [a, b, c, d] = method.to_le_bytes();
        let mut reply = Self {
            bytes: heapless::Vec::from_array([service, a, b, c, d]),
            after_drain: AfterDrain::Continue,
        };
        if !reply.append(body) {
            let [e, f, g, h] = BRIDGE_ERROR.to_le_bytes();
            reply.bytes = heapless::Vec::from_array([
                service,
                e,
                f,
                g,
                h,
                a,
                b,
                c,
                d,
                BridgeError::InvalidRequest as u8,
            ]);
        }
        reply
    }
}

/// Unhandled device requests fall through so an application dispatcher may
/// answer them. Only after that dispatcher declines should it send NullMethod.
pub struct Call<'a> {
    pub service: u8,
    pub method: u32,
    pub body: &'a [u8],
}

impl<'a> Call<'a> {
    pub fn parse(packet: Packet<'a>) -> Option<Self> {
        let [service @ (UPDATE | REQUEST), a, b, c, d, body @ ..] = packet.data else {
            return None;
        };
        (packet.kind == TRPC).then(|| Self {
            service: *service,
            method: u32::from_le_bytes([*a, *b, *c, *d]),
            body,
        })
    }

    fn response(&self, method: u32, body: &[u8]) -> Reply {
        Reply::new(
            if self.service == REQUEST {
                RESPONSE_REQUEST
            } else {
                RESPONSE_UPDATE
            },
            method,
            body,
        )
    }

    pub fn unsupported(&self) -> Reply {
        self.response(NULL, &[])
    }

    #[inline(never)]
    pub fn ok(&self, body: &[u8]) -> Reply {
        self.response(self.method, body)
    }

    #[inline(never)]
    pub fn error(&self, reason: BridgeError) -> Reply {
        let mut body = [0; 5];
        body[..4].copy_from_slice(&self.method.to_le_bytes());
        body[4] = reason as u8;
        self.response(BRIDGE_ERROR, &body)
    }

    pub fn management(&self, raw: bool, busy: bool) -> Option<Reply> {
        let reply = match (self.service, self.method) {
            (REQUEST, BRIDGE_CAPABILITIES) if self.body.is_empty() => self.response(
                self.method,
                &[
                    BRIDGE_VERSION,
                    u8::from(raw),
                    crate::tn4::PORT_COUNT as u8,
                    FEATURE_BIDIRECTIONAL_RAW
                        | FEATURE_ROM_UPDATE
                        | FEATURE_NORMAL_TRACE
                        | FEATURE_ERROR_REPORTING
                        | FEATURE_NORMAL_IDENTITY
                        | FEATURE_TRAFFIC_COUNTS
                        | FEATURE_NORMAL_STATUS_READ,
                    (FEATURE_BLOCK_TRANSFERS
                        | FEATURE_NORMAL_ANNOUNCE
                        | FEATURE_ORDERED_TRACE_GAPS
                        | FEATURE_NORMAL_DISCOVER
                        | FEATURE_ORDERED_NATIVE_RESULTS
                        | FEATURE_LINK_TIMING
                        | FEATURE_NORMAL_STAGE_COMMAND)
                        .to_le_bytes()[1],
                    (FEATURE_NORMAL_SERVICE_FRAME
                        | FEATURE_BLOCK_CACHE
                        | FEATURE_PRESENCE
                        | FEATURE_STATUS_CACHE)
                        .to_le_bytes()[2],
                ],
            ),
            (REQUEST, FIRMWARE_BUILD) if self.body.is_empty() => {
                self.response(self.method, &FIRMWARE_INFO)
            }
            (UPDATE, ENTER_FIRMWARE_UPDATE) if self.body.is_empty() => {
                if busy {
                    self.error(BridgeError::Busy)
                } else {
                    let mut reply = self.response(self.method, &[]);
                    reply.after_drain = AfterDrain::EnterRom;
                    reply
                }
            }
            (_, BRIDGE_CAPABILITIES | FIRMWARE_BUILD | ENTER_FIRMWARE_UPDATE) => {
                self.error(BridgeError::InvalidRequest)
            }
            _ => return None,
        };
        Some(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_body_is_not_returned_as_a_truncated_success() {
        let call = Call {
            service: REQUEST,
            method: FIRMWARE_BUILD,
            body: &[],
        };
        let reply = call.ok(&[0; MAX_REPLY_BYTES - HEADER_BYTES + 1]);
        assert_eq!(
            reply.payload(),
            call.error(BridgeError::InvalidRequest).payload()
        );
    }

    #[test]
    fn only_exact_idle_update_may_enter_rom() {
        let method = ENTER_FIRMWARE_UPDATE.to_le_bytes();
        for (svc, tail, busy, expected) in [
            (REQUEST, &[][..], false, AfterDrain::Continue),
            (UPDATE, &[0][..], false, AfterDrain::Continue),
            (UPDATE, &[], true, AfterDrain::Continue),
            (UPDATE, &[], false, AfterDrain::EnterRom),
        ] {
            let reply = Call {
                service: svc,
                method: ENTER_FIRMWARE_UPDATE,
                body: tail,
            }
            .management(false, busy)
            .unwrap();
            assert_eq!(reply.after_drain, expected);
            if expected == AfterDrain::Continue {
                assert_eq!(&reply.payload()[1..5], &BRIDGE_ERROR.to_le_bytes());
                assert_eq!(&reply.payload()[5..9], &method);
                assert_eq!(reply.payload()[9], if busy { 1 } else { 2 });
            } else {
                assert_eq!(reply.payload(), &[3, 5, 0xf0, 0x4b, 0x54]);
            }
        }
    }

    #[test]
    fn no_response_to_reports_short_headers_or_unrelated_packet_types() {
        for (kind, data) in [
            (TRPC, &[2, 0, 0, 0, 0][..]),
            (TRPC, &[3, 0, 0, 0, 0]),
            (TRPC, &[4, 0, 0, 0, 0]),
            (TRPC, &[1, 0, 0, 0]),
            (1, &[1, 0, 0, 0, 0]),
        ] {
            assert!(Call::parse(Packet { kind, data }).is_none());
        }
    }
}
