//! Normal-mode gateway identification and optional update management.
//! Device methods belong to the tN4 dispatcher, not to this layer.
use crate::tpck::{Packet, TRPC};
pub mod method;
pub(crate) mod subscriptions;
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
const BRIDGE_VERSION: u8 = 8;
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
const FEATURE_CLIENT_PRESENCE: u32 = 1 << 20;
const FEATURE_UPDATE_SESSION: u32 = 1 << 21;
const FEATURE_ADDITIVE_SUBSCRIPTIONS: u32 = 1 << 22;
const FEATURE_NORMAL_SUBSCRIPTIONS: u32 = 1 << 23;
const FEATURE_NORMAL_OPERATIONS: u32 = 1 << 24;
const UPDATE_ACQUIRE: u8 = 1;
const UPDATE_COMPLETE: u8 = 2;
const UPDATE_BUSY: u8 = 3;
const CLIENT_JOIN: u8 = 1;
const CLIENT_PRESENT: u8 = 2;
const CLIENT_LEAVE: u8 = 3;
const MAX_CLIENT_VERSION: usize = 19;
const HEADER_BYTES: usize = 1 + size_of::<u32>();
const ERROR_BYTES: usize = size_of::<u32>() + 1;
const IMAGE_MAGIC: &[u8; 8] = b"TEKMARFW";
const GIT_REVISION_BYTES: usize = 40;
const IMAGE_INFO_BYTES: usize = IMAGE_MAGIC.len() + 2 * size_of::<u16>() + GIT_REVISION_BYTES;
pub const MAX_REPLY_BYTES: usize = HEADER_BYTES + crate::block_cache::StatusCache::MAX_ROW;
// Even a Normal service frame (port and maximum tN4 body) fits a rejection.
const _: () = assert!(HEADER_BYTES + ERROR_BYTES + 1 + crate::tn4::MAX_BYTES <= MAX_REPLY_BYTES);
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
        let mut body = [0; ERROR_BYTES];
        body[..4].copy_from_slice(&self.method.to_le_bytes());
        body[4] = reason as u8;
        let mut reply = self.response(BRIDGE_ERROR, &body);
        // Several hosts may see the same reply. Echo the admission key even
        // on Busy. Never truncate a malformed, oversized key into a valid one.
        if matches!(
            self.method,
            NORMAL_IDENTITY
                | NORMAL_BLOCK_READ
                | NORMAL_STATUS_READ
                | NORMAL_BLOCK_EDIT
                | NORMAL_ANNOUNCE
                | NORMAL_DISCOVER
                | NORMAL_STAGE_COMMAND
                | NORMAL_SERVICE_FRAME
        ) && !reply.append(self.body)
        {
            return self.response(BRIDGE_ERROR, &body);
        }
        reply
    }

    pub fn requests_rom(&self) -> bool {
        self.service == UPDATE
            && match self.method {
                ENTER_FIRMWARE_UPDATE => self.body.is_empty(),
                UPDATE_SESSION => self.update_owner(UPDATE_ACQUIRE).is_some(),
                _ => false,
            }
    }

    fn update_owner(&self, phase: u8) -> Option<&[u8; 8]> {
        let (action, rest) = self.body.split_first()?;
        let owner: &[u8; 8] = rest.try_into().ok()?;
        (*action == phase && *owner != [0; 8]).then_some(owner)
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
                        | FEATURE_STATUS_CACHE
                        | FEATURE_CLIENT_PRESENCE
                        | FEATURE_UPDATE_SESSION
                        | FEATURE_ADDITIVE_SUBSCRIPTIONS
                        | FEATURE_NORMAL_SUBSCRIPTIONS)
                        .to_le_bytes()[2],
                    FEATURE_NORMAL_OPERATIONS.to_le_bytes()[3],
                ],
            ),
            (REQUEST, FIRMWARE_BUILD) if self.body.is_empty() => {
                self.response(self.method, &FIRMWARE_INFO)
            }
            (_, CLIENT_PRESENCE) if raw => self.error(BridgeError::WrongMode),
            (UPDATE, CLIENT_PRESENCE) if valid_announcement(self.body) => {
                // Every listener sees the same report, including the sender.
                Reply::report(CLIENT_PRESENCE, self.body)
            }
            (_, CLIENT_PRESENCE) => self.error(BridgeError::InvalidRequest),
            (UPDATE, UPDATE_SESSION) if self.update_owner(UPDATE_COMPLETE).is_some() => {
                self.ok(self.body)
            }
            _ if self.requests_rom() => {
                if busy {
                    if let Some(owner) = self.update_owner(UPDATE_ACQUIRE) {
                        let mut status = [UPDATE_BUSY; 9];
                        status[1..].copy_from_slice(owner);
                        return Some(self.ok(&status));
                    }
                    return Some(self.error(BridgeError::Busy));
                }
                // The reboot boundary stops command dispatch before this
                // grant is drained. A second owner cannot receive a grant.
                let mut reply = self.ok(self.body);
                reply.after_drain = AfterDrain::EnterRom;
                reply
            }
            (_, BRIDGE_CAPABILITIES | FIRMWARE_BUILD | ENTER_FIRMWARE_UPDATE | UPDATE_SESSION) => {
                self.error(BridgeError::InvalidRequest)
            }
            _ => return None,
        };
        Some(reply)
    }
}

