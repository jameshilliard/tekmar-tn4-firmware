extern crate std;
use super::*;
use crate::tn4::tx::{Mode, Request, Sender};

fn request(c: &mut Cache, cursor: u16) -> Vec<u8, 96> {
    let r = c.status_handle(
        &Call {
            method: method::NORMAL_STATUS_CACHE,
            service: service::REQUEST,
            body: &[1, cursor as u8, (cursor >> 8) as u8],
        },
        0,
    );
    Vec::from_slice(&r.payload()[5..]).unwrap()
}
pub(super) fn rows(c: &mut Cache) -> std::vec::Vec<std::vec::Vec<u8>> {
    let mut cursor = 0;
    let mut out = std::vec::Vec::new();
    loop {
        let r = request(c, cursor);
        assert_eq!(&r[..3], &[1, cursor as u8, (cursor >> 8) as u8]);
        if r.len() == 3 {
            return out;
        }
        let slot = u16::from_le_bytes([r[3], r[4]]);
        assert!(slot >= cursor);
        cursor = slot + 1;
        out.push(r[5..].to_vec());
    }
}
fn observe(c: &mut Cache, port: usize, id: u32, body: &[u8], t: u32) {
    c.presence_time(t);
    c.observe(port, &frame(id, 2, body), t * 1000, false);
}

fn directory(c: &mut Cache) -> [u8; 46] {
    let r = c.status_handle(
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
fn announcements_survive_without_accepting_commands_or_short_reports() {
    check(|c| {
        for (id, data) in [
            (0x2ef, &[3][..]),
            (0x2ff, &[2, 30, 0]),
            (0x337, &[80]),
            (0x37f, &[7]),
        ] {
            c.observe(0, &frame(id, 0, data), 1, true);
            observe(c, 0, id, &data[..data.len() - 1], 2);
            assert!(rows(c).is_empty());
        }
        for (id, data) in [
            (0x2ef, &[3][..]),
            (0x2ff, &[2, 30, 0, 77]),
            (0x337, &[80]),
            (0x37f, &[7]),
        ] {
            observe(c, 0, id, data, 3);
        }
        observe(c, 0, 0x337, &[79], 4);
        let r = rows(c);
        assert_eq!(r.len(), 4);
        assert_eq!(&r[1][14..], &[2, 30, 0, 77]);
        assert_eq!(&r[2][14..], &[79]);
        assert_eq!(&directory(c)[40..44], &[2, 0, 2, 0]);
    });
}

#[test]
fn alternating_air_reports_keep_both_channels_only_for_the_current_role() {
    check(|c| {
        for (flags, t) in [(1, 3), (33, 4), (1, 5)] {
            observe(c, 0, 0x36f, &[flags, 1, 2, t, 0, 0, 0, 0], t.into());
        }
        let r = rows(c);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0][17], r[1][17]), (5, 4));
        observe(c, 0, 0x36f, &[2; 7], 6);
        assert_eq!(rows(c), r);
        observe(c, 0, 0x36f, &[2; 8], 7);
        assert_eq!(rows(c).len(), 1);
        observe(c, 0, 0x36a, &[0x82, 2], 8);
        observe(c, 0, 0x377, &[2; 13], 9);
        assert_eq!(rows(c).len(), 2);
        assert!(rows(c).iter().all(|r| r[12] != 0x6f));
    });
}

