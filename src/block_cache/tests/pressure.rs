use super::*;
use crate::device_pool::{BYTES, ROUTES, ROW};
use crate::tn4::tx::Outcome;

pub(super) fn fill(c: &mut Cache) {
    assert!(c.heard(Endpoint::at(0, 1, 1), false));
    let mut id = 0x200u16;
    while c.store.pool().free() > 0 {
        let free = c.store.pool().free();
        let len = if free <= MAX_DATA + storage::HEADER {
            free - storage::HEADER
        } else {
            (free - 2 * storage::HEADER - 2).min(MAX_DATA)
        };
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
        let before = (
            c.state.used,
            c.store.pool().len(),
            c.state.changes.generation,
        );
        assert!(c.make_room(usize::MAX, None).is_none());
        assert_eq!(
            before,
            (
                c.state.used,
                c.store.pool().len(),
                c.state.changes.generation
            )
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
        assert!(c.state.changes.generation > before.2);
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
        assert_eq!(&r.payload()[18..22], &[0; 4]);
        assert_ne!(&r.payload()[31..35], &[0; 4]);
        c.reset();
        assert_eq!(c.store.pool().free(), BYTES - ROW);
    })
}

#[test]
fn inventory_admission_does_not_retire_its_own_quiet_peer() {
    check(|c| {
        let ep = Endpoint::at(0, 1, 1);
        assert!(c.heard(ep, true));
        let report = frame(message::BLOCK_REPORT, 1, &[0x14, 0, 2, 0]);
        c.received(0, &report);
        c.presence_time(300);
        for n in 1..BYTES / (ROW + crate::device_pool::PEER) {
            assert!(c.heard(Endpoint::at(1, n as u8, 1 + (n / 256) as u8), true));
        }
        assert!(c.store.pool().free() < size_of::<crate::inventory::Device>());
        c.observe_inventory(0, &report, 300);
        let i = c.store.inventory.traffic.index([0, 1, 1]).unwrap();
        assert_eq!(
            &c.store.pool().rows().nth(i).unwrap()[4..8],
            &1u32.to_le_bytes()
        );
        assert!(c.store.pool().device(0, 0).is_some());
        assert!(c.heard(ep, true));
    });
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

#[test]
fn pressure_prefers_suspect_blocks_then_optional_samples_before_active_faults() {
    check(|c| {
        let ep = Endpoint::at(0, 1, 1);
        c.observe_status(ep, message::NETWORK_ERROR, &[12, 9], 1);
        c.observe_status(ep, 0x17e, &[9, 1, 2, 2, 0], 1);
        fill(c);
        let target = (0..SLOTS)
            .find(|&i| c.store.value_len(i) == MAX_DATA)
            .unwrap();
        let victim = c.store.key(target);
        c.store.trust(target, false);
        c.state.changes.subscribe(true);
        c.make_room(1, None).unwrap();
        assert!(c.entry(victim).is_none());
        assert_eq!(c.block_report().unwrap().payload()[5], 4);
        assert_eq!(super::status::rows(c).len(), 2);
        c.make_room(MAX_DATA + storage::HEADER + 1, None).unwrap();
        let remaining = super::status::rows(c);
        assert_eq!(remaining.len(), 1);
        assert_eq!(&remaining[0][14..], &[12, 9]);
        c.make_room(MAX_DATA + storage::HEADER + 10, None).unwrap();
        assert_eq!(super::status::rows(c), remaining);
        assert_eq!(c.state.missed, 0);
    })
}

#[test]
fn freed_capacity_repairs_the_displaced_instance_and_reopens_the_owner_catalog() {
    check(|c| {
        let ep = Endpoint::at(0, 1, 2);
        let identity = frame(message::BLOCK_REPORT, 2, &id(107201, 1234));
        let i = c.observe(0, &identity, 180_000, false).unwrap();
        let value = frame(message::BLOCK_REPORT, 2, &[0x44, 0, 3, 129, 42]);
        let slot = c.observe(0, &value, 180_001, false).unwrap();
        c.store.walk_flag(i, false);
        c.store.trust(slot, false);
        fill(c);
        c.make_room(1, None).unwrap();
        assert_eq!(
            c.state.used as usize,
            (0..SLOTS)
                .filter(|&j| c.store.key(j).route > TOMBSTONE)
                .count()
        );
        assert!(!c.refill_ready());
        c.check_presence(181_000);
        assert!(!c.store.needs_walk(i));
        c.forget(0, Some((1, 1)));
        c.observe(0, &identity, 181_001, false);
        assert!(c.refill_ready());
        c.check_presence(182_000);
        assert!(c.store.needs_walk(i));
        assert_eq!(c.entry(Key::identity(ep)), Some(i));
        let read = c.next_block_verify(0, 183_000).unwrap();
        let tx = crate::tn4::tx::Sender::new(&read, 0, crate::tn4::tx::Mode::Normal);
        assert_eq!(&tx.body()[4..], &[0x44, 0, 1, 2, 0, 0, 0, 129, 0, 0, 0]);
        assert!(c.observe(0, &value, 183_001, false).is_some());
        assert_eq!((c.state.used, c.state.missed), (2, 0));
    })
}

#[test]
fn displaced_selector_survives_silence_preemption_and_unanswered_reads() {
    check(|c| {
        let key = Key {
            block: [0x44, 0],
            instance: 129,
            ..Key::identity(Endpoint::at(0, 1, 2))
        };
        c.remember_displaced(key);
        c.presence_time(185);
        let heartbeat = |node| frame(message::SETPOINT_STATUS, node, &[]);
        c.observe(0, &heartbeat(3), 185_000, false);
        // Active line, but the displaced row belongs to a quiet peer.
        assert!(c.next_block_verify(0, 185_001).is_none());
        c.observe(0, &heartbeat(2), 185_010, false);
        let first = c.next_block_verify(0, 185_018).unwrap();
        c.invalidate_probe(key.endpoint());
        assert!(!c.status_probe_current(0));
        assert_eq!(c.next_block_verify(0, 197_018), Some(first.clone()));
        c.block_verify_sent(0, 197_100);
        assert!(c.next_block_verify(0, 257_090).is_none());
        assert_eq!(c.next_block_verify(0, 257_100), Some(first.clone()));
        c.block_verify_sent(0, 257_200);
        c.presence_time(377);
        c.observe(0, &heartbeat(3), 377_001, false);
        assert!(c.next_block_verify(0, 377_190).is_none());
        assert!(c.next_block_verify(0, 377_200).is_none());
        c.observe(0, &heartbeat(2), 378_000, false);
        assert_eq!(c.next_block_verify(0, 378_010), Some(first));
        c.block_verify_sent(0, 378_100);
        c.forget(0, Some((1, 2)));
        c.presence_time(619);
        c.observe(0, &heartbeat(2), 619_000, false);
        assert!(c.next_block_verify(0, 619_010).is_none());
    });
}

#[test]
fn sustained_slot_pressure_and_repeated_port_retirement_preserve_every_survivor() {
    check(|c| {
        for cycle in 0..4 {
            for n in 0..(BYTES / 9) * 2 {
                let port = n % PORT_COUNT;
                let [a, b] = (0x1000 + n as u16).to_le_bytes();
                let packet = frame(message::BLOCK_REPORT, 1, &[a, b, 3, cycle, n as u8]);
                let slot = c.observe(port, &packet, 0, false).unwrap();
                assert_eq!(&c.notify(slot).payload()[15..], &packet[4..]);
            }
            assert_eq!(
                usize::from(c.state.used),
                (BYTES - PORT_COUNT * (ROW + crate::device_pool::PEER)) / 9
            );
            for i in 0..300 {
                let port = i % PORT_COUNT;
                let mut channel = [cycle; 63];
                // Stage telemetry outranks ordinary configuration.
                channel[..3].copy_from_slice(&[i as u8, (i / 256) as u8, 1]);
                let size = 13 + i % 37;
                c.observe_status(Endpoint::at(port as u8, 1, 1), 0x367, &channel[..size], 2);
            }
            let all = super::status::rows(c);
            assert_eq!(all.len(), 300);
            let mut expected = all.clone();
            for p in 0..PORT_COUNT {
                c.forget(p as u8, None);
                expected.retain(|r| r[9] != p as u8);
                let current = super::status::rows(c);
                assert!(
                    current
                        .iter()
                        .map(|r| &r[4..])
                        .eq(expected.iter().map(|r| &r[4..]))
                );
            }
            assert_eq!(c.store.pool().free(), BYTES);
            assert_eq!((c.state.used, c.state.missed), (0, 0));
        }
    })
}
