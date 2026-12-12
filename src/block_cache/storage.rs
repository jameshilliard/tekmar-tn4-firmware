//! Stable hash slots, with exact wire values packed in slot order.
use super::{Key, SLOTS, TOMBSTONE, TRUSTED};
const LENGTH: u8 = 0x3f;
const NEEDS_WALK: u8 = 0x40; // identity rows only
const _: () = assert!(super::MAX_DATA <= LENGTH as usize);

const GROUP: usize = 16;
const GROUPS: usize = SLOTS / GROUP;
const _: () = assert!(SLOTS.is_multiple_of(GROUP));

pub struct Values {
    masks: [u8; SLOTS],
}

impl Values {
    pub const EMPTY: Self = Self { masks: [0; SLOTS] };
}

pub struct Layout {
    flags: [u8; SLOTS],
    // Cumulative payload bytes through each group, including empty slots.
    ends: [u16; GROUPS],
}

impl Layout {
    pub const EMPTY: Self = Self {
        flags: [0; SLOTS],
        ends: [0; GROUPS],
    };
    fn offset(&self, i: usize) -> Option<usize> {
        let group = i / GROUP;
        let base = group
            .checked_sub(1)
            .and_then(|g| self.ends.get(g))
            .copied()
            .unwrap_or(0);
        Some(
            usize::from(base)
                + self
                    .flags
                    .get(group * GROUP..i)?
                    .iter()
                    .map(|f| usize::from(f & LENGTH))
                    .sum::<usize>(),
        )
    }
}

pub struct Store<'a> {
    pub keys: &'a mut [Key; SLOTS],
    pub values: &'a mut Values,
    pub layout: &'a mut Layout,
    pub traffic: &'a mut crate::diagnostics::traffic::Traffic,
}

impl Store<'_> {
    pub(super) fn payload_used(&self) -> u16 {
        self.layout.ends[GROUPS - 1]
    }
    pub(super) fn locate(&self, key: Key) -> Option<usize> {
        let mut at = key.hash();
        let mut vacant = None;
        for _ in 0..SLOTS {
            let old = *self.keys.get(at)?;
            if old == key {
                return Some(at);
            }
            if old.route == 0 {
                return vacant.or(Some(at));
            }
            if old.route == TOMBSTONE && vacant.is_none() {
                vacant = Some(at);
            }
            at = (at + 1) % SLOTS;
        }
        vacant
    }

    pub(super) fn value(&self, i: usize) -> Option<(u8, &[u8], bool)> {
        let flags = *self.layout.flags.get(i)?;
        let start = self.layout.offset(i)?;
        Some((
            *self.values.masks.get(i)?,
            self.traffic
                .pool
                .payload()
                .get(start..)?
                .get(..usize::from(flags & LENGTH))?,
            flags & TRUSTED != 0,
        ))
    }

    pub(super) fn trust(&mut self, i: usize, trusted: bool) {
        if let Some(f) = self.layout.flags.get_mut(i) {
            *f = (*f & !TRUSTED) | if trusted { TRUSTED } else { 0 };
        }
    }
    pub(super) fn trusted(&self, i: usize) -> bool {
        self.layout.flags.get(i).is_some_and(|f| f & TRUSTED != 0)
    }

    pub(super) fn needs_walk(&self, i: usize) -> bool {
        self.layout
            .flags
            .get(i)
            .is_some_and(|f| f & NEEDS_WALK != 0)
    }

    pub(super) fn walk_flag(&mut self, i: usize, needed: bool) {
        if let Some(f) = self.layout.flags.get_mut(i) {
            *f = (*f & !NEEDS_WALK) | if needed { NEEDS_WALK } else { 0 };
        }
    }

    // Validate both ends before memmove; source and destination may overlap.
    fn slide(&mut self, from: usize, to: usize, count: usize) {
        let bytes = self.traffic.pool.payload_mut();
        if from != to
            && count != 0
            && from <= bytes.len()
            && to <= bytes.len()
            && count <= bytes.len() - from
            && count <= bytes.len() - to
        {
            let base = bytes.as_mut_ptr();
            // SAFETY: both count-byte ranges were checked against this one array.
            // ptr::copy, unlike copy_nonoverlapping, permits shifting within it.
            unsafe { core::ptr::copy(base.add(from), base.add(to), count) };
        }
    }

    pub(super) fn put(&mut self, i: usize, key: Key, mask: u8, data: &[u8]) -> Option<()> {
        let flags = *self.layout.flags.get(i)?;
        let old = usize::from(flags & LENGTH);
        let start = self.layout.offset(i)?;
        let used = usize::from(*self.layout.ends.last()?);
        let end = start + old;
        if used - old + data.len() > self.traffic.pool.capacity() {
            return None;
        }
        if data.len() != old {
            self.slide(end, start + data.len(), used - end);
            for n in self.layout.ends.get_mut(i / GROUP..)? {
                *n = *n - old as u16 + data.len() as u16;
            }
        }
        self.traffic
            .pool
            .payload_mut()
            .get_mut(start..)?
            .get_mut(..data.len())?
            .copy_from_slice(data);
        *self.keys.get_mut(i)? = key;
        self.traffic.pool.used = self.payload_used();
        *self.values.masks.get_mut(i)? = mask;
        *self.layout.flags.get_mut(i)? = data.len() as u8 | TRUSTED | (flags & NEEDS_WALK);
        Some(())
    }

    pub(super) fn retire(&mut self, i: usize) {
        if let Some(k) = self.keys.get_mut(i) {
            k.route = TOMBSTONE;
        }
    }

    /// Reclaim all newly retired ranges in one pass without renumbering live slots.
    pub(super) fn reclaim(&mut self) {
        let (mut src, mut dst) = (0, 0);
        for i in 0..SLOTS {
            let count = usize::from(self.layout.flags[i] & LENGTH);
            if self.keys[i].route <= TOMBSTONE {
                self.layout.flags[i] = 0;
            } else {
                self.slide(src, dst, count);
                dst += count;
            }
            src += count;
            if (i + 1).is_multiple_of(GROUP) {
                self.layout.ends[i / GROUP] = dst as u16;
            }
        }
        self.traffic.pool.used = self.payload_used();
    }

    pub(super) fn clear(&mut self) {
        self.keys.fill(Key::EMPTY);
        self.layout.flags.fill(0);
        self.layout.ends.fill(0);
        self.traffic.pool.used = 0;
    }
}