#[test]
fn dynamic_values_schedule_verification_without_changing_report_bytes() {
    check(|c| {
        observe(c, 0, 0x2e7, &id(107201, 1234), 1);
        let sensor = c
            .observe(0, &frame(0x2e7, 2, &[0x16, 0, 7, 1, 20, 6]), 2, false)
            .unwrap();
        let relay = c
            .observe(0, &frame(0x2e7, 2, &[0x1b, 0, 1, 0]), 3, false)
            .unwrap();
        observe(c, 0, 0x1f2, &[1, 3, 0, 1, 1, 0], 4);
        observe(c, 0, 0x36f, &[0, 3, 42, 20, 6, 9, 0, 0], 5);
        assert!(c.store.trusted(sensor) && c.store.trusted(relay));
        observe(c, 0, 0x1f2, &[1, 2, 0, 1, 1, 0], 6);
        observe(c, 0, 0x36f, &[0, 3, 42, 21, 6, 9, 0, 0], 7);
        assert_eq!(c.store.value(relay), Some((1, &[0][..], false)));
        assert_eq!(c.store.value(sensor), Some((7, &[1, 20, 6][..], false)));
        observe(c, 0, 0x2e7, &[0x1b, 0, 1, 100], 8);
        assert_eq!(c.store.value(relay), Some((1, &[100][..], true)));
    });
}

