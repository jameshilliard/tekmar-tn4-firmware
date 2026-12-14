//! Little-endian bridge diagnostics. Event totals are lifetime, saturating u32;
//! hardware capture registers and pin masks remain u32.
use crate::tn4::PORT_COUNT;

pub mod errors;
pub mod timing;
pub mod traffic;

/// Fixed diagnostic wire slots; unpopulated field ports are zero, never GPIOs.
pub const WIRE_PORTS: usize = 5;
pub const CAPTURE_BYTES: usize =
    (2 + WIRE_PORTS) * size_of::<u32>() + WIRE_PORTS * size_of::<u32>();
pub const PANEL_BYTES: usize = 5 * size_of::<u32>() + 2 * size_of::<u32>();

const ADD_SUBSCRIPTION: u8 = 1 << 7;

/// Apply one UART request without a read/modify/write race between hosts.
pub fn subscription_mask(current: u8, requested: u8, supported: u8) -> Option<u8> {
    let mask = requested & !ADD_SUBSCRIPTION;
    if mask & !supported != 0 || requested == ADD_SUBSCRIPTION {
        None
    } else if requested & ADD_SUBSCRIPTION != 0 {
        Some(current | mask)
    } else {
        Some(mask)
    }
}

fn pack<const N: usize>(parts: &[&[u8]]) -> [u8; N] {
    let mut bytes = [0; N];
    for (dest, src) in bytes
        .iter_mut()
        .zip(parts.iter().flat_map(|part| part.iter()))
    {
        *dest = *src;
    }
    bytes
}

pub fn port_drops(port: u8, counts: [u32; 2]) -> [u8; 1 + 2 * size_of::<u32>()] {
    pack(&[&[port], counts.map(u32::to_le_bytes).as_flattened()])
}

fn wire_slots<T: Copy + Default>(values: [T; PORT_COUNT]) -> [T; WIRE_PORTS] {
    core::array::from_fn(|p| values.get(p).copied().unwrap_or_default())
}

pub fn trace_drops(mask: u8, counts: [u32; PORT_COUNT]) -> [u8; 1 + WIRE_PORTS * size_of::<u32>()] {
    pack(&[
        &[mask],
        wire_slots(counts).map(u32::to_le_bytes).as_flattened(),
    ])
}

pub fn panel(inputs: [u32; 2], counts: [u32; 2], outputs: [u32; 3]) -> [u8; PANEL_BYTES] {
    pack(&[
        inputs.map(u32::to_le_bytes).as_flattened(),
        counts.map(u32::to_le_bytes).as_flattened(),
        outputs.map(u32::to_le_bytes).as_flattened(),
    ])
}

pub fn capture(
    timers: [u32; 2],
    edges: [u32; PORT_COUNT],
    ticks: [u32; PORT_COUNT],
) -> [u8; CAPTURE_BYTES] {
    pack(&[
        timers.map(u32::to_le_bytes).as_flattened(),
        wire_slots(edges).map(u32::to_le_bytes).as_flattened(),
        wire_slots(ticks).map(u32::to_le_bytes).as_flattened(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_subscriptions_are_additive_until_explicit_replacement() {
        for supported in [crate::tn4::ALL_PORTS_MASK, errors::ALL_SOURCES] {
            assert_eq!(subscription_mask(2, 0x81, supported), Some(3));
            assert_eq!(subscription_mask(3, 0x82, supported), Some(3));
            assert_eq!(subscription_mask(3, 0x80, supported), None);
            assert_eq!(subscription_mask(3, 0xc0, supported), None);
            assert_eq!(subscription_mask(3, 1, supported), Some(1));
            assert_eq!(subscription_mask(3, 0, supported), Some(0));
        }
        assert_eq!(subscription_mask(1, 0xa0, errors::ALL_SOURCES), Some(0x21));
        assert_eq!(subscription_mask(1, 0xa0, crate::tn4::ALL_PORTS_MASK), None);
        #[cfg(feature = "485")]
        assert_eq!(subscription_mask(1, 0x90, errors::ALL_SOURCES), None);
    }

    #[test]
    fn wire_counts_preserve_high_words_and_hardware_register_boundaries() {
        const HIGH: u32 = 0xfedc_ba98;
        const LE: [u8; 4] = [0x98, 0xba, 0xdc, 0xfe];
        let drops = port_drops(4, [HIGH, u32::MAX]);
        assert_eq!(drops.len(), 9);
        assert_eq!(drops[0], 4);
        assert_eq!(drops[1..5], LE);
        assert_eq!(drops[5..], [255; 4]);
        let counts = [HIGH; PORT_COUNT];
        let trace = trace_drops(crate::tn4::ALL_PORTS_MASK, counts);
        assert_eq!(trace.len(), 21);
        assert_eq!(trace[0], crate::tn4::ALL_PORTS_MASK);
        assert_eq!(trace[1..5], LE);
        assert!(trace[1 + 4 * PORT_COUNT..].iter().all(|&byte| byte == 0));
        let p = panel([2, 1], [u32::MAX, HIGH], [17, 3, 1]);
        assert_eq!(p.len(), 28);
        assert_eq!(p[8..12], [255; 4]);
        assert_eq!(p[12..16], LE);
        assert_eq!(p[16..], [17, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0]);
        let c = capture([1, u32::MAX], counts, [0xfe; PORT_COUNT]);
        assert_eq!(c.len(), 48);
        assert_eq!(c[4..8], [255; 4]);
        assert_eq!(c[8..12], LE);
        assert!(c[8 + 4 * PORT_COUNT..28].iter().all(|&byte| byte == 0));
        assert_eq!(c[28..32], [0xfe, 0, 0, 0]);
    }
}
