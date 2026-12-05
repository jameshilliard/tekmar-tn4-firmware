extern crate std;
use super::*;
use crate::tn4::tx::Request;

fn request(c: &mut Cache, cursor: u8) -> Vec<u8, 96> {
    let r = c.status.handle(
        &Call {
            method: method::NORMAL_STATUS_CACHE,
            service: service::REQUEST,
            body: &[1, cursor],
        },
        0,
    );
    Vec::from_slice(&r.payload()[5..]).unwrap()
}
fn rows(c: &mut Cache) -> std::vec::Vec<std::vec::Vec<u8>> {
    let mut cursor = 0;
    let mut out = std::vec::Vec::new();
    loop {
        let r = request(c, cursor);
        assert_eq!(&r[..2], &[1, cursor]);
        if r.len() == 2 {
            return out;
        }
        cursor = r[2] + 1;
        out.push(r[3..].to_vec());
    }
}
fn observe(c: &mut Cache, port: usize, id: u32, body: &[u8], t: u32) {
    c.presence_time(t);
    c.observe(port, &frame(id, 2, body), t * 1000, false);
}

#[test]
fn snow_keys_merge_by_peer_role_and_number_without_trusting_commands() {
    check(|c| {
        observe(c, 0, 0x17e, &[9, 2, 0x19, 3, 0, 0x22, 0, 5], 5);
        observe(c, 0, 0x17e, &[10, 1, 0x22, 2, 5], 6);
        observe(c, 0, 0x17e, &[9, 2, 0x22, 3, 5, 0x22, 4, 5], 7);
        observe(c, 0, 0x17e, &[9, 1, 0x19, 3, 0], 8);
        observe(c, 0, 0x17e, &[9, 2, 0x22, 0, 0], 9);
        c.observe(0, &frame(0x17e, 2, &[9, 1, 0x22, 9, 9]), 9000, true);
        let samples = rows(c);
        assert_eq!(samples.len(), 3);
        let find = |addr, key| {
            samples
                .iter()
                .find(|r| r[18..21] == [addr, 1, key])
                .unwrap()
        };
        for (a, k, seen, word) in [
            (9, 0x19, 8, [3, 0]),
            (9, 0x22, 7, [4, 5]),
            (10, 0x22, 6, [2, 5]),
        ] {
            let r = find(a, k);
            assert_eq!(&r[8..12], &u32::to_le_bytes(seen));
            assert_eq!(&r[12..18], &[0, 0, 1, 2, 0x7e, 1]);
            assert_eq!(&r[21..], &word);
            assert_eq!(&r[..8], &4u64.to_le_bytes());
        }
        c.gap(0, 10000);
        assert!(rows(c).iter().all(|r| r[12] == 1));
        observe(c, 0, 0x17e, &[9, 1, 0x19, 3, 0], 12);
        assert_eq!(rows(c).iter().filter(|r| r[12] == 0).count(), 1);
        c.observe(0, &frame(message::TAKING_ADDRESS, 3, &[1, 2]), 13000, false);
        assert!(rows(c).is_empty());
    });
}

#[test]
fn faults_and_loops_stay_separate_and_an_io_reply_updates_its_channel() {
    check(|c| {
        observe(c, 0, 0x3d7, &[12, 9], 1);
        observe(c, 1, 0x3d7, &[88, 5], 2);
        observe(c, 0, 0x3d7, &[0, 0x80], 3);
        observe(c, 0, 0x3ce, &[1; 9], 3);
        observe(c, 0, 0x3cf, &[2; 11], 3);
        observe(c, 0, 0x1f2, &[1, 2, 3, 1, 0, 0], 3);
        observe(c, 0, 0x1f3, &[1, 2, 3, 1, 1, 0], 4);
        observe(c, 0, 0x1f2, &[1, 2, 4, 1, 0, 0], 5);
        let list = rows(c);
        assert_eq!(list.len(), 6);
        assert!(
            list.iter()
                .any(|r| r[13] == 0 && r[16..] == [0xd7, 3, 0, 0x80])
        );
        assert!(
            list.iter()
                .any(|r| r[13] == 1 && r[16..] == [0xd7, 3, 88, 5])
        );
        assert!(list.iter().any(|r| r[16..] == [0xf3, 1, 1, 2, 3, 1, 1, 0]));
        observe(c, 0, message::BLOCK_REPORT, &[0xc0, 0, 1, 1], 6);
        observe(c, 0, 0x17e, &[9, 1, 0x19, 2, 0], 7);
        observe(c, 0, message::BLOCK_REPORT, &[0xc0, 0, 1, 2], 8);
        assert_eq!(rows(c).len(), 6); // Zone changed, but faults and I/O did not.
        c.reset();
        assert!(rows(c).is_empty());
    });
}

