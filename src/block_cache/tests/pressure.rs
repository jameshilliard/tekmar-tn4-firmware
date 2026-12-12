use super::*;
use crate::device_pool::{BYTES, ROUTES, ROW};
use crate::tn4::tx::Outcome;

fn fill(c: &mut Cache) {
    assert!(c.heard(Endpoint::at(0, 1, 1), false));
    let mut id = 0x200u16;
    while c.store.pool().free() > 0 {
        let len = c.store.pool().free().min(MAX_DATA);
        let mut payload = [0x42; 63];
        payload[..2].copy_from_slice(&id.to_le_bytes());
        payload[2] = 1;
        c.observe(
            0,
            &frame(message::BLOCK_REPORT, 1, &payload[..len + 3]),
            0,
            false,
        )
        .unwrap();
        id += 1;
    }
}

#[test]
fn a_full_arena_admits_every_inventory_address_and_preserves_live_counters() {
    check(|c| {
        fill(c);
        assert_eq!(c.store.pool().free(), 0);
        let before = (c.state.used, c.store.pool().len(), c.state.generation);
        assert!(c.make_room(usize::MAX, None).is_none());
        assert_eq!(
            before,
            (c.state.used, c.store.pool().len(), c.state.generation)
        );
        for p in 0..PORT_COUNT {
            for n in 1..=crate::inventory::NODES {
                let row = frame(
                    message::BLOCK_REPORT,
                    n as u8,
                    &[0, 0, 0x3f, n as u8, 2, 3, 4, 5, 6],
                );
                c.observe_inventory(p, &row, 1);
                let slot = c.observe(p, &row, 1000, false).unwrap();
                c.received(p, &row);
                assert_eq!(&c.notify(slot).payload()[15..], &row[4..]);
            }
        }
        for p in 0..PORT_COUNT {
            for n in 0..crate::inventory::NODES {
                assert!(c.store.pool().device(p, n).is_some());
                let i = c
                    .store
                    .inventory
                    .traffic
                    .index([p as u8, 1, n as u8 + 1])
                    .unwrap();
                assert_eq!(
                    &c.store.pool().rows().nth(i).unwrap()[4..8],
                    &1u32.to_le_bytes()
                );
            }
        }
        assert_eq!(c.state.missed, 0);
        assert!(c.state.reset_notice);
        let before = c.store.pool().free();
        c.store
            .inventory
            .tick(crate::inventory::DEVICE_TTL_SECONDS + 2);
        assert_eq!(
            c.store.pool().free(),
            before + crate::inventory::SLOTS * size_of::<crate::inventory::Device>()
        );
        assert_eq!(c.store.pool().len(), crate::inventory::SLOTS);
        c.reset();
        assert_eq!(c.store.pool().free(), BYTES - crate::inventory::SLOTS * ROW);
    });
}

#[test]
fn a_full_arena_accepts_status_growth_and_multi_victim_reclamation() {
    check(|c| {
        fill(c);
        let ep = Endpoint::at(0, 1, 1);
        for i in 0..40u8 {
            let mut data = [0x75; 63];
            data[0] = i;
            let len = if i % 2 == 0 { 13 } else { 63 };
            c.observe_status(ep, 0x1f5, &data[..len], 1);
            assert!(
                super::status::rows(c)
                    .iter()
                    .any(|r| r[14..] == data[..len])
            );
            assert_eq!(c.state.missed, 0);
        }
        let r = c.status_handle(
            &Call {
                method: method::NORMAL_STATUS_CACHE,
                service: service::REQUEST,
                body: &[],
            },
            1,
        );
        assert_eq!(&r.payload()[16..20], &[0; 4]);
        assert_ne!(&r.payload()[29..33], &[0; 4]);
        c.reset();
        assert_eq!(c.store.pool().free(), BYTES - ROW);
    })
}

#[test]
fn a_counter_only_arena_recycles_routes_for_rx_tx_and_then_a_peer() {
    check(|c| {
        for i in 0..ROUTES {
            assert!(
                c.store
                    .pool_mut()
                    .push([1, i as u8, (i >> 8) as u8])
                    .is_some()
            );
        }
        let rx = frame(message::NETWORK_ERROR, 2, &[0, 0]);
        c.received(0, &rx);
        assert!(c.store.inventory.traffic.index([0, 1, 2]).is_some());
        c.transmitted(0, &[0x6d, 0xf0, 0, 4, 0, 1, 5, 0], Outcome::Ack);
        assert!(c.store.inventory.traffic.index([0, 0, 1]).is_some());
        assert_eq!(c.store.pool().len(), ROUTES);
        c.observe_inventory(0, &frame(message::BLOCK_REPORT, 1, &[0x14, 0, 2, 0]), 1);
        assert!(c.store.pool().device(0, 0).is_some());
        assert!(c.store.pool().len() < ROUTES);
    });
}
