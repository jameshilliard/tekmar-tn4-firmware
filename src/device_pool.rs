//! One allocation for block payloads (ascending) and physical route
//! counters (descending). Neither kind of insertion moves the other.
use crate::tn4::PORT_COUNT;

// The four-port build has less per-line storage and more room in main RAM.
pub(crate) const BYTES: usize = if PORT_COUNT == 4 { 13_824 } else { 11_008 };
pub(crate) const ROW: usize = 4 + 4 * size_of::<u32>();
pub(crate) const ROUTES: usize = BYTES / ROW;
const _: () = assert!(BYTES < u16::MAX as usize);

pub(crate) struct DevicePool {
    bytes: [u8; BYTES],
    pub(crate) used: u16,
    routes: u16,
    pub(crate) generation: u32,
}

impl DevicePool {
    pub(crate) const EMPTY: Self = Self {
        bytes: [0; BYTES],
        used: 0,
        routes: 0,
        generation: 0,
    };

    pub(crate) fn capacity(&self) -> usize {
        BYTES - self.len() * ROW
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

    pub(crate) fn rows(&self) -> impl DoubleEndedIterator<Item = &[u8]> + ExactSizeIterator {
        self.bytes.rchunks_exact(ROW).take(self.len())
    }

    pub(crate) fn row_mut(&mut self, i: usize) -> Option<&mut [u8]> {
        let n = self.len();
        self.bytes.rchunks_exact_mut(ROW).take(n).nth(i)
    }

    pub(crate) fn push(&mut self, path: [u8; 3]) -> Option<usize> {
        let i = self.len();
        if i == ROUTES || self.capacity() < usize::from(self.used) + ROW {
            return None;
        }
        let row = self.bytes.rchunks_exact_mut(ROW).nth(i)?;
        row.fill(0);
        row.get_mut(..3)?.copy_from_slice(&path);
        self.routes += 1;
        self.generation = self.generation.wrapping_add(1);
        Some(i)
    }

    pub(crate) fn remove(&mut self, i: usize) {
        if i >= self.len() {
            return;
        }
        let Some(last) = self
            .rows()
            .next_back()
            .and_then(|r| r.first_chunk::<ROW>())
            .copied()
        else {
            return;
        };
        if let Some(row) = self.row_mut(i) {
            row.copy_from_slice(&last);
            self.routes -= 1;
            self.generation = self.generation.wrapping_add(1);
        }
    }
}
