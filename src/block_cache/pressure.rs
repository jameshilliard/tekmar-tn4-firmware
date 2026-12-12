//! Cache admission runs only in the foreground. Every reclaim step either
//! frees bytes or consumes a distinct directory slot; never wait for bus I/O.
use super::{Cache, SLOTS, TOMBSTONE};
use crate::device_pool::{BYTES, ROW};
use crate::diagnostics::traffic::Traffic;
use crate::inventory::{AddressMove, Device, Observation};
use crate::tn4::{PORT_COUNT, block, tx::Outcome};

// Even a fully populated inventory, presence directory and every possible
// alias leave room for the largest retained and incoming wire records.
const _: () = {
    let claimed = super::presence::CAPACITY + super::routes::ALIAS_GROUPS * (PORT_COUNT - 1);
    let fixed = crate::inventory::SLOTS * size_of::<Device>() + claimed * ROW;
    assert!(
        fixed + size_of::<Device>() + ROW + super::MAX_DATA + super::StatusCache::MAX_ROW < BYTES
    );
};

impl Cache<'_> {
    /// Discard individual observations without reporting a live peer as gone.
    /// Prefer suspect rows and retain identity, needed for subsequent repair.
    fn evict_blocks(&mut self, bytes: usize, keep: Option<usize>) -> Option<()> {
        self.state.presence.need_space();
        let mut freed = 0;
        let mut count = 0;
        let start = usize::from(self.state.victim);
        'classes: for class in 0..3 {
            for step in 0..SLOTS {
                let i = (start + step) % SLOTS;
                let k = self.store.keys[i];
                if k.route <= TOMBSTONE || keep == Some(i) {
                    continue;
                }
                let priority = if k.block == [block::DEVICE_INFO, 0] {
                    2
                } else {
                    u8::from(self.store.trusted(i))
                };
                if priority != class {
                    continue;
                }
                let size = self.store.value_len(i);
                if bytes > 0 && size == 0 {
                    continue;
                }
                self.store.retire(i);
                count += 1;
                freed += size;
                self.state.victim = ((i + 1) % SLOTS) as u16;
                if freed >= bytes {
                    break 'classes;
                }
            }
        }
        self.retired(count);
        self.state.presence.reclaimed(count);
        (count > 0 && freed >= bytes).then_some(())
    }

    pub(super) fn block_slot(&mut self, key: super::Key) -> Option<usize> {
        if let Some(i) = self.store.locate(key) {
            return Some(i);
        }
        self.evict_blocks(0, None)?;
        self.store.locate(key)
    }

    pub(super) fn make_room(&mut self, bytes: usize, keep: Option<usize>) -> Option<()> {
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
            if self.store.inventory.traffic.reclaim_unowned() || self.evict_sample() {
                continue;
            }
            if usize::from(self.store.payload_used())
                >= missing + keep.map_or(0, |i| self.store.value_len(i))
            {
                self.evict_blocks(missing, keep)?;
                return (self.store.pool().free() >= bytes).then_some(());
            }
            // Only possible with a pathologically large set of protected routes.
            if !self.store.inventory.traffic.reclaim_route() {
                return None;
            }
        }
        Some(())
    }

    fn reserve_counter(&mut self, path: Option<[u8; 3]>) {
        if let Some(path) = path
            && self.store.inventory.traffic.index(path).is_none()
        {
            self.make_room(ROW, None);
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
            self.make_room(size_of::<Device>(), None)?;
            event = self.store.inventory.observe(port, frame, seconds)?;
        }
        match event {
            Observation::Moved(moved) => Some(moved),
            Observation::NeedSpace => None,
        }
    }
}
