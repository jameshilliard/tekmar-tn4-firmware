//! Boot-lifetime port totals and per-route counts owned by cached devices.
use super::pack;
use crate::device_pool::{DevicePool, ROUTES};
use crate::tn4::{self, HEADER_BYTES, LAST_PORT, NODE_MASK, PORT_COUNT, message, tx::Outcome};
use crate::trpc::{BridgeError, Call, Reply};

const COUNT_BYTES: usize = 4 * size_of::<u32>();
type Path = [u8; 3];

// Counter order in each packed route row and the tRPC reply.
enum Field {
    Rx,
    Ack,
    NoAck,
    Failed,
}

#[derive(Clone, Copy, Default)]
struct Counts {
    rx: u32,
    ack: u32,
    no_ack: u32,
    failed: u32,
}

impl Counts {
    const ZERO: Self = Self {
        rx: 0,
        ack: 0,
        no_ack: 0,
        failed: 0,
    };
    fn tx(&mut self, outcome: Outcome) -> Field {
        let (n, field) = match outcome {
            Outcome::Ack => (&mut self.ack, Field::Ack),
            Outcome::NoAck => (&mut self.no_ack, Field::NoAck),
            _ => (&mut self.failed, Field::Failed),
        };
        *n = n.saturating_add(1);
        field
    }
    fn wire(self) -> [u8; COUNT_BYTES] {
        pack(&[[self.rx, self.ack, self.no_ack, self.failed]
            .map(u32::to_le_bytes)
            .as_flattened()])
    }
}

#[derive(Clone, Copy)]
struct Port {
    counts: Counts,
    invalid: u32,
    rx_untracked: u32,
    tx_unattributed: u32,
}

pub struct Traffic {
    ports: [Port; PORT_COUNT],
    pub(crate) pool: DevicePool,
}

impl Traffic {
    pub const EMPTY: Self = Self {
        ports: [Port {
            counts: Counts::ZERO,
            invalid: 0,
            rx_untracked: 0,
            tx_unattributed: 0,
        }; PORT_COUNT],
        pool: DevicePool::EMPTY,
    };

    pub(crate) fn index(&self, path: Path) -> Option<usize> {
        self.pool.rows().position(|r| r.starts_with(&path))
    }

    fn counts(&self, i: usize) -> Option<&[u8; COUNT_BYTES]> {
        self.pool.rows().nth(i)?.last_chunk()
    }

    // Physical addresses stay separate even after a confirmed alias merge.
    // Row byte 3 marks a route protected by the Normal presence directory.
    pub(crate) fn retire(&mut self, matches: impl Fn(Path) -> bool) {
        for i in (0..self.pool.len()).rev() {
            let path = self
                .pool
                .rows()
                .nth(i)
                .and_then(|r| r.first_chunk())
                .copied();
            if path.is_some_and(&matches) {
                self.pool.remove(i);
            }
        }
    }

    pub(crate) fn detach(&mut self) {
        for i in 0..self.pool.len() {
            if let Some(flag) = self.pool.row_mut(i).and_then(|r| r.get_mut(3)) {
                *flag = 0;
            }
        }
    }

    pub(crate) fn reclaim_unowned(&mut self) -> bool {
        let index = self.pool.rows().position(|r| r.get(3) == Some(&0));
        if let Some(i) = index {
            self.pool.remove(i);
            return true;
        }
        false
    }

    pub(crate) fn reclaim_route(&mut self) -> bool {
        let Some(last) = self.pool.len().checked_sub(1) else {
            return false;
        };
        self.pool.remove(last);
        true
    }

    pub(crate) fn claim(&mut self, path: Path) -> bool {
        let index = self
            .index(path)
            .or_else(|| self.pool.push(path))
            .or_else(|| {
                self.reclaim_unowned()
                    .then(|| self.pool.push(path))
                    .flatten()
            });
        let Some(flag) = index
            .and_then(|i| self.pool.row_mut(i))
            .and_then(|r| r.get_mut(3))
        else {
            return false;
        };
        *flag = 1;
        true
    }

    fn increment(&mut self, path: Path, field: Field) -> bool {
        let Some(i) = self.index(path).or_else(|| self.pool.push(path)) else {
            return false;
        };
        let Some(word) = self
            .pool
            .row_mut(i)
            .and_then(|row| row.get_mut(4..))
            .and_then(|counts| counts.as_chunks_mut::<4>().0.get_mut(field as usize))
        else {
            return false;
        };
        *word = u32::from_le_bytes(*word).saturating_add(1).to_le_bytes();
        true
    }

    pub(crate) fn source(port: usize, body: &[u8]) -> Option<Path> {
        let h = header(body)?;
        Some([
            port as u8,
            (h >> tn4::SUBNET_SHIFT) as u8,
            (h >> tn4::NODE_SHIFT) as u8 & NODE_MASK,
        ])
    }

    pub(crate) fn target(port: usize, body: &[u8]) -> Option<Path> {
        let [s, n] = destination(body)?;
        Some([port as u8, s, n])
    }

