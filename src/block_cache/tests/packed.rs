use super::*;

fn peer(c: &mut Cache, port: u8, subnet: u8, node: u8, method: u32, data: &[u8]) -> Option<usize> {
    let mut f = frame(method, node, data);
    let head = (method << tn4::MESSAGE_SHIFT)
        | (u32::from(subnet) << tn4::SUBNET_SHIFT)
        | (u32::from(node) << tn4::NODE_SHIFT)
        | data.len() as u32;
    f[..4].copy_from_slice(&head.to_be_bytes());
    c.observe(port.into(), &f, 100, false)
}

const ID: &[u8] = &[0, 0, 0x3f, 1, 2, 3, 4, 5, 6];
const LOOPS: &[u8] = &[0x21, 0x22];
fn topology(c: &mut Cache) {
    for (port, subnet) in [(0, 0x21), (1, 0x22)] {
        peer(c, port, subnet, 31, message::MASTER_PRESENT, LOOPS);
    }
}
fn report(c: &mut Cache, port: u8, data: &[u8]) -> Option<usize> {
    peer(c, port, 0x21, 4, message::BLOCK_REPORT, data)
}

fn settle(c: &mut Cache) {
    for _ in 0..SLOTS {
        c.reconcile_next();
    }
    assert!(!c.routes_pending());
}

#[test]
fn late_map_recovers_a_full_cache_without_a_repeat_identity() {
    check(|c| {
        peer(c, 0, 0x21, 31, message::MASTER_PRESENT, LOOPS);
        // A header alone does not establish whether the second line forwards the first.
        peer(c, 1, 0x22, 31, message::MASTER_PRESENT, &[]);
        let count = (crate::device_pool::BYTES / 16) as u16 + 94;
        let rows = |c: &mut Cache, n: u16| {
            let [lo, hi] = (0x200 + n).to_le_bytes();
            for p in [1, 0] {
                report(c, p, &[lo, hi, 1, lo]);
            }
        };
        for p in [0, 1] {
            report(c, p, ID);
        }
        settle(c);
        for n in 0..count {
            rows(c, n);
        }
        let full = c.state.used;
        assert!(full > 1024 && c.store.pool().free() < 8);
        assert_eq!(c.routes.groups(), 0);
        assert_eq!(c.state.missed, 0);
        let admissions = 2 * u32::from(count + 1);
        assert_eq!(c.state.changes.generation, admissions * 2 - u32::from(full));
        c.state.changes.subscribe(true);

        peer(c, 1, 0x22, 31, message::MASTER_PRESENT, LOOPS);
        settle(c); // No identity, setting or other frame after the recovered map.
        assert_eq!(c.routes.groups(), 1);
        assert!(
            (usize::from(full) / 2..=usize::from(count) + 1).contains(&usize::from(c.state.used))
        );
        peer(c, 1, 0x22, 31, message::MASTER_PRESENT, LOOPS);
        assert!(!c.routes_pending());
        let misses = c.state.missed;
        for n in 0..count {
            rows(c, n);
        }
        assert_eq!(c.state.used, count + 1);
        assert_eq!(
            c.store.payload_used(),
            count + 6 + (count + 1) * storage::HEADER as u16
        );
        assert_eq!(c.state.missed, misses);
        assert!(c.state.changes.resync);
    });
}

#[test]
fn rechecking_old_identities_does_not_merge_independent_or_conflicting_routes() {
    check(|c| {
        for p in [0, 1] {
            report(c, p, ID);
        }
        peer(c, 0, 0x21, 31, message::MASTER_PRESENT, LOOPS);
        for data in [&[][..], &[0x22, 0x21], &[0x22; 9]] {
            peer(c, 1, 0x22, 31, message::MASTER_PRESENT, data);
            settle(c);
            assert_eq!(c.routes.groups(), 0);
            assert_eq!(c.state.used, 2);
        }
        // Independent lines can have the same direct subnet and product identity.
        peer(c, 1, 0x21, 31, message::MASTER_PRESENT, LOOPS);
        report(c, 1, ID);
        settle(c);
        assert_eq!(c.routes.groups(), 0);
        peer(c, 1, 0x22, 31, message::MASTER_PRESENT, LOOPS);
        let mut changed = *ID.first_chunk::<9>().unwrap();
        changed[8] += 1;
        report(c, 1, &changed);
        settle(c);
        assert_eq!((c.routes.groups(), c.state.used), (0, 2));
    });
}