#[test]
fn shared_reporting_orders_multi_key_changes_and_resyncs_superseded_slots() {
    check(|c| {
        let on = Call {
            method: method::NORMAL_STATUS_CACHE,
            service: service::UPDATE,
            body: &[1],
        };
        c.status.handle(&on, 0);
        observe(c, 0, 0x17e, &[9, 2, 0x19, 2, 0, 0x22, 4, 5], 1);
        for (seq, key) in [(1u64, 0x19), (2, 0x22)] {
            let r = c.status.report().unwrap();
            let data = &r.payload()[5..];
            assert_eq!(data[0], 1);
            assert_eq!(&data[2..10], &seq.to_le_bytes());
            assert_eq!(data[22], key);
        }
        observe(c, 0, 0x17e, &[9, 1, 0x22, 4, 5], 2);
        assert!(c.status.report().is_none());
        observe(c, 0, 0x17e, &[9, 1, 0x22, 5, 5], 3);
        observe(c, 0, 0x17e, &[9, 1, 0x22, 6, 5], 4);
        assert_eq!(&c.status.report().unwrap().payload()[5..], &[3]);
        assert!(c.status.report().is_none());
        assert!(rows(c).iter().any(|r| r.ends_with(&[0x22, 6, 5])));
    });
}

#[test]
fn autonomous_sweep_verifies_fresh_values_and_only_addresses_known_peers() {
    check(|c| {
        // Synthetic complete 654 identity, boiler application, zone 3.
        for b in [
            &[0, 0, 0x7f, 0x49, 0x9d, 1, 0xca, 4, 1, 1][..],
            &[0xd0, 0, 1, 1],
            &[0xc0, 0, 1, 3],
        ] {
            observe(c, 0, message::BLOCK_REPORT, b, 5);
        }
        observe(c, 0, 0x17e, &[25, 2, 0x19, 2, 0, 0x22, 4, 5], 5);
        let expected = Request::new(
            0,
            &[
                0x17, 0xf0, 0, 10, 17, 8, 0x19, 0x22, 0x1b, 0x23, 0x2d, 0x2a, 0x2e, 0x27,
            ],
        )
        .unwrap();
        let mut found = std::vec::Vec::new();
        for ms in (5_000..110_000).step_by(8) {
            c.presence_time(ms / 1000);
            assert!(c.next_status_probe(1, ms).is_none());
            if let Some(r) = c.next_status_probe(0, ms) {
                found.push(r);
            }
        }
        for wire in [
            &[0x01, 0x10, 0, 0][..],
            &[0x30, 0x70, 0, 0],
            &[0x31, 0x70, 0, 0],
            &[0x32, 0x70, 0, 0],
            &[0x20, 0, 0, 1, 1],
            &[0x3f, 0x70, 0, 0],
            &[0x1f, 0x60, 0, 2, 1, 2],
        ] {
            assert!(found.contains(&Request::new(0, wire).unwrap()), "{wire:x?}");
        }
        assert!(found.contains(&expected));
        assert_eq!(found.len(), 8);
        c.presence_time(400); // No speculative read of a peer which has gone quiet.
        for ms in (400_000..420_000).step_by(8) {
            assert!(c.next_status_probe(0, ms).is_none());
        }
        observe(c, 0, 0x17e, &[25, 1, 0x22, 5, 5], 580);
        // Returning peer: block warmup must confirm its identity and addressing again.
        for b in [
            &[0, 0, 0x7f, 0x49, 0x9d, 1, 0xca, 4, 1, 1][..],
            &[0xd0, 0, 1, 1],
            &[0xc0, 0, 1, 3],
        ] {
            observe(c, 0, message::BLOCK_REPORT, b, 580);
        }
        let mut found = false;
        for ms in (580_000..600_000).step_by(8) {
            found |= c.next_status_probe(0, ms).is_some();
        }
        assert!(found);
    });
}

