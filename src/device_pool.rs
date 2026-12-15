//! One statically reserved arena, owned by the foreground task. From low to high:
//! blocks | free | status | presence | physical route counters | inventory.
//! Each region is dense. References never survive a resize: block offsets count
//! from the low end; the other indexes count back from their own region's end.
use crate::inventory::{Device, NODES, SLOTS};
use crate::tn4::PORT_COUNT;

// Main SRAM after per-board protocol state and both stack reservations.
pub(crate) const BYTES: usize =
    if PORT_COUNT == 4 { 22_816 } else { 22_532 } - size_of::<crate::trpc::subscriptions::Claims>();
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(crate) struct Peer {
    pub(crate) route: u8,
    pub(crate) subnet: u8,
    pub(crate) flags: u8,
    pub(crate) last: [u8; 4],
}
pub(crate) const PEER: usize = size_of::<Peer>();
pub(crate) const ROW: usize = 4 + 4 * size_of::<u32>();
pub(crate) const ROUTES: usize = BYTES / ROW;
const DEVICE: usize = size_of::<Device>();
const _: () = assert!(
    BYTES < u16::MAX as usize
        && BYTES.is_multiple_of(align_of::<Device>())
        && align_of::<Device>() <= 4
        && SLOTS < u8::MAX as usize
);

// Keep the arena first and aligned for checked, padding-free Device views.
#[repr(C, align(4))]
pub(crate) struct DevicePool {
    bytes: [u8; BYTES],
    pub(crate) generation: u32,
    pub(crate) used: u16,
    routes: u16,
    status: u16,
    peers: u16,
    devices: u8,
    index: [u8; SLOTS], // one-based inventory row, zero if absent
}

// copy_within can panic. Validate both ranges before any overlapping move.
#[inline(never)]
pub(super) fn slide(bytes: &mut [u8], from: usize, to: usize, count: usize) -> Option<()> {
    bytes.get(from..)?.get(..count)?;
    bytes.get(to..)?.get(..count)?;
    if from != to && count != 0 {
        let base = bytes.as_mut_ptr();
        // SAFETY: both ranges are inside this allocation; copy allows overlap.
        unsafe { core::ptr::copy(base.add(from), base.add(to), count) };
    }
    Some(())
}

impl DevicePool {
    pub(crate) const EMPTY: Self = Self {
        bytes: [0; BYTES],
        generation: 0,
        used: 0,
        routes: 0,
        status: 0,
        peers: 0,
        devices: 0,
        index: [0; SLOTS],
    };

    fn routes_end(&self) -> usize {
        BYTES - usize::from(self.devices) * DEVICE
    }

    fn peers_end(&self) -> usize {
        self.routes_end() - self.len() * ROW
    }

    fn status_end(&self) -> usize {
        self.peers_end() - usize::from(self.peers) * PEER
    }

    pub(crate) fn peers(&self) -> &[Peer] {
        self.bytes
            .get(self.status_end()..self.peers_end())
            .and_then(|s| bytemuck::try_cast_slice(s).ok())
            .unwrap_or_default()
    }

    pub(crate) fn peers_mut(&mut self) -> &mut [Peer] {
        let range = self.status_end()..self.peers_end();
        self.bytes
            .get_mut(range)
            .and_then(|s| bytemuck::try_cast_slice_mut(s).ok())
            .unwrap_or_default()
    }

    pub(crate) fn push_peer(&mut self, row: Peer) -> Option<()> {
        self.open(self.peers_end(), PEER)?;
        self.peers += 1;
        *self.peers_mut().last_mut()? = row;
        Some(())
    }

    pub(crate) fn remove_peer(&mut self, i: usize) -> Option<()> {
        let last = *self.peers().last()?;
        *self.peers_mut().get_mut(i)? = last;
        self.close(self.peers_end() - PEER, PEER)?;
        self.peers -= 1;
        Some(())
    }

    pub(crate) fn clear_peers(&mut self) {
        if self
            .close(self.status_end(), usize::from(self.peers) * PEER)
            .is_some()
        {
            self.peers = 0;
        }
    }

    // Keep shared address calculations out of the many Thumb-1 callers.
    #[inline(never)]
    pub(crate) fn capacity(&self) -> usize {
        self.status_end() - usize::from(self.status)
    }

    pub(crate) fn free(&self) -> usize {
        self.capacity() - usize::from(self.used)
    }

    pub(crate) fn len(&self) -> usize {
        usize::from(self.routes)
    }

