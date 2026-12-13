//! Variable records sorted by stable slot, with one four-byte index per 16 IDs.
use super::{Key, SLOTS, TOMBSTONE, TRUSTED};
use crate::device_pool::{DevicePool, slide};

const LENGTH: u8 = 0x3f;
const NEEDS_WALK: u8 = 0x40;
pub(super) const HEADER: usize = 7; // flags/length, route, subnet, block, instance, mask
const SPILL: u16 = 1 << 15;
pub(super) const GROUP: usize = u16::BITS as usize;
const _: () = {
    assert!(super::MAX_DATA <= LENGTH as usize);
    assert!(crate::device_pool::BYTES < SPILL as usize);
    assert!(SLOTS * HEADER > crate::device_pool::BYTES);
};

// The high bit remembers a hash overflow. Never stop a search at a hole
// left by deletion. An overflow bit costs no space and resets on clear.
#[derive(Clone, Copy)]
pub(super) struct Page {
    bits: u16,
    end: u16,
}
impl Page {
    pub(super) const EMPTY: Self = Self { bits: 0, end: 0 };

    fn start(pages: &[Self], group: usize) -> usize {
        group
            .checked_sub(1)
            .and_then(|i| pages.get(i))
            .map_or(0, |p| usize::from(p.end & !SPILL))
    }

    pub(super) fn occupied(pages: &[Self], i: usize) -> bool {
        pages
            .get(i / GROUP)
            .is_some_and(|p| p.bits & (1 << (i % GROUP)) != 0)
    }

    pub(super) fn vacant(pages: &[Self]) -> Option<usize> {
        pages.iter().enumerate().find_map(|(n, p)| {
            (p.bits != u16::MAX).then_some(n * GROUP + p.bits.trailing_ones() as usize)
        })
    }

    // Cursor walks skip unoccupied pages; a sparse address space should
    // not consume one bus-service slice per possible address.
    #[inline(never)]
    pub(super) fn next(pages: &[Self], start: usize) -> Option<usize> {
        let mut g = start / GROUP;
        let mut mask = u16::MAX << (start % GROUP);
        while let Some(p) = pages.get(g) {
            let bits = p.bits & mask;
            if bits != 0 {
                return Some(g * GROUP + bits.trailing_zeros() as usize);
            }
            g += 1;
            mask = u16::MAX;
        }
        None
    }

    // Both record kinds put the variable byte count in the low six bits.
    #[inline(never)]
    pub(super) fn offset(pages: &[Self], bytes: &[u8], i: usize, header: usize) -> Option<usize> {
        let group = i / GROUP;
        let prior = pages.get(group)?.bits & ((1 << (i % GROUP)) - 1);
        let mut at = Self::start(pages, group);
        for _ in 0..prior.count_ones() {
            at += header + usize::from(*bytes.get(at)? & LENGTH);
        }
        Some(at)
    }

    #[inline(never)]
    pub(super) fn resize(pages: &mut [Self], i: usize, old: usize, new: usize) {
        let Some(tail) = pages.get_mut(i / GROUP..) else {
            return;
        };
        if let Some(page) = tail.first_mut() {
            let bit = 1 << (i % GROUP);
            if new == 0 {
                page.bits &= !bit;
            } else {
                page.bits |= bit;
            }
        }
        if old != new {
            for p in tail {
                p.end = p.end - old as u16 + new as u16;
            }
        }
    }
}

pub struct Layout {
    pages: [Page; SLOTS / GROUP],
}
impl Layout {
    pub const EMPTY: Self = Self {
        pages: [Page::EMPTY; SLOTS / GROUP],
    };
}

pub struct Store<'a> {
    pub layout: &'a mut Layout,
    pub inventory: &'a mut crate::inventory::Inventory,
}

