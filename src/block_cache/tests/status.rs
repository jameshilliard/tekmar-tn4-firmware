extern crate std;
use super::*;
use crate::tn4::tx::{Mode, Request, Sender};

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

fn directory(c: &mut Cache) -> [u8; 51] {
    let r = c.status.handle(
        &Call {
            method: method::NORMAL_STATUS_CACHE,
            service: service::REQUEST,
            body: &[],
        },
        0,
    );
    r.payload()[5..].try_into().unwrap()
}

#[test]
fn optional_scan_keys_yield_to_operating_state_even_when_recently_seen() {
    check(|c| {
        for i in 0..100 {
            observe(c, 0, 0x17e, &[9 + 8 * (i / 20), 1, 1 + i % 20, i, 0xff], 1);
        }
        observe(c, 0, 0x17e, &[9, 1, 2, 1, 0xff], 10);
        let d = directory(c);
        assert_eq!(&d[..3], &[0, 100, 100]);
        assert_eq!(&d[32..36], &[0x6c, 2, 0, 0]);
        c.status.handle(
            &Call {
                method: method::NORMAL_STATUS_CACHE,
                service: service::UPDATE,
                body: &[1],
            },
            0,
        );
        observe(c, 0, 0x367, &[1, 0, 0], 11);
        assert_eq!(&c.status.report().unwrap().payload()[5..], &[3]);
        observe(c, 0, 0x17e, &[9, 1, 2, 1, 0xff], 12);
        let d = directory(c);
        assert_eq!(&d[15..23], &1u64.to_le_bytes());
        assert_eq!(&d[34..36], &5u16.to_le_bytes());
        assert_eq!(&d[36..44], &1u64.to_le_bytes());
        assert_eq!(&d[44..], &[99, 0, 0, 1, 0, 0, 0]);
        let all = rows(c);
        assert!(!all.iter().any(|r| r.ends_with(&[9, 1, 2, 1, 0xff])));
        assert!(all.iter().any(|r| r.ends_with(&[9, 1, 1, 0, 0xff])));
        assert!(all.iter().any(|r| r.ends_with(&[0x67, 3, 1, 0, 0])));
    });
}

#[test]
fn additional_snow_groups_fall_back_to_the_pool_and_free_on_readdress() {
    check(|c| {
        for n in 1..=9 {
            observe(c, 0, 0x17e, &[8 * n + 1, 1, 0x22, n, 0x80], 1);
        }
        assert_eq!(&directory(c)[34..36], &[7, 0]);
        observe(c, 0, 0x17e, &[73, 1, 0x22, 9, 0xff], 2);
        assert_eq!(&rows(c)[8][18..], &[73, 1, 0x22, 9, 0xff]);
        c.status.readdress_snowmelt(Endpoint::at(0, 1, 2));
        observe(c, 0, 0x17e, &[73, 1, 0x22, 9, 0], 3);
        let d = directory(c);
        assert_eq!(d[2], 1);
        assert_eq!(&d[34..36], &[0, 0]);
    });
}

#[test]
fn pool_pressure_does_not_evict_unrelated_rows_for_an_impossible_admission() {
    check(|c| {
        let path = Endpoint::at(0, 1, 2);
        let mut report = [7; 63];
        for i in 0..9 {
            report[0] = i << 4;
            c.status.observe(path, 0x24f, &report, 1);
        }
        c.status.observe(path, 0x1f5, &[1; 13], 1);
        report[0] = 0x90;
        c.status.observe(path, 0x24f, &report, 2);
        let d = directory(c);
        assert_eq!(d[2], 10);
        assert_eq!(&d[15..23], &1u64.to_le_bytes());
        assert_eq!(&d[34..36], &600u16.to_le_bytes());
        assert_eq!(&d[36..44], &0u64.to_le_bytes());
        c.status.observe(path, 0x24f, &report[..20], 3);
        let d = directory(c);
        assert_eq!(&d[34..36], &607u16.to_le_bytes());
        assert_eq!(&d[36..44], &1u64.to_le_bytes());
        assert_eq!(&d[44..], &[0, 0, 0, 0, 10, 0, 0]);
    });
}

