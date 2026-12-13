//! Slot changes are ordered independently for the two UART subscriptions.
//! A removal carries its own generation even when the slot is already reused.
use crate::trpc::Reply;

const RETIRED: u16 = 1 << 15;
const REMOVE: u8 = 4;
const RESYNC: u8 = 3;
const _: () = assert!(super::SLOTS < RETIRED as usize);

pub(super) struct Changes {
    pub generation: u32,
    pub subscribed: bool,
    pub resync: bool,
    pending: heapless::Deque<u16, 24>,
}

impl Changes {
    pub const EMPTY: Self = Self {
        generation: 0,
        subscribed: false,
        resync: false,
        pending: heapless::Deque::new(),
    };

    pub fn subscribe(&mut self, on: bool) {
        self.subscribed = on;
        if !on {
            self.lost();
        }
    }

    pub fn lost(&mut self) {
        self.resync = self.subscribed;
        self.pending.clear();
    }

    pub fn invalidated(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.lost();
    }

    pub fn changed(&mut self, slot: usize, removed: bool) {
        self.generation = self.generation.wrapping_add(1);
        let slot = slot as u16;
        // Only live rows borrow their bytes from the directory. An unsent
        // update overwritten in place can no longer be reconstructed.
        if self.subscribed
            && !self.resync
            && (self.pending.iter().any(|&i| i == slot)
                || self
                    .pending
                    .push_back(if removed { slot | RETIRED } else { slot })
                    .is_err())
        {
            self.lost();
        }
    }

    #[inline(never)]
    pub fn next(&mut self, method: u32) -> Option<(Reply, Option<(usize, u32)>)> {
        if core::mem::take(&mut self.resync) {
            return Some((Reply::report(method, &[RESYNC]), None));
        }
        let i = self.pending.pop_front()?;
        let generation = self.generation.wrapping_sub(self.pending.len() as u32);
        if i & RETIRED == 0 {
            return Some((
                Reply::report(method, &[super::ROW]),
                Some((usize::from(i), generation)),
            ));
        }
        let mut reply = Reply::report(method, &[REMOVE]);
        reply.append(&(i & !RETIRED).to_le_bytes());
        reply.append(&generation.to_le_bytes());
        Some((reply, None))
    }
}