    pub(crate) fn received(&mut self, port: usize, body: &[u8]) {
        let Some(slot) = self.ports.get_mut(port) else {
            return;
        };
        slot.counts.rx = slot.counts.rx.saturating_add(1);
        let path = Self::source(port, body);
        if !path.is_some_and(|p| self.increment(p, Field::Rx))
            && let Some(slot) = self.ports.get_mut(port)
        {
            slot.rx_untracked = slot.rx_untracked.saturating_add(1);
        }
    }
    pub fn invalid(&mut self, port: usize) {
        if let Some(slot) = self.ports.get_mut(port) {
            slot.invalid = slot.invalid.saturating_add(1);
        }
    }
    pub(crate) fn transmitted(&mut self, port: usize, body: &[u8], outcome: Outcome) {
        let Some(slot) = self.ports.get_mut(port) else {
            return;
        };
        let field = slot.counts.tx(outcome);
        if !Self::target(port, body).is_some_and(|path| self.increment(path, field))
            && let Some(slot) = self.ports.get_mut(port)
        {
            slot.tx_unattributed = slot.tx_unattributed.saturating_add(1);
        }
    }

    pub fn read(&self, call: &Call<'_>) -> Reply {
        match call.body {
            [] => call.ok(&pack::<8>(&[
                &(ROUTES as u16).to_le_bytes(),
                &(self.pool.len() as u16).to_le_bytes(),
                &self.pool.generation.to_le_bytes(),
            ])),
            [p @ 0..=LAST_PORT] => {
                let Some(port) = self.ports.get(usize::from(*p)) else {
                    return call.error(BridgeError::InvalidRequest);
                };
                call.ok(&pack::<29>(&[
                    &[*p],
                    &port.counts.wire(),
                    &port.invalid.to_le_bytes(),
                    &port.rx_untracked.to_le_bytes(),
                    &port.tx_unattributed.to_le_bytes(),
                ]))
            }
            [lo, hi] => {
                let index = u16::from_le_bytes([*lo, *hi]);
                let Some(row) = self.pool.rows().nth(usize::from(index)) else {
                    return call.ok(call.body);
                };
                let Some((path, body)) = row.split_first_chunk::<4>() else {
                    return call.error(BridgeError::InvalidRequest);
                };
                call.ok(&pack::<21>(&[call.body, &path[..3], body]))
            }
            &[port @ 0..=LAST_PORT, subnet, node @ 0..=NODE_MASK] => {
                let counts = self
                    .index([port, subnet, node])
                    .and_then(|i| self.counts(i));
                call.ok(&pack::<20>(&[
                    call.body,
                    &[u8::from(counts.is_some())],
                    counts.unwrap_or(&[0; COUNT_BYTES]),
                ]))
            }
            _ => call.error(BridgeError::InvalidRequest),
        }
    }
}