    pub(crate) fn payload(&self) -> &[u8] {
        self.bytes.get(..self.capacity()).unwrap_or_default()
    }

    pub(crate) fn payload_mut(&mut self) -> &mut [u8] {
        let end = self.capacity();
        self.bytes.get_mut(..end).unwrap_or_default()
    }

    pub(crate) fn status_used(&self) -> u16 {
        self.status
    }

    #[inline(never)]
    pub(crate) fn status(&self, offset: u16) -> Option<&[u8]> {
        let end = self.status_end();
        let start = end.checked_sub(usize::from(offset))?;
        (offset <= self.status).then_some(())?;
        self.bytes.get(start..end)
    }

    pub(crate) fn status_mut(&mut self, offset: u16) -> Option<&mut [u8]> {
        let end = self.status_end();
        let start = end.checked_sub(usize::from(offset))?;
        (offset <= self.status).then_some(())?;
        self.bytes.get_mut(start..end)
    }

    pub(crate) fn add_status(
        &mut self,
        before: u16,
        size: usize,
        write: impl FnOnce(&mut [u8]) -> Option<()>,
    ) -> Option<u16> {
        if size > self.free() {
            return None;
        }
        let lower = usize::from(self.status.checked_sub(before)?);
        let start = self.capacity();
        slide(&mut self.bytes, start, start - size, lower)?;
        let end = start + lower;
        if write(self.bytes.get_mut(end - size..end)?).is_none() {
            slide(&mut self.bytes, start - size, start, lower)?;
            return None;
        }
        self.status += size as u16;
        Some(before + size as u16)
    }

    pub(crate) fn pack_status(&mut self, offset: u16, size: usize, shift: u16) {
        let src = self.status_end() - usize::from(offset);
        let _ = slide(&mut self.bytes, src, src + usize::from(shift), size);
    }

    pub(crate) fn trim_status(&mut self, bytes: u16) {
        self.status -= bytes;
    }

    pub(crate) fn remove_status(&mut self, offset: u16, size: usize) -> Option<()> {
        if size > usize::from(offset) {
            return None;
        }
        let start = self.capacity();
        let prefix = usize::from(self.status.checked_sub(offset)?);
        slide(&mut self.bytes, start, start + size, prefix)?;
        self.status -= size as u16;
        Some(())
    }

    pub(crate) fn clear_status(&mut self) {
        self.status = 0;
    }

    // Move the entire lower region as a unit. No status or route index changes.
    fn open(&mut self, end: usize, size: usize) -> Option<()> {
        if size > self.free() {
            return None;
        }
        let start = self.capacity();
        slide(&mut self.bytes, start, start - size, end - start)
    }

    fn close(&mut self, end: usize, size: usize) -> Option<()> {
        let start = self.capacity();
        slide(&mut self.bytes, start, start + size, end - start)
    }

    pub(crate) fn rows(&self) -> impl DoubleEndedIterator<Item = &[u8]> + ExactSizeIterator {
        self.bytes
            .get(..self.routes_end())
            .unwrap_or_default()
            .rchunks_exact(ROW)
            .take(self.len())
    }

    pub(crate) fn row_mut(&mut self, i: usize) -> Option<&mut [u8]> {
        let n = self.len();
        let end = self.routes_end();
        self.bytes
            .get_mut(..end)?
            .rchunks_exact_mut(ROW)
            .take(n)
            .nth(i)
    }

    pub(crate) fn push(&mut self, path: [u8; 3]) -> Option<usize> {
        let i = self.len();
        let end = self.peers_end();
        self.open(end, ROW)?;
        let row = self
            .bytes
            .get_mut(end - ROW..end)?
            .first_chunk_mut::<ROW>()?;
        row.fill(0);
        row[..3].copy_from_slice(&path);
        self.routes += 1;
        self.generation = self.generation.wrapping_add(1);
        Some(i)
    }

    pub(crate) fn retire_routes(&mut self, matches: impl Fn([u8; 3]) -> bool) {
        let mut kept = 0;
        for i in 0..self.len() {
            let Some(path) = self.rows().nth(i).and_then(|r| r.first_chunk()) else {
                return;
            };
            if !matches(*path) {
                if i != kept {
                    let end = self.routes_end();
                    let _ = slide(
                        &mut self.bytes,
                        end - (i + 1) * ROW,
                        end - (kept + 1) * ROW,
                        ROW,
                    );
                }
                kept += 1;
            }
        }
        let retired = self.len() - kept;
        if retired != 0 && self.close(self.peers_end(), retired * ROW).is_some() {
            self.routes = kept as u16;
            self.generation = self.generation.wrapping_add(retired as u32);
        }
    }