fn valid_announcement(body: &[u8]) -> bool {
    let [
        kind @ (CLIENT_JOIN | CLIENT_PRESENT | CLIENT_LEAVE),
        role,
        tail @ ..,
    ] = body
    else {
        return false;
    };
    let Some((id, tail)) = tail.split_first_chunk::<8>() else {
        return false;
    };
    let Some((streams, version)) = tail.split_first_chunk::<3>() else {
        return false;
    };
    *role != 0
        && *id != [0; 8]
        && subscriptions::valid(*streams)
        && (*kind != CLIENT_LEAVE || *streams == [0; 3])
        && (1..=MAX_CLIENT_VERSION).contains(&version.len())
        && version.iter().all(u8::is_ascii_graphic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_rejections_echo_the_exact_key_without_truncation() {
        let reject = |method, body: &[u8]| {
            Call {
                service: REQUEST,
                method,
                body,
            }
            .error(BridgeError::Busy)
        };
        let key = [3, 0x12, 8];
        assert_eq!(
            reject(NORMAL_IDENTITY, &key).payload(),
            &[4, 6, 0xf0, 0x4b, 0x54, 13, 0xf0, 0x4b, 0x54, 1, 3, 0x12, 8]
        );
        let longest = [0x35; 1 + crate::tn4::MAX_BYTES];
        assert_eq!(
            &reject(NORMAL_SERVICE_FRAME, &longest).payload()[10..],
            &longest
        );
        assert_eq!(
            reject(NORMAL_BLOCK_READ, &[0; MAX_REPLY_BYTES])
                .payload()
                .len(),
            10
        );
        assert_eq!(reject(SET_BRIDGE_MODE, &key).payload().len(), 10);
    }

    #[test]
    fn client_presence_is_one_normal_report_without_mode_or_bus_changes() {
        let relay = |service, body: &[u8], raw| {
            Call {
                service,
                method: CLIENT_PRESENCE,
                body,
            }
            .management(raw, true)
            .unwrap()
        };
        let mut body = *b"\x01\x02abcdefgh\0\0\x001.0";
        for kind in [1, 2, 3] {
            body[0] = kind;
            let report = relay(UPDATE, &body, false);
            assert_eq!(&report.payload()[..5], &[2, 0x1a, 0xf0, 0x4b, 0x54]);
            assert_eq!(&report.payload()[5..], &body);
            assert_eq!(report.after_drain, AfterDrain::Continue);
        }
        let error = |reason| [3, 6, 0xf0, 0x4b, 0x54, 0x1a, 0xf0, 0x4b, 0x54, reason];
        assert_eq!(relay(UPDATE, &body, true).payload(), error(3));
        assert_eq!(relay(REQUEST, &body, false).payload()[5..], error(2)[5..]);
        for invalid in [
            &body[..13],
            b"\x01\x01abcdefgh\x20\0\0v",
            b"\x01\x01abcdefgh\0\x80\0v",
            b"\x03\x01abcdefgh\x01\0\0v",
            b"\x04\x01abcdefgh1",
            b"\x01\x00abcdefgh1",
            b"\x01\x01abcdefgh\n",
            b"\x01\x01\0\0\0\0\0\0\0\x001",
            &[1; 33],
        ] {
            assert_eq!(relay(UPDATE, invalid, false).payload(), error(2));
        }
    }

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
    fn only_the_granted_session_enters_rom() {
        let request = |body: &[u8], busy| {
            Call {
                service: UPDATE,
                method: UPDATE_SESSION,
                body,
            }
            .management(false, busy)
            .unwrap()
        };
        let busy = request(b"\x01abcdefgh", true);
        assert_eq!(busy.after_drain, AfterDrain::Continue);
        assert_eq!(busy.payload(), b"\x03\x1b\xf0KT\x03abcdefgh");
        let grant = request(b"\x01abcdefgh", false);
        assert_eq!(grant.after_drain, AfterDrain::EnterRom);
        assert_eq!(grant.payload(), b"\x03\x1b\xf0KT\x01abcdefgh");
        let done = request(b"\x02abcdefgh", true);
        assert_eq!(done.after_drain, AfterDrain::Continue);
        assert_eq!(done.payload(), b"\x03\x1b\xf0KT\x02abcdefgh");
        for body in [
            &[1u8][..],
            &[0; 9],
            b"\x01\0\0\0\0\0\0\0\0",
            &[3; 9],
            &[1; 10],
        ] {
            let reply = request(body, false);
            assert_eq!(reply.after_drain, AfterDrain::Continue);
            assert_eq!(reply.payload()[1..5], BRIDGE_ERROR.to_le_bytes());
        }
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