#[test]
fn optional_scan_keys_yield_to_operating_state_even_when_recently_seen() {
    check(|c| {
        for i in 0..u8::MAX {
            observe(c, 0, 0x17e, &[9 + 8 * (i / 22), 1, 1 + i % 22, i, 0xff], 1);
        }
        observe(c, 0, 0x17e, &[9, 1, 2, 1, 0xff], 10);
        let d = directory(c);
        assert_eq!(u16::from_le_bytes([d[3], d[4]]), 255);
        assert_eq!(
            u16::from_le_bytes([d[30], d[31]]) as usize,
            crate::device_pool::BYTES
        );
        let initial_bytes = u16::from_le_bytes(d[24..26].try_into().unwrap());
        assert_eq!(initial_bytes, 255 * 9 + 79 * 5);
        observe(c, 0, 0x367, &[1, 0, 0], 11);
        let d = directory(c);
        assert_eq!(u16::from_le_bytes([d[3], d[4]]), 256);
        assert_eq!(u16::from_le_bytes([d[24], d[25]]), initial_bytes + 12);
        assert_eq!(&d[26..30], &[0; 4]);
        assert_eq!(&d[32..], &[255, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        let all = rows(c);
        assert_eq!(all.len(), 256);
        assert!(all.iter().any(|r| r.ends_with(&[9, 1, 2, 1, 0xff])));
        assert!(all.iter().any(|r| r.ends_with(&[0x67, 3, 1, 0, 0])));
        c.status_handle(
            &Call {
                method: method::NORMAL_STATUS_CACHE,
                service: service::UPDATE,
                body: &[1],
            },
            0,
        );
        observe(c, 0, 0x17e, &[9, 1, 0x19, 4, 5], 12);
        let delta = c.status_report().unwrap();
        assert_eq!(&delta.payload()[5..8], &[1, 0, 1]);
        assert_eq!(request(c, 256)[3..5], [0, 1]);
        assert_eq!(directory(c)[32..34], [0, 1]);
        // Under real byte pressure an optional unchanged sample goes first.
        super::pressure::fill(c);
        c.make_room(1, None).unwrap();
        let removal = c.status_report().unwrap();
        assert_eq!(&removal.payload()[5..8], &[4, 1, 0]);
        assert_eq!(directory(c)[26..30], [1, 0, 0, 0]);
        let all = rows(c);
        assert!(!all.iter().any(|r| r.ends_with(&[9, 1, 2, 1, 0xff])));
        assert!(all.iter().any(|r| r.ends_with(&[9, 1, 1, 0, 0xff])));
        observe(c, 0, 0x17e, &[9, 1, 2, 1, 0xff], 13);
        assert!(rows(c).iter().any(|r| r.ends_with(&[9, 1, 2, 1, 0xff])));
    });
}

#[test]
fn additional_snow_groups_fall_back_to_the_pool_and_free_on_readdress() {
    check(|c| {
        for n in 1..=9 {
            observe(c, 0, 0x17e, &[8 * n + 1, 1, 0x22, n, 0x80], 1);
        }
        assert_eq!(&directory(c)[24..26], &[9 * 9 + 5, 0]);
        observe(c, 0, 0x17e, &[73, 1, 0x22, 9, 0xff], 2);
        assert_eq!(&rows(c)[8][14..], &[73, 1, 0x22, 9, 0xff]);
        c.readdress_snowmelt(Endpoint::at(0, 1, 2));
        observe(c, 0, 0x17e, &[73, 1, 0x22, 9, 0], 3);
        let d = directory(c);
        assert_eq!(d[3], 1);
        assert_eq!(&d[24..26], &[9, 0]);
    });
}

#[test]
fn status_can_borrow_past_the_old_payload_limit_and_return_space_on_shrink() {
    check(|c| {
        let path = Endpoint::at(0, 1, 2);
        let mut report = [7; 63];
        for i in 0..9 {
            report[0] = i << 4;
            c.observe_status(path, 0x24f, &report, 1);
        }
        c.observe_status(path, 0x1f5, &[1; 13], 1);
        report[0] = 0x90;
        c.observe_status(path, 0x24f, &report, 2);
        let d = directory(c);
        assert_eq!(d[3], 11);
        assert_eq!(&d[13..17], &0u32.to_le_bytes());
        assert_eq!(&d[24..26], &742u16.to_le_bytes());
        assert_eq!(&d[26..30], &0u32.to_le_bytes());
        c.observe_status(path, 0x24f, &report[..20], 3);
        let d = directory(c);
        assert_eq!(&d[24..26], &699u16.to_le_bytes());
        assert_eq!(&d[26..30], &0u32.to_le_bytes());
        assert_eq!(&d[32..], &[0, 0, 1, 0, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0]);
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
            assert_eq!(r[0][8], 2);
            assert_eq!(&r[0][12..21], &[id as u8, 1, 1, 2, 4, 1, 1, 0, 0xaa]);
            assert_eq!(&r[0][21..], &discovery[3..10]);
        }
        observe(c, 0, 0x1f3, &[1, 2, 4, 5, 7, 8], 4);
        assert_eq!(rows(c)[0][8], 0);
        observe(c, 0, 0x1f5, &discovery, 5);
        c.gap(0, 6000);
        observe(c, 0, 0x1f2, &[1, 2, 4, 1, 1, 0], 7);
        assert_eq!(&rows(c)[0][8..], &[0, 0, 1, 2, 0xf2, 1, 1, 2, 4, 1, 1, 0]);
        observe(c, 0, 0x1f5, &discovery, 8);
        let mut extended = [0xaa; 63];
        extended[..4].copy_from_slice(&[1, 2, 4, 1]);
        observe(c, 0, 0x1f3, &extended, 9);
        assert_eq!(&rows(c)[0][14..], &extended);
        assert_eq!(rows(c)[0][8], 0);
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
                .find(|r| r[14..17] == [addr, 1, key])
                .unwrap()
        };
        for (a, k, seen, word) in [
            (9, 0x19, 8, [3, 0]),
            (9, 0x22, 7, [4, 5]),
            (10, 0x22, 6, [2, 5]),
        ] {
            let r = find(a, k);
            assert_eq!(&r[4..8], &u32::to_le_bytes(seen));
            assert_eq!(&r[8..14], &[0, 0, 1, 2, 0x7e, 1]);
            assert_eq!(&r[17..], &word);
            assert_eq!(&r[..4], &4u32.to_le_bytes());
        }
        c.gap(0, 10000);
        assert!(rows(c).iter().all(|r| r[8] == 1));
        observe(c, 0, 0x17e, &[9, 1, 0x19, 3, 0], 12);
        assert_eq!(rows(c).iter().filter(|r| r[8] == 0).count(), 1);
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
                .any(|r| r[9] == 0 && r[12..] == [0xd7, 3, 0, 0x80])
        );
        assert!(
            list.iter()
                .any(|r| r[9] == 1 && r[12..] == [0xd7, 3, 88, 5])
        );
        assert!(list.iter().any(|r| r[12..] == [0xf3, 1, 1, 2, 3, 1, 1, 0]));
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
        c.status_handle(&on, 0);
        observe(c, 0, 0x17e, &[9, 2, 0x19, 2, 0, 0x22, 4, 5], 1);
        for (seq, key) in [(1u32, 0x19), (2, 0x22)] {
            let r = c.status_report().unwrap();
            let data = &r.payload()[5..];
            assert_eq!(data[0], 1);
            assert_eq!(&data[3..7], &seq.to_le_bytes());
            assert_eq!(data[19], key);
        }
        observe(c, 0, 0x17e, &[9, 1, 0x22, 4, 5], 2);
        assert!(c.status_report().is_none());
        observe(c, 0, 0x17e, &[9, 1, 0x22, 5, 5], 3);
        observe(c, 0, 0x17e, &[9, 1, 0x22, 6, 5], 4);
        assert_eq!(&c.status_report().unwrap().payload()[5..], &[3]);
        assert!(c.status_report().is_none());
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
        assert!(rows(c).iter().all(|r| r[8] == 1));
        c.observe(0, &frame(0x367, 2, &[1, 0, 0]), end + 800, false);
        c.observe(0, &frame(0x367, 6, &[1, 0, 0]), end + 1100, false);
        let list = rows(c);
        assert_eq!(list.len(), 3);
        assert_eq!(list.iter().filter(|r| r[8] == 1).count(), 1);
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
        let before = c.state.changes.generation;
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
        assert_eq!(c.state.changes.generation, before);
    });
}