#[test]
fn io_channel_merges_metadata_without_fabricating_a_wire_report() {
    check(|c| {
        let discovery = [1, 2, 4, 6, b'x', 0, 0xff, 0, 0, 0, 1, 0, 0];
        observe(c, 0, 0x1f5, &discovery, 1);
        for (id, t) in [(0x1f2, 2), (0x1f3, 3)] {
            observe(c, 0, id, &[1, 2, 4, 1, 1, 0, 0xaa], t);
            let r = rows(c);
            assert_eq!(r.len(), 1);
            assert_eq!(r[0][12], 2);
            assert_eq!(&r[0][16..25], &[id as u8, 1, 1, 2, 4, 1, 1, 0, 0xaa]);
            assert_eq!(&r[0][25..], &discovery[3..10]);
        }
        observe(c, 0, 0x1f3, &[1, 2, 4, 5, 7, 8], 4);
        assert_eq!(rows(c)[0][12], 0);
        observe(c, 0, 0x1f5, &discovery, 5);
        c.gap(0, 6000);
        observe(c, 0, 0x1f2, &[1, 2, 4, 1, 1, 0], 7);
        assert_eq!(&rows(c)[0][12..], &[0, 0, 1, 2, 0xf2, 1, 1, 2, 4, 1, 1, 0]);
        observe(c, 0, 0x1f5, &discovery, 8);
        let mut extended = [0xaa; 63];
        extended[..4].copy_from_slice(&[1, 2, 4, 1]);
        observe(c, 0, 0x1f3, &extended, 9);
        assert_eq!(&rows(c)[0][18..], &extended);
        assert_eq!(rows(c)[0][12], 0);
    });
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
fn initializing_snow_controller_gets_one_delayed_pass_without_holding_other_reads() {
    check(|c| {
        observe(c, 0, 0x2e7, &id(105801, 1226), 60);
        observe(c, 0, 0x2e7, &[0xd0, 0, 1, 1], 60);
        observe(c, 0, 0x2e7, &[0xc0, 0, 1, 3], 60);
        observe(c, 0, 0x17e, &[25, 3, 1, 0, 0, 0x24, 2, 0, 0x22, 4, 5], 60);
        observe(c, 0, 0x3df, &[], 60);
        c.observe(0, &frame(0x3df, 3, &[]), 61000, false);
        let mut directed = std::vec::Vec::new();
        let mut other = 0;
        for ms in (60_000..130_000).step_by(8) {
            c.presence_time(ms / 1000);
            if let Some(r) = c.next_status_probe(0, ms) {
                let tx = Sender::new(&r, 0, Mode::Normal);
                if tx.body().starts_with(&[0x17, 0xf0]) {
                    assert!(ms >= 100_000);
                    directed.push(tx.body()[4..].to_vec());
                } else {
                    assert!(ms < 100_000);
                    other += 1;
                }
            }
        }
        assert_eq!(other, 7);
        assert_eq!(directed.len(), 2);
        assert_eq!(
            directed[0],
            [17, 8, 0x19, 0x22, 0x1b, 0x23, 0x2d, 0x2a, 0x2e, 0x27]
        );
        assert_eq!(directed[1], [17, 1, 0x24]);
    });
}

#[test]
fn stage_cancelled_before_sof_does_not_consume_the_line_turn() {
    check(|c| {
        c.presence_time(60);
        for node in [5, 8] {
            c.observe(0, &frame(0x2e7, node, &id(107201, 1234)), 60000, false);
        }
        let mut attempts = std::vec::Vec::new();
        for ms in (60_000..90_000).step_by(8) {
            if let Some(req) = c.next_status_probe(0, ms) {
                let tx = Sender::new(&req, 0, Mode::Normal);
                if tx.body().starts_with(&[0x35, 0xf0]) {
                    attempts.push(tx.body()[6]);
                    if attempts.len() == 1 {
                        c.status_probe_cancelled(0);
                        assert!(!c.stage_replies_pending(0, ms));
                    }
                }
            }
        }
        attempts.sort();
        assert_eq!(attempts, [16, 128]);
    });
}

#[test]
fn stage_refresh_uses_one_real_node_on_each_qualified_line() {
    for (product, j, node, mask) in [
        (107201, 1234, 1, [1, 0, 0]),
        (105102, 1222, 10, [0, 2, 0]),
        (105102, 1336, 24, [0, 0, 128]),
    ] {
        check(|c| {
            c.presence_time(60);
            c.observe(0, &frame(0x2e7, node, &id(product, j)), 60000, false);
            for other in [5, 8] {
                c.observe(1, &frame(0x2e7, other, &id(107201, 1234)), 60000, false);
            }
            // No previous stage reports are required. Even a fresh one must
            // not suppress independent verification of the rest of the line.
            c.observe(1, &frame(0x367, 5, &[1, 8, 0]), 60001, false);
            let mut count = [0; 2];
            for ms in (60_000..130_000).step_by(8) {
                c.presence_time(ms / 1000);
                for (p, n) in count.iter_mut().enumerate() {
                    if let Some(r) = c.next_status_probe(p, ms) {
                        let tx = Sender::new(&r, 0, Mode::Normal);
                        if tx.body().starts_with(&[0x35, 0xf0]) {
                            assert_eq!(&tx.body()[..6], &[0x35, 0xf0, 0, 5, 0, 0]);
                            if p == 0 {
                                assert_eq!(tx.body()[6..], mask);
                            } else {
                                assert!(matches!(&tx.body()[6..], [16, 0, 0] | [128, 0, 0]));
                            }
                            *n += 1;
                        }
                    }
                }
            }
            assert_eq!(count, [1, 1]);
        });
    }
}

#[test]
fn no_stage_refresh_for_unknown_stale_or_indirect_devices() {
    check(|c| {
        c.presence_time(60);
        for (node, product, j) in [
            (1, 105801, 1226), // 654
            (2, 107201, 1336), // mismatched product and J
            (3, 105102, 0),
            (25, 107201, 1234),
            (31, 104103, 1206), // 402
        ] {
            c.observe(0, &frame(0x2e7, node, &id(product, j)), 60000, false);
        }
        observe(c, 1, 0x2e7, &id(107201, 1234), 60);
        c.gap(1, 60001);
        observe(c, 2, 0x2e7, &id(105102, 1336), 60);
        c.routes.master(2, 2, &[1, 2]); // The stored subnet (1) isn't direct.
        for ms in (60_000..120_000).step_by(8) {
            c.presence_time(ms / 1000);
            for p in 0..3 {
                if let Some(r) = c.next_status_probe(p, ms) {
                    let tx = Sender::new(&r, 0, Mode::Normal);
                    assert!(!tx.body().starts_with(&[0x35, 0xf0]), "port {p}");
                }
            }
        }
    });
}

#[test]
fn stage_refresh_leaves_room_for_peers_and_only_actual_reports_repair_rows() {
    check(|c| {
        observe(c, 0, 0x367, &[1, 8, 0], 175);
        observe(c, 0, 0x367, &[1, 9, 0], 175);
        c.gap(0, 176000);
        observe(c, 0, 0x2e7, &id(105102, 1336), 180);
        let expected = Request::new(0, &[0x35, 0xf0, 0, 5, 0, 0, 2, 0, 0]).unwrap();
        let ms = (180_000..205_000)
            .step_by(8)
            .find(|&ms| c.next_status_probe(0, ms).as_ref() == Some(&expected))
            .unwrap();
        let end = ms + 600;
        c.status_probe_sent(0, end);
        assert!(rows(c).iter().all(|r| r[12] == 1));
        c.observe(0, &frame(0x367, 2, &[1, 0, 0]), end + 800, false);
        c.observe(0, &frame(0x367, 6, &[1, 0, 0]), end + 1100, false);
        let list = rows(c);
        assert_eq!(list.len(), 3);
        assert_eq!(list.iter().filter(|r| r[12] == 1).count(), 1);
        for t in (end + 1200..end + 15_000).step_by(8) {
            assert!(!c.warm_due(0, t));
            assert!(c.next_status_probe(0, t).is_none());
            assert!(c.next_block_verify(0, t).is_none());
        }
        assert!(c.warm_due(0, end + 15_000));
        assert!(
            (end + 15_000..end + 25_000)
                .step_by(8)
                .any(|t| c.next_status_probe(0, t).is_some())
        );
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
        observe(c, 0, 0x1f3, &[1, 2, 5, 0, 0, 0], 65);
        observe(c, 0, 0x1f5, &[1, 2, 6, 7, 0, 0, 0, 0, 0, 0, 255, 0, 0], 65);
        observe(c, 0, 0x17e, &[10, 2, 0x24, 4, 5, 0x22, 5, 5], 65);
        observe(c, 0, 0x323, &[0, 0, 40, 1, 5, 40], 65);
        let mut reads = std::vec::Vec::new();
        for ms in (65_000..105_000).step_by(8) {
            c.presence_time(ms / 1000);
            if let Some(req) = c.next_status_probe(0, ms) {
                reads.push(req);
            }
        }
        assert_eq!(reads.len(), 9);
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
