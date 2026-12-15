//! Normal stream selection. Per-client requirements are relayed, never stored.
use crate::{diagnostics::errors::ALL_SOURCES, tn4::ALL_PORTS_MASK};

const REPORTS: u8 = 1;
const BLOCKS: u8 = 1 << 1;
const STATUS: u8 = 1 << 2;
const PRESENCE: u8 = 1 << 3;
const SETBACKS: u8 = 1 << 4;

pub(super) fn valid([flags, trace, errors]: [u8; 3]) -> bool {
    flags & !(REPORTS | BLOCKS | STATUS | PRESENCE | SETBACKS) == 0
        && trace & !ALL_PORTS_MASK == 0
        && errors & !ALL_SOURCES == 0
}

pub(crate) fn active(
    reporting: bool,
    blocks: bool,
    status: bool,
    presence: bool,
    setbacks: bool,
    trace: u8,
    errors: u8,
) -> [u8; 3] {
    let flags = (u8::from(reporting) * REPORTS)
        | (u8::from(blocks) * BLOCKS)
        | (u8::from(status) * STATUS)
        | (u8::from(presence) * PRESENCE)
        | (u8::from(setbacks) * SETBACKS);
    [flags, trace, errors]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_streams_use_the_same_layout_as_announcements() {
        assert_eq!(active(true, false, true, false, true, 3, 32), [0x15, 3, 32]);
        assert_eq!(active(false, true, false, true, false, 2, 1), [0x0a, 2, 1]);
        assert!(valid([31, ALL_PORTS_MASK, ALL_SOURCES]));
        assert!(!valid([32, 0, 0]));
        assert!(!valid([0, ALL_PORTS_MASK + 1, 0]));
        assert!(!valid([0, 0, 64]));
    }
}