#[test]
fn independent_block_rotation_checks_trusted_values_without_invalidating_them() {
    check(|c| {
        observe(
            c,
            1,
            message::BLOCK_REPORT,
            &[0, 0, 0x3f, 1, 2, 3, 4, 5, 6],
            185,
        );
        observe(c, 1, message::BLOCK_REPORT, &[0x14, 0, 2, 0, 1], 185);
        let before = c.state.generation;
        let mut reads = std::vec::Vec::new();
        for ms in (185_000..218_000).step_by(8) {
            c.presence_time(ms / 1000);
            if let Some(r) = c.next_block_verify(1, ms) {
                reads.push((ms, r));
            }
            assert!(c.next_block_verify(0, ms).is_none());
        }
        assert!(reads.len() >= 2);
        assert!(reads.windows(2).all(|w| w[1].0 - w[0].0 >= 12_000));
        for block in [0, 0x14] {
            assert!(reads.iter().any(|(_, r)| {
                *r == Request::new(1, &[0x2d, 0x70, 0, 11, block, 0, 1, 2, 0, 0, 0, 0, 0, 0, 0])
                    .unwrap()
            }));
        }
        assert_eq!(c.state.generation, before);
    });
}

#[test]
fn observed_channel_and_extra_snow_keys_are_verified_even_without_a_model_profile() {
    check(|c| {
        observe(c, 0, 0x1f5, &[1, 2, 4, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0], 65);
        observe(c, 0, 0x1f2, &[1, 2, 4, 1, 1, 0], 65);
        observe(c, 0, 0x17e, &[10, 2, 0x24, 4, 5, 0x22, 5, 5], 65);
        observe(c, 0, 0x323, &[0, 0, 40, 1, 5, 40], 65);
        let mut reads = std::vec::Vec::new();
        for ms in (65_000..105_000).step_by(8) {
            c.presence_time(ms / 1000);
            if let Some(req) = c.next_status_probe(0, ms) {
                reads.push(req);
            }
        }
        for body in [
            &[0x1f, 0x40, 0, 3, 1, 2, 4][..],
            &[0x17, 0xf0, 0, 4, 2, 2, 0x24, 0x22],
            &[0x32, 0x20, 0, 9, 1, 0, 0, 0x40, 0, 4, 0, 0, 0],
        ] {
            assert_eq!(
                reads
                    .iter()
                    .filter(|r| **r == Request::new(0, body).unwrap())
                    .count(),
                1,
                "{body:x?}"
            );
        }
    });
}

#[test]
fn master_presence_maps_and_empty_heartbeats_survive_pool_compaction() {
    check(|c| {
        for (id, body) in [
            (0x3ff, &[][..]),
            (0x3ff, &[1]),
            (0x200, &[1]),
            (0x200, &[2]),
            (0x3ff, &[1, 2, 3]),
            (0x3ff, &[]),
            (0x32f, &[1, 0, 0]),
        ] {
            c.status.observe(Endpoint::at(0, 1, 2), id, body, 3);
        }
        let values = rows(c);
        assert_eq!(values.len(), 3);
        for end in [&[0xff, 3][..], &[0xff, 3, 1, 2, 3], &[0, 2, 2]] {
            assert!(values.iter().any(|r| &r[16..] == end));
        }
    });
}