#[test]
fn confirmed_second_path_updates_the_same_slot_without_losing_unique_blocks() {
    check(|c| {
        topology(c);
        let from_direct = report(c, 0, &[0x10, 1, 1, 20]).unwrap();
        let from_other = report(c, 1, &[0x11, 1, 1, 25]).unwrap();
        c.state.changes.subscribe(true);
        for p in [0, 1] {
            report(c, p, ID);
        }
        assert_eq!(c.state.used, 3);
        assert!(c.state.changes.resync);
        let generation = c.state.changes.generation;
        assert_eq!(report(c, 1, &[0x10, 1, 1, 20]), None);
        assert_eq!(c.state.changes.generation, generation);
        assert_eq!(report(c, 1, &[0x10, 1, 1, 21]), Some(from_direct));
        assert_eq!(report(c, 0, &[0x10, 1, 1, 21]), None);
        assert_eq!(
            &c.notify(from_other).payload()[12..],
            &[0, 0x21, 4, 0x11, 1, 1, 25]
        );
        // A new identity on the forwarded line breaks the association.
        report(c, 1, &[0, 0, 0x3f, 8, 2, 3, 4, 5, 6]);
        assert_eq!(c.state.used, 1);
        let i = report(c, 1, &[0x10, 1, 1, 99]).unwrap();
        assert_eq!(c.notify(i).payload()[16], 1);
    });
}

#[test]
fn topology_and_identity_are_both_required_and_loop_addresses_stay_distinct() {
    check(|c| {
        for p in [0, 1] {
            report(c, p, ID);
        }
        assert_eq!(c.state.used, 2);
        topology(c); // identity may arrive before topology
        report(c, 1, &[0x18, 1, 1, 11]);
        assert_eq!(c.state.used, 2);
        for (p, s) in [(0, 0x21), (1, 0x22)] {
            peer(c, p, s, 31, message::BLOCK_REPORT, ID);
            peer(c, p, s, 31, message::BLOCK_REPORT, &[0x18, 1, 1, p]);
        }
        assert_eq!(c.state.used, 6);
        // A third line claiming the same home makes the original alias ambiguous.
        peer(c, 2, 0x21, 31, message::MASTER_PRESENT, LOOPS);
        assert_eq!(c.state.used, 4);
        for p in [0, 1] {
            report(c, p, ID);
        }
        assert_eq!(c.state.used, 6);
    });
}

#[test]
fn confirming_routes_reconciles_status_without_losing_channels_or_snow_keys() {
    check(|c| {
        topology(c);
        for channel in 0..6 {
            for p in 0..=1 {
                peer(
                    c,
                    p,
                    0x21,
                    4,
                    0x1f5,
                    &[0x21, 4, channel, 6, 87, 49, 0, 0, 0, 0, 1, 0, 0],
                );
            }
        }
        peer(c, 0, 0x21, 4, 0x17e, &[9, 2, 0x19, 1, 0, 0x22, 2, 0]);
        peer(c, 1, 0x21, 4, 0x17e, &[9, 2, 0x19, 1, 0, 0x23, 3, 0]);
        peer(c, 1, 0x21, 4, 0x337, &[80]);
        for p in 0..=1 {
            peer(c, p, 0x21, 4, 0x1f3, &[0x21, 4, 6, 1, p, 0]);
            peer(c, p, 0x21, 4, 0x36f, &[1 + (p << 5) + p; 8]);
            report(c, p, ID);
        }
        let records = super::status::rows(c);
        let here = records
            .iter()
            .filter(|r| r[11] == 4)
            .collect::<Vec<_, 16>>();
        assert_eq!(here.len(), 11);
        assert!(here.iter().all(|r| r[9] == 0));
        assert_eq!(
            here.iter().filter(|r| r[8] == 0 && r[12] == 0xf5).count(),
            6
        );
        assert_eq!(here.iter().filter(|r| r[12] == 0x7e).count(), 3);
        assert!(here.iter().any(|r| r[8] == 1 && r[12] == 0xf3));
        assert!(
            c.state
                .presence
                .needs_io(c.store.pool(), Endpoint::at(0, 0x21, 4))
        );
        peer(c, 1, 0x21, 4, 0x1f2, &[0x21, 4, 6, 1, 1, 0]);
        peer(c, 1, 0x21, 4, 0x17e, &[9, 1, 0x23, 4, 0]);
        let updated = super::status::rows(c);
        assert_eq!(updated.len(), records.len());
        assert!(updated.iter().all(|r| r[8] == 0));
        assert!(updated.iter().any(|r| r[14..] == [9, 1, 0x23, 4, 0]));
    });
}