impl Store<'_> {
    pub(super) fn next(&self, start: usize) -> Option<usize> {
        Page::next(&self.layout.pages, start)
    }
    pub(super) fn pool(&self) -> &DevicePool {
        &self.inventory.traffic.pool
    }

    pub(super) fn pool_mut(&mut self) -> &mut DevicePool {
        &mut self.inventory.traffic.pool
    }

    pub(super) fn payload_used(&self) -> u16 {
        self.pool().used
    }

    fn offset(&self, i: usize) -> Option<usize> {
        Page::offset(&self.layout.pages, self.pool().payload(), i, HEADER)
    }

    #[inline(never)]
    fn record(&self, i: usize) -> Option<&[u8]> {
        if !Page::occupied(&self.layout.pages, i) {
            return None;
        }
        self.pool().payload().get(self.offset(i)?..)
    }

    fn decode(row: &[u8]) -> Option<Key> {
        let &[_, route, subnet, lo, hi, instance, _] = row.first_chunk()?;
        Some(Key {
            route,
            subnet,
            block: [lo, hi],
            instance,
        })
    }

    pub(super) fn key(&self, i: usize) -> Key {
        self.record(i).and_then(Self::decode).unwrap_or(Key::EMPTY)
    }

    pub(super) fn retag(&mut self, i: usize, route: u8) {
        if let Some(at) = self.offset(i)
            && let Some(dst) = self.pool_mut().payload_mut().get_mut(at + 1)
        {
            *dst = route;
        }
    }

    #[inline(never)]
    pub(super) fn locate(&self, key: Key) -> Option<usize> {
        let pages = &self.layout.pages;
        let first = key.hash() / GROUP;
        let mut vacant = None;
        for n in 0..pages.len() {
            let group = (first + n) % pages.len();
            let p = pages[group];
            let mut at = Page::start(pages, group);
            let mut mask = p.bits;
            while mask != 0 {
                let data = self.pool().payload().get(at..)?;
                if Self::decode(data)? == key {
                    return Some(group * GROUP + mask.trailing_zeros() as usize);
                }
                at += HEADER + usize::from(data.first()? & LENGTH);
                mask &= mask - 1;
            }
            if p.bits != u16::MAX && vacant.is_none() {
                vacant = Some(group * GROUP + p.bits.trailing_ones() as usize);
            }
            if vacant.is_some() && p.end & SPILL == 0 {
                break;
            }
        }
        vacant
    }

    pub(super) fn value_len(&self, i: usize) -> usize {
        self.record(i)
            .and_then(|r| r.first())
            .map_or(0, |f| usize::from(f & LENGTH))
    }

    pub(super) fn value(&self, i: usize) -> Option<(u8, &[u8], bool)> {
        let (head, data) = self.record(i)?.split_first_chunk::<HEADER>()?;
        Some((
            head[6],
            data.get(..usize::from(head[0] & LENGTH))?,
            head[0] & TRUSTED != 0,
        ))
    }

    fn flag(&mut self, i: usize, bit: u8, set: bool) {
        if Page::occupied(&self.layout.pages, i)
            && let Some(at) = self.offset(i)
            && let Some(f) = self.pool_mut().payload_mut().get_mut(at)
        {
            *f = (*f & !bit) | if set { bit } else { 0 };
        }
    }

    pub(super) fn trust(&mut self, i: usize, trusted: bool) {
        self.flag(i, TRUSTED, trusted);
    }

    pub(super) fn trusted(&self, i: usize) -> bool {
        self.record(i)
            .and_then(|r| r.first())
            .is_some_and(|f| f & TRUSTED != 0)
    }

    pub(super) fn needs_walk(&self, i: usize) -> bool {
        self.record(i)
            .and_then(|r| r.first())
            .is_some_and(|f| f & NEEDS_WALK != 0)
    }

    pub(super) fn walk_flag(&mut self, i: usize, needed: bool) {
        self.flag(i, NEEDS_WALK, needed);
    }

    pub(super) fn put(&mut self, i: usize, key: Key, mask: u8, data: &[u8]) -> Option<()> {
        let start = self.offset(i)?;
        let prev = self.record(i).and_then(|r| r.first()).copied();
        let old = prev.map_or(0, |f| HEADER + usize::from(f & LENGTH));
        let new = HEADER + data.len();
        let used = usize::from(self.payload_used());
        if data.len() > super::MAX_DATA || new > self.pool().free() + old {
            return None;
        }
        if new != old {
            slide(
                self.pool_mut().payload_mut(),
                start + old,
                start + new,
                used - start - old,
            )?;
        }
        let (head, body) = self
            .pool_mut()
            .payload_mut()
            .get_mut(start..)?
            .split_first_chunk_mut::<HEADER>()?;
        *head = [
            data.len() as u8 | TRUSTED | (prev.unwrap_or(0) & NEEDS_WALK),
            key.route,
            key.subnet,
            key.block[0],
            key.block[1],
            key.instance,
            mask,
        ];
        body.get_mut(..data.len())?.copy_from_slice(data);
        let pages = &mut self.layout.pages;
        if old == 0 {
            let mut g = key.hash() / GROUP;
            while g != i / GROUP {
                pages[g].end |= SPILL;
                g = (g + 1) % pages.len();
            }
        }
        Page::resize(pages, i, old, new);
        self.pool_mut().used = (used - old + new) as u16;
        Some(())
    }

    pub(super) fn retire(&mut self, i: usize) {
        self.retag(i, TOMBSTONE);
    }

    // A batch retirement moves each survivor at most once.
    pub(super) fn reclaim(&mut self) {
        let (mut src, mut dst) = (0, 0);
        let bytes = self.inventory.traffic.pool.payload_mut();
        for page in &mut self.layout.pages {
            let mut pending = page.bits;
            while pending != 0 {
                let bit = pending.isolate_lowest_one();
                pending ^= bit;
                let Some(&[flags, route]) = bytes.get(src..).and_then(|s| s.first_chunk()) else {
                    return;
                };
                let size = HEADER + usize::from(flags & LENGTH);
                if route == TOMBSTONE {
                    page.bits &= !bit;
                } else {
                    let _ = slide(bytes, src, dst, size);
                    dst += size;
                }
                src += size;
            }
            page.end = (page.end & SPILL) | dst as u16;
        }
        self.pool_mut().used = dst as u16;
    }

    pub(super) fn clear(&mut self) {
        self.layout.pages.fill(Page::EMPTY);
        self.pool_mut().used = 0;
    }
}
