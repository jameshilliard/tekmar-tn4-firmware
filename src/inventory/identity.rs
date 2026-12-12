//! Masked block-zero fields and documented legacy identification quirks.
use super::{UNKNOWN, block_byte};

const HAS_PRODUCT: u8 = 1;
const HAS_J: u8 = 2;
const HAS_Z: u8 = 4;
const VERSION_FIELDS: u8 = HAS_J | HAS_Z;
const ALL: u8 = HAS_PRODUCT | VERSION_FIELDS;
const Z_RADIX: u32 = 100;

#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct Identity {
    product: [u8; 3],
    j: [u8; 2],
    z: u8,
    known: u8,
}

impl Identity {
    pub(super) const EMPTY: Self = Self {
        product: [0; 3],
        j: [0; 2],
        z: 0,
        known: 0,
    };

    pub(super) fn read(mask: u8, values: &[u8]) -> Option<Self> {
        let get = |i| block_byte(mask, values, i);
        let mut id = Self::EMPTY;
        if let (Some(lo), Some(mid), Some(hi)) = (get(0), get(1), get(2)) {
            id.product = [lo, mid, hi];
            id.known |= HAS_PRODUCT;
        }
        if let (Some(lo), Some(hi)) = (get(3), get(4)) {
            id.j = [lo, hi];
            if id.j == [0; 2] {
                return None; // The 483 rejects the entire block, not just the J number.
            }
            id.known |= HAS_J;
        }
        if let Some(z) = get(5) {
            id.z = z;
            id.known |= HAS_Z;
        }
        Some(id)
    }

    pub(super) fn conflicts(self, other: Self) -> bool {
        let both = self.known & other.known;
        both & HAS_PRODUCT != 0 && self.product != other.product
            || both & HAS_J != 0 && self.j != other.j
            || both & HAS_Z != 0 && self.z != other.z
    }

    pub(super) fn merge(&mut self, partial: Self) {
        if partial.known & HAS_PRODUCT != 0 {
            self.product = partial.product;
        }
        if partial.known & HAS_J != 0 {
            self.j = partial.j;
        }
        if partial.known & HAS_Z != 0 {
            self.z = partial.z;
        }
        self.known |= partial.known;
    }

    pub(super) fn complete(self) -> bool {
        self.known == ALL
    }

    pub(super) fn product(self) -> u32 {
        if self.known & HAS_PRODUCT == 0 {
            return UNKNOWN;
        }
        // The 537 exception requires an explicitly reported zero, not a missing product.
        let [lo, mid, hi] = self.product;
        if self.product == [0; 3] && u16::from_le_bytes(self.j) == 1161 {
            100102
        } else {
            u32::from_le_bytes([lo, mid, hi, 0])
        }
    }

    pub(super) fn version(self) -> u32 {
        if self.known & VERSION_FIELDS != VERSION_FIELDS {
            return UNKNOWN;
        }
        // SW 11 Block.fixup_device_identification, limited to documented product/J pairs.
        let j = match (self.product(), u16::from_be_bytes(self.j)) {
            (99301 | 15041281 | 10599181, 1118) => 1118, // 541
            (99302 | 15106817 | 10599181, 1116) => 1116, // 542
            (101101 | 3006346, 1141) => 1141,            // 161
            (101102 | 3071882, 1142) => 1142,            // 162
            _ => u16::from_le_bytes(self.j),
        };
        u32::from(j) * Z_RADIX + u32::from(self.z)
    }
}