#[test]
fn other_routes_cannot_cancel_queued_probes_but_owner_changes_can() {
    check(|c| {
        for port in 0..PORT_COUNT {
            observe(c, port, 0x2e7, &id(107201, 1234), 185);
            assert!(
                (185_000..195_000)
                    .step_by(8)
                    .any(|t| c.next_block_verify(port, t).is_some())
            );
        }
        for port in 0..PORT_COUNT {
            assert!(c.status_probe_current(port));
            c.observe(port, &frame(0x2e7, 3, &[0x14, 0, 2, 1]), 195001, false);
            assert!(c.status_probe_current(port));
            observe(c, port, 0x367, &[1, 1, 0], 196);
            assert!(!c.status_probe_current(port));
        }
    });
}

#[test]
fn gap_prioritizes_one_discovery_per_peer_before_routine_verification() {
    check(|c| {
        observe(c, 0, 0x2e7, &id(107201, 1234), 65);
        for n in 0..5 {
            observe(c, 0, 0x1f5, &[1, 2, n, 5, 0, 0, 0, 0, 0, 0, 1, 0, 0], 65);
        }
        for ms in (65000..125000).step_by(8) {
            c.next_status_probe(0, ms);
        }
        c.gap(0, 126000);
        let mut count = 0;
        for ms in (126000..150000).step_by(8) {
            if let Some(r) = c.next_status_probe(0, ms) {
                assert_eq!(r, Request::new(0, &[0x1f, 0x60, 0, 2, 1, 2]).unwrap());
                c.status_probe_sent(0, ms);
                count += 1;
            }
        }
        assert_eq!(count, 1);
        assert!(rows(c).iter().all(|r| r[8] == 1));
    });
}

