//! Cache admission runs only in the foreground. Every reclaim step either
//! frees bytes or consumes a distinct directory slot; never wait for bus I/O.
use super::{Cache, Endpoint, SLOTS, TOMBSTONE, status::Priority, storage::HEADER};
use crate::device_pool::{BYTES, ROW};
use crate::diagnostics::traffic::Traffic;
use crate::inventory::{AddressMove, Device, Observation};
use crate::tn4::{block, tx::Outcome};

// Stock inventory is indexed by connector and wire node. The other
// regions, including presence, are reclaimable under hard pressure.
const _: () = assert!(
    crate::inventory::SLOTS * size_of::<Device>()
        + ROW
        + crate::device_pool::PEER
        + HEADER
        + super::MAX_DATA
        + super::StatusCache::MAX_ROW
        < BYTES
);

impl Cache<'_> {
    pub(super) fn refill_ready(&self) -> bool {
        self.store.pool().free() >= HEADER + super::MAX_DATA
    }

    /// Discard individual observations without reporting a live peer as gone.
    /// Prefer suspect rows and retain identity, needed for subsequent repair.
    fn evict_blocks(&mut self, bytes: usize, keep: Option<usize>, limit: Priority) -> usize {
        self.state.presence.need_space();
        let mut freed = 0;
        let mut count = 0;
        let start = usize::from(self.state.victim);
        'classes: for class in [
            Priority::Suspect,
            Priority::Configuration,
            Priority::Identity,
        ] {
            if class > limit {
                break;
            }
            let mut cursor = start;
            let mut stop = SLOTS;
            loop {
                let Some(i) = self.store.next(cursor).filter(|i| *i < stop) else {
                    if stop != SLOTS || start == 0 {
                        break;
                    }
                    cursor = 0;
                    stop = start;
                    continue;
                };
                cursor = i + 1;
                let k = self.store.key(i);
                if k.route <= TOMBSTONE || keep == Some(i) {
                    continue;
                }
                let priority = if k.block == [block::DEVICE_INFO, 0] {
                    Priority::Identity
                } else if self.store.trusted(i) {
                    Priority::Configuration
                } else {
                    Priority::Suspect
                };
                if priority != class {
                    continue;
                }
                let size = HEADER + self.store.value_len(i);
                self.state
                    .presence
                    .incomplete(self.store.pool_mut(), k.endpoint());
                self.remember_displaced(k);
                self.invalidate_probe(k.endpoint());
                self.state.changes.changed(i, true);
                self.store.retire(i);
                count += 1;
                freed += size;
                self.state.victim = ((i + 1) % SLOTS) as u16;
                if freed >= bytes {
                    break 'classes;
                }
            }
        }
        if count != 0 {
            self.store.reclaim();
            self.state.used -= count;
        }
        self.state.presence.reclaimed(count);
        freed
    }

    pub(super) fn make_room(&mut self, bytes: usize, route: Option<[u8; 3]>) -> Option<()> {
        // Inventory admission can precede heard(), even for the oldest peer.
        let owner =
            route.map(|[port, subnet, node]| self.routes.resolve(Endpoint::at(port, subnet, node)));
        self.reserve(bytes, None, owner)
    }

    pub(super) fn reserve(
        &mut self,
        bytes: usize,
        keep: Option<usize>,
        owner: Option<Endpoint>,
    ) -> Option<()> {
        // Reclaim only for an admissible wire record, never for a bogus
        // length. Every pass must reduce the outstanding deficit.
        if bytes > super::StatusCache::MAX_ROW {
            return None;
        }
        let mut previous_deficit = usize::MAX;
        while self.store.pool().free() < bytes {
            let missing = bytes - self.store.pool().free();
            if missing >= previous_deficit {
                return None;
            }
            previous_deficit = missing;
            self.state.presence.need_space();
            if self.store.inventory.traffic.reclaim_unowned() {
                continue;
            }
            let sample = self.status_victim();
            let limit = sample.map_or(Priority::Identity, |(priority, _)| priority);
            if self.evict_blocks(missing, keep, limit) >= missing {
                break;
            }
            if let Some((_, i)) = sample {
                self.evict_sample(i)?;
                continue;
            }
            // Only owned routes and presence records remain. Retire the
            // oldest other owner and its counters as one membership change.
            if let Some(path) = self.state.presence.oldest(self.store.pool(), owner) {
                self.evict_peer(path);
            } else if !self.store.inventory.traffic.reclaim_route() {
                return None;
            }
        }
        Some(())
    }

    fn reserve_counter(&mut self, path: Option<[u8; 3]>) {
        if let Some(path) = path
            && self.store.inventory.traffic.index(path).is_none()
        {
            self.make_room(ROW, Some(path));
        }
    }

    pub fn received(&mut self, port: usize, body: &[u8]) {
        if self.store.pool().free() < ROW {
            self.reserve_counter(Traffic::source(port, body));
        }
        self.store.inventory.traffic.received(port, body);
    }

    pub fn transmitted(&mut self, port: usize, body: &[u8], outcome: Outcome) {
        if self.store.pool().free() < ROW {
            self.reserve_counter(Traffic::target(port, body));
        }
        self.store
            .inventory
            .traffic
            .transmitted(port, body, outcome);
    }

    pub fn observe_inventory(
        &mut self,
        port: usize,
        frame: &[u8],
        seconds: u32,
    ) -> Option<AddressMove> {
        let mut event = self.store.inventory.observe(port, frame, seconds)?;
        if matches!(event, Observation::NeedSpace) {
            // The decoder requests space before mutating any device. Retry
            // this local observation once, never a bus transaction.
            self.make_room(size_of::<Device>(), Traffic::source(port, frame))?;
            event = self.store.inventory.observe(port, frame, seconds)?;
        }
        match event {
            Observation::Moved(moved) => Some(moved),
            Observation::NeedSpace => None,
        }
    }
}