#[test]
fn conflicting_old_observations_are_not_published_as_current() {
    check(|c| {
        topology(c);
        for p in [0, 1] {
            report(c, p, &[0x19, 1, 1, p]);
        }
        report(c, 1, ID);
        report(c, 0, ID); // direct identity arrived last
        assert_eq!(c.state.used, 1);
        let i = report(c, 1, &[0x19, 1, 1, 42]).unwrap();
        assert_eq!(&c.notify(i).payload()[12..], &[0, 0x21, 4, 0x19, 1, 1, 42]);
    });
}

#[test]
fn spilled_hash_page_survives_holes_compaction_and_reuse() {
    check(|c| {
        let mut records = Vec::<(Key, usize), 33>::new();
        let path = Endpoint::at(0, 0x21, 4);
        for n in 0x100..=u16::MAX {
            let key = Key {
                block: n.to_le_bytes(),
                ..Key::identity(path)
            };
            if key.hash() / storage::GROUP != SLOTS / storage::GROUP - 1 {
                continue;
            }
            let slot = report(c, 0, &[key.block[0], key.block[1], 0]).unwrap();
            records.push((key, slot)).unwrap_or_else(|_| unreachable!());
            if records.is_full() {
                break;
            }
        }
        assert!(records.is_full());
        assert_eq!(
            c.store.payload_used() as usize,
            records.len() * storage::HEADER
        );
        let removed = records[0];
        c.store.retire(removed.1);
        c.retired(1);
        for &(key, slot) in &records[1..] {
            assert_eq!(c.entry(key), Some(slot));
            assert_eq!(
                report(c, 0, &[key.block[0], key.block[1], 1, 45]),
                Some(slot)
            );
        }
        assert_eq!(
            report(c, 0, &[removed.0.block[0], removed.0.block[1], 0]),
            Some(removed.1)
        );
        assert_eq!(c.state.missed, 0);
    });
}

#[test]
fn hundreds_of_short_values_round_trip_without_disturbing_stable_slots() {
    check(|c| {
        let mut slots = [0; 500];
        for n in 0..500u16 {
            let [lo, hi] = (0x100 + n).to_le_bytes();
            let count = usize::from(n % 8);
            let mut data = [lo; 10];
            data[..3].copy_from_slice(&[lo, hi, (1u8 << count) - 1]);
            let i = report(c, 0, &data[..3 + count]).unwrap();
            slots[usize::from(n)] = i;
        }
        assert_eq!(c.state.used, 500);
        assert_eq!(c.state.missed, 0);
        for (n, i) in slots.into_iter().enumerate() {
            let reply = c.notify(i);
            let data = &reply.payload()[15..];
            assert_eq!(&data[..2], &(0x100 + n as u16).to_le_bytes());
            assert_eq!(data[2], (1u8 << (n % 8)) - 1);
            assert_eq!(&data[3..], &[n as u8; 7][..n % 8]);
        }
    });
}

#[test]
fn exhausted_value_pool_reclaims_a_neighbor_and_preserves_the_replacement_slot() {
    check(|c| {
        let mut data = [0x55; 63];
        data[1..3].copy_from_slice(&[1, 0xff]);
        // Leave less than one full-sized value free.
        for id in
            0..(crate::device_pool::BYTES - crate::device_pool::ROW - crate::device_pool::PEER - 8)
                / (60 + storage::HEADER)
        {
            data[..2].copy_from_slice(&(0x100 + id as u16).to_le_bytes());
            report(c, 0, &data).unwrap();
        }
        let short = [255, 8, 1, 7];
        let slot = report(c, 0, &short).unwrap();
        let used = c.state.used;
        c.state.changes.subscribe(true);
        data[..2].copy_from_slice(&[255, 8]);
        assert_eq!(report(c, 0, &data), Some(slot));
        assert_eq!(&c.notify(slot).payload()[15..], data);
        assert_eq!((c.state.used, c.state.missed), (used - 1, 0));
        assert!(!c.state.changes.resync);
        assert_eq!(report(c, 0, &[255, 8, 0]), Some(slot));
        assert_eq!(&c.notify(slot).payload()[15..], &[255, 8, 0]);
        assert_eq!(report(c, 0, &data), Some(slot));
        assert_eq!(c.state.used, used - 1);
    });
}