#[test]
fn cancelled_io_repair_requalifies_before_the_ordinary_sweep_resumes() {
    check(|c| {
        observe(c, 0, 0x2e7, &id(107201, 1234), 65);
        observe(c, 0, 0x1f5, &[1, 2, 0, 5, 0, 0, 0, 0, 0, 0, 1, 0, 0], 65);
        for ms in (65_000..125_000).step_by(8) {
            if c.next_status_probe(0, ms).is_some() {
                c.status_probe_sent(0, ms);
            }
        }
        c.gap(0, 126_000);
        let discovery = Request::new(0, &[0x1f, 0x60, 0, 2, 1, 2]).unwrap();
        for ms in [126_000, 128_000, 130_000] {
            assert_eq!(c.next_status_probe(0, ms), Some(discovery.clone()));
            if ms == 130_000 {
                c.status_probe_sent(0, ms);
            } else {
                if ms == 128_000 {
                    c.invalidate_probe(Endpoint::at(0, 1, 2));
                }
                c.status_probe_cancelled(0);
                assert!(!c.status_probe_current(0));
            }
        }
        assert!(
            (132_000..150_000)
                .step_by(8)
                .all(|ms| c.next_status_probe(0, ms).is_none())
        );
        assert_eq!(rows(c)[0][8], 1); // TX alone is not evidence of fresh data.
    });
}

#[test]
fn returning_peer_prioritizes_only_its_old_samples_until_reconfirmed() {
    check(|c| {
        let rh = [0, 0, 40, 1, 5, 40];
        let snow = [9, 1, 0x22, 42, 0];
        observe(c, 0, 0x323, &rh, 1);
        observe(c, 0, 0x17e, &snow, 1);
        c.observe(0, &frame(0x323, 3, &rh), 2_000, false);
        observe(c, 0, 0x2e7, &id(107201, 1234), 170);
        let flags = |c: &mut Cache| rows(c).iter().map(|r| r[8]).collect::<std::vec::Vec<_>>();
        assert_eq!(flags(c), [4, 4, 0]);
        let first = c.next_status_probe(0, 170_000).unwrap();
        assert_eq!(
            &Sender::new(&first, 0, Mode::Normal).body()[..2],
            &[0x32, 0x20]
        );
        c.status_probe_sent(0, 170_000);
        let second = c.next_status_probe(0, 172_000).unwrap();
        assert_eq!(
            &Sender::new(&second, 0, Mode::Normal).body()[4..],
            &[1, 1, 0x22]
        );
        c.status_probe_sent(0, 172_000);
        assert_eq!(flags(c), [4, 4, 0]);
        observe(c, 0, 0x323, &rh, 173);
        assert_eq!(flags(c), [0, 4, 0]);
        c.gap(0, 174_000);
        assert_eq!(flags(c), [1, 5, 1]);
        observe(c, 0, 0x17e, &snow, 175);
        assert_eq!(flags(c), [1, 0, 1]);
    });
}

#[test]
fn a_second_return_can_repair_an_earlier_slot_during_the_same_pass() {
    check(|c| {
        let rh = [0, 0, 40, 1, 5, 40];
        observe(c, 0, 0x323, &rh, 1);
        c.observe(0, &frame(0x323, 3, &rh), 1_000, false);
        c.presence_time(165);
        c.observe(0, &frame(0x2e7, 3, &id(107201, 1234)), 165_000, false);
        let first = c.next_status_probe(0, 165_100).unwrap();
        assert_eq!(Sender::new(&first, 0, Mode::Normal).body()[9], 8);
        c.status_probe_sent(0, 165_100);
        c.observe(0, &frame(0x323, 3, &rh), 165_200, false);
        observe(c, 0, 0x2e7, &id(107201, 1234), 166);
        let second = c.next_status_probe(0, 167_100).unwrap();
        assert_eq!(Sender::new(&second, 0, Mode::Normal).body()[9], 4);
        c.status_probe_cancelled(0);
        assert_eq!(c.next_status_probe(0, 169_100), Some(second));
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
            c.observe_status(Endpoint::at(0, 1, 2), id, body, 3);
        }
        let values = rows(c);
        assert_eq!(values.len(), 3);
        for end in [&[0xff, 3][..], &[0xff, 3, 1, 2, 3], &[0, 2, 2]] {
            assert!(values.iter().any(|r| &r[12..] == end));
        }
    });
}