fn header(body: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(
        body.get(..HEADER_BYTES)?.try_into().ok()?,
    ))
}
fn destination(body: &[u8]) -> Option<[u8; 2]> {
    message::single_destination(
        (header(body)? >> tn4::MESSAGE_SHIFT) & tn4::MESSAGE_MASK,
        &body[HEADER_BYTES..],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn route(t: &Traffic, path: Path) -> Counts {
        let bytes = *t.counts(t.index(path).unwrap()).unwrap();
        let [rx, ack, no_ack, failed] =
            core::array::from_fn(|i| u32::from_le_bytes(bytes.as_chunks::<4>().0[i]));
        Counts {
            rx,
            ack,
            no_ack,
            failed,
        }
    }

    #[test]
    fn stage_target_accounting_uses_three_mask_octets_not_the_sender() {
        let mut t = Traffic::EMPTY;
        for id in [0x35f, 0x397, 0x39f, 0x3a7, 0x3af, 0x3b7, 0x3bf] {
            let mut body = [0, 0, 0, 0, 0xab, 0x83, 0, 0, 0x80];
            body[..4].copy_from_slice(&(id << 20 | 0x4001_26c5u32).to_be_bytes());
            t.transmitted(1, &body, Outcome::NoAck);
            body[6] = 1; // nodes 1 and 24, no individual link outcome
            t.transmitted(1, &body, Outcome::Ack);
            body[8] = 0;
            t.transmitted(1, &body, Outcome::ArbitrationLost);
            body[6] = 0;
            t.transmitted(1, &body, Outcome::Ack);
            assert_eq!(destination(&body[..8]), None);
        }
        assert_eq!(t.pool.len(), 2);
        assert_eq!(route(&t, [1, 0xab, 24]).no_ack, 7);
        assert_eq!(route(&t, [1, 0xab, 1]).failed, 7);
        assert_eq!(t.ports[1].tx_unattributed, 14);
        assert_eq!(t.ports[1].counts.ack, 14);
        assert_eq!(
            message::single_destination(0x2d7, &[0, 0, 9, 0, 0, 0, 0xc0]),
            Some([9, 31])
        );
        assert_eq!(
            message::single_destination(0x2d7, &[0, 0, 9, 0, 0, 0, 0x80]),
            None
        );
        assert_eq!(message::single_destination(0x367, &[9, 0, 1, 0, 0]), None);
    }
    #[test]
    fn sources_targets_and_unaddressed_frames_stay_distinct() {
        let mut t = Traffic::EMPTY;
        let rx = [0x76, 0xf4, 0x21, 0xc0]; // subnet 0x42, node 7
        let request = [0x6d, 0x70, 0, 7, 0, 0, 0x42, 0x40, 0, 0, 0];
        let update = [0x6d, 0xf0, 0, 4, 0x42, 7, 5, 0];
        t.received(3, &rx);
        t.invalid(3);
        t.transmitted(3, &request, Outcome::Ack);
        t.transmitted(3, &update, Outcome::NoAck);
        t.transmitted(3, &request, Outcome::ArbitrationLost);
        t.transmitted(3, &rx, Outcome::Ack);
        let p = &t.ports[3];
        assert_eq!(
            (
                p.counts.rx,
                p.invalid,
                p.counts.ack,
                p.counts.no_ack,
                p.counts.failed,
                p.tx_unattributed
            ),
            (1, 1, 2, 1, 1, 1)
        );
        let c = route(&t, [3, 0x42, 7]);
        assert_eq!((c.rx, c.ack, c.no_ack, c.failed), (1, 1, 1, 1));
        assert_eq!(t.pool.len(), 1);
    }
    #[test]
    fn ownership_and_swap_removal_preserve_neighbors_and_port_totals() {
        let mut t = Traffic::EMPTY;
        t.received(0, &[0, 0, 0, 64]);
        assert!(t.claim([0, 0, 1]));
        t.received(1, &[0, 0, 0, 64]);
        assert!(t.claim([1, 0, 1]));
        t.received(0, &[0, 0, 0, 128]);
        t.received(0, &[0, 0, 0, 192]);
        assert!(t.claim([0, 0, 3]));
        t.pool.used = (t.pool.capacity() - 1) as u16;
        t.pool.payload_mut().fill(0xa5);
        let generation = t.pool.generation;
        assert!(t.claim([0, 0, 4]));
        assert_eq!(t.pool.generation, generation + 2);
        assert!(t.index([0, 0, 2]).is_none());
        assert_eq!(route(&t, [0, 0, 3]).rx, 1);
        assert!(!t.claim([0, 0, 5]));
        assert!(t.pool.payload().iter().all(|&b| b == 0xa5));
        t.retire(|[_, s, n]| (s, n) == (0, 1));
        assert_eq!(t.pool.len(), 2);
        assert!(t.index([0, 0, 1]).is_none());
        assert!(t.index([1, 0, 1]).is_none());
        assert_eq!(route(&t, [0, 0, 3]).rx, 1);
        assert_eq!(t.ports[0].counts.rx, 3);
        assert_eq!(t.ports[1].counts.rx, 1);
    }

    #[test]
    fn full_registry_keeps_existing_counts_and_never_wraps() {
        let mut t = Traffic::EMPTY;
        for i in 0..ROUTES {
            assert!(t.claim([0, i as u8, 1 + (i / 256) as u8]));
        }
        assert!(!t.claim([1, 0, 1]));
        t.received(1, &[0, 0, 0, 0]);
        assert_eq!(t.ports[1].rx_untracked, 1);
        let near_limit = u32::MAX - 1;
        let counts = Counts {
            rx: near_limit,
            ack: near_limit,
            no_ack: near_limit,
            failed: near_limit,
        };
        t.pool.row_mut(0).unwrap()[4..].copy_from_slice(&counts.wire());
        t.ports[0] = Port {
            counts,
            invalid: near_limit,
            rx_untracked: near_limit,
            tx_unattributed: near_limit,
        };
        let update = [0x6d, 0xf0, 0, 4, 0, 1, 5, 0]; // single target: 0:1
        for _ in 0..2 {
            t.received(0, &[0, 0, 0, 64]); // registered
            t.received(0, &[0, 0, 7, 192]); // node 31 is not in the registry
            t.invalid(0);
            for outcome in [Outcome::Ack, Outcome::NoAck, Outcome::ArbitrationLost] {
                t.transmitted(0, &update, outcome);
            }
            t.transmitted(0, &[0, 0, 0, 0], Outcome::NoAck); // no single target
        }
        let p = &t.ports[0];
        assert_eq!(p.counts.wire(), [0xff; COUNT_BYTES]);
        assert_eq!(
            [p.invalid, p.rx_untracked, p.tx_unattributed],
            [u32::MAX; 3]
        );
        assert_eq!(route(&t, [0, 0, 1]).wire(), [0xff; COUNT_BYTES]);
        assert_eq!(t.pool.len(), ROUTES);
    }
}