    pub(crate) fn remove(&mut self, i: usize) {
        if i >= self.len() {
            return;
        }
        let Some(last) = self
            .bytes
            .get(self.peers_end()..)
            .and_then(|r| r.first_chunk::<ROW>())
            .copied()
        else {
            return;
        };
        if let Some(row) = self.row_mut(i).and_then(|r| r.first_chunk_mut::<ROW>()) {
            row.copy_from_slice(&last);
            if self.close(self.peers_end(), ROW).is_some() {
                self.routes -= 1;
                self.generation = self.generation.wrapping_add(1);
            }
        }
    }

    fn slot(port: usize, node: usize) -> Option<usize> {
        (port < PORT_COUNT && node < NODES).then(|| port * NODES + node)
    }

    fn row(&self, port: usize, node: usize) -> Option<usize> {
        let index = *self.index.get(Self::slot(port, node)?)?;
        (index != 0).then(|| BYTES - usize::from(index) * DEVICE)
    }

    #[inline(never)]
    pub(crate) fn device(&self, port: usize, node: usize) -> Option<&Device> {
        let start = self.row(port, node)?;
        bytemuck::try_from_bytes(self.bytes.get(start..start + DEVICE)?).ok()
    }

    #[inline(never)]
    pub(crate) fn device_mut(&mut self, port: usize, node: usize) -> Option<&mut Device> {
        let start = self.row(port, node)?;
        bytemuck::try_from_bytes_mut(self.bytes.get_mut(start..start + DEVICE)?).ok()
    }

    pub(crate) fn admit(&mut self, port: usize, node: usize) -> Option<&mut Device> {
        let slot = Self::slot(port, node)?;
        if self.index.get(slot) == Some(&0) {
            let end = self.routes_end();
            self.open(end, DEVICE)?;
            self.bytes.get_mut(end - DEVICE..end)?.fill(0);
            self.devices += 1;
            *self.index.get_mut(slot)? = self.devices;
        }
        self.device_mut(port, node)
    }

    fn unlink_device(&mut self, port: usize, node: usize) {
        let Some(slot) = Self::slot(port, node) else {
            return;
        };
        let Some(start) = self.row(port, node) else {
            return;
        };
        let Some(last) = self.index.iter().position(|&i| i == self.devices) else {
            return;
        };
        let from = self.routes_end();
        if slot < SLOTS && last < SLOTS && slide(&mut self.bytes, from, start, DEVICE).is_some() {
            self.index[last] = self.index[slot];
            self.index[slot] = 0;
            self.devices -= 1;
        }
    }

    pub(crate) fn remove_device(&mut self, port: usize, node: usize) {
        let end = self.routes_end();
        self.unlink_device(port, node);
        self.close_devices(end);
    }

    #[inline(never)]
    pub(crate) fn remove_devices(&mut self, remove: &mut dyn FnMut(usize, usize, &Device) -> bool) {
        let end = self.routes_end();
        for p in 0..PORT_COUNT {
            for n in 0..NODES {
                if self.device(p, n).is_some_and(|d| remove(p, n, d)) {
                    self.unlink_device(p, n);
                }
            }
        }
        self.close_devices(end);
    }

    fn close_devices(&mut self, end: usize) {
        let freed = self.routes_end() - end;
        if freed != 0 {
            // While unlinking, status and counters still occupy their original ranges.
            let start = self.capacity() - freed;
            let _ = slide(&mut self.bytes, start, start + freed, end - start);
        }
    }

    pub(crate) fn move_device(&mut self, port: usize, old: usize, new: usize) -> Option<()> {
        let from = Self::slot(port, old)?;
        let to = Self::slot(port, new)?;
        if old != new && self.row(port, old).is_some() {
            self.remove_device(port, new);
            let row = core::mem::take(self.index.get_mut(from)?);
            *self.index.get_mut(to)? = row;
        }
        Some(())
    }

    pub(crate) fn clear_devices(&mut self) {
        if self
            .close(self.routes_end(), usize::from(self.devices) * DEVICE)
            .is_some()
        {
            self.devices = 0;
            self.index.fill(0);
        }
    }
}

#[cfg(test)]
mod tests;
