use super::*;
use crate::tn4::tx::{Mode, Outcome, Sender};

fn offer(c: &mut Cache, p: usize, ms: u32) -> Option<[u8; 11]> {
    if !c.warm_due(p, ms) {
        return None;
    }
    let r = c.next_warm(p, ms)?;
    let s = Sender::new(&r, 0, Mode::Normal);
    assert_eq!(&s.body()[..4], &[0x2d, 0x70, 0, 11]);
    Some(s.body()[4..].try_into().unwrap())
}

#[test]
fn incomplete_wire_attempts_back_off_and_an_ack_does_not_identify_a_peer() {
    for terminal in [Outcome::Late, Outcome::NoAck, Outcome::Ack] {
        check(|c| {
            c.observe(0, &frame(message::MASTER_PRESENT, 31, &[]), 10, false);
            let req = offer(c, 0, 300).unwrap();
            c.warm_finished(0, 300, Some(Outcome::Late));
            assert!(offer(c, 0, 1299).is_none());
            assert_eq!(offer(c, 0, 1300), Some(req));
            c.warm_finished(0, 1300, Some(Outcome::EchoMismatch));
            assert!(offer(c, 0, 3299).is_none());
            assert_eq!(offer(c, 0, 3300), Some(req));
            c.warm_finished(0, 3300, Some(terminal));
            let directed = offer(c, 0, 4400).unwrap();
            assert_eq!(&directed[..7], &[0, 0, 1, 0, 0, 0, 64]);
            c.warm_finished(0, 4400, Some(Outcome::Ack));
            assert!(offer(c, 0, 5500).is_none());
            assert!(!c.warm_due(0, 30_000));
            assert_eq!(offer(c, 0, 65_000), Some(req));
            c.warm_finished(0, 65_000, Some(Outcome::Ack));
            c.observe(
                0,
                &frame(message::BLOCK_REPORT, 31, &id(999, 1)),
                65_100,
                false,
            );
            for step in 0..=2 * SLOTS {
                assert!(offer(c, 0, 66_100 + 4 * step as u32).is_none());
            }
            assert!(!c.warm_due(0, 9_000_000));
        });
    }
}

#[test]
fn lost_replies_do_not_block_later_work_and_only_missing_blocks_are_retried() {
    check(|c| {
        let observe = |c: &mut Cache, body: &[u8]| {
            c.observe(0, &frame(message::BLOCK_REPORT, 3, body), 1, false)
        };
        observe(c, &id(107201, 1234));
        observe(c, &[0x15, 0, 0]); // An empty support mask is still a reply.
        let mut seen = [0; 256];
        let mut discoveries = 0;
        for ms in (251..1_200_000).step_by(10) {
            if let Some(req) = offer(c, 0, ms) {
                c.warm_finished(0, ms, Some(Outcome::Ack));
                assert_eq!(req[2], 1);
                if req[0] == 0 {
                    assert_eq!(&req[3..7], &[255, 255, 255, 127]);
                    discoveries += 1;
                    c.observe(
                        0,
                        &frame(message::BLOCK_REPORT, 3, &id(107201, 1234)),
                        ms + 1,
                        false,
                    );
                } else {
                    assert_eq!(&req[3..], &[4, 0, 0, 0, 0, 0, 0, 0]);
                    seen[usize::from(req[0])] += 1;
                    if req[0] != 3 || seen[3] == 4 {
                        // The fourth attempt finally succeeds, after several recovery passes.
                        c.observe(
                            0,
                            &frame(message::BLOCK_REPORT, 3, &[req[0], 0, 1, 0]),
                            ms + 1,
                            false,
                        );
                    }
                }
            }
        }
        assert_eq!(discoveries, 1);
        assert_eq!(seen[3], 4);
        assert_eq!(
            (seen[0x37], seen[0xb0], seen[0x15], seen[0xff]),
            (1, 1, 0, 0)
        );
        assert!(seen.iter().skip(4).all(|&n| n <= 1));
        assert!(!c.warm_due(0, 3_000_000));
        observe(c, &id(107201, 1234));
        assert!(!c.warm_due(0, 3_000_000));
    });
}

#[test]
fn parent_masks_and_confirmed_aliases_control_indexed_reads() {
    check(|c| {
        let loops = [1, 2];
        for (p, s) in [(0, 1u8), (1, 2)] {
            let mut f = frame(message::MASTER_PRESENT, 31, &loops);
            let mut h = u32::from_be_bytes(f[..4].try_into().unwrap());
            h ^= u32::from(1 ^ s) << tn4::SUBNET_SHIFT;
            f[..4].copy_from_slice(&h.to_be_bytes());
            c.observe(p, &f, 1, false);
        }
        for p in [0, 1] {
            c.observe(
                p,
                &frame(message::BLOCK_REPORT, 31, &id(104103, 1206)),
                1,
                false,
            );
        }
        c.observe(
            1,
            &frame(message::BLOCK_REPORT, 31, &[0x50, 0, 1, 0b1001]),
            2,
            false,
        );
        c.observe(
            1,
            &frame(message::BLOCK_REPORT, 31, &[0x4d, 0, 1, 3]),
            3,
            false,
        );
        let mut pump = Vec::<u8, 8>::new();
        let mut counters = Vec::<u8, 8>::new();
        for ms in (300..55_000).step_by(8) {
            for p in 0..2 {
                if let Some(req) = offer(c, p, ms) {
                    c.warm_finished(p, ms, Some(Outcome::Ack));
                    if req[0] == 0 {
                        let identity = if req[2] == 1 {
                            id(104103, 1206)
                        } else {
                            id(999, 1)
                        };
                        let mut reply = frame(message::BLOCK_REPORT, 31, &identity);
                        let h = u32::from_be_bytes(reply[..4].try_into().unwrap())
                            ^ (u32::from(1 ^ req[2]) << tn4::SUBNET_SHIFT);
                        reply[..4].copy_from_slice(&h.to_be_bytes());
                        c.observe(p, &reply, ms + 1, false);
                    }
                    if req[0] != 0 {
                        assert_eq!(p, 0);
                        assert_eq!(&req[3..7], &[0, 0, 0, 64]); // node 31, not a thermostat slot
                        match req[0] {
                            0x4d => pump.push(req[7]).unwrap(),
                            0x48 => counters.push(req[7]).unwrap(),
                            0x50 => panic!("availability already reported via the confirmed alias"),
                            _ => {}
                        }
                        c.observe(
                            p,
                            &frame(message::BLOCK_REPORT, 31, &[req[0], 0, 1, req[7]]),
                            ms + 1,
                            false,
                        );
                    }
                }
            }
        }
        assert_eq!(&pump[..], &[0]);
        assert_eq!(&counters[..], &[0, 1]);
        for ms in (1_970_000..2_000_000).step_by(5) {
            assert!(offer(c, 0, ms).is_none());
        }
        let extra = frame(message::BLOCK_REPORT, 31, &[0x50, 0, 1, 0b10000]);
        c.observe(1, &extra, 2_000_000, false);
        pump.clear();
        for ms in (2_000_300..2_055_000).step_by(8) {
            if let Some(req) = offer(c, 0, ms) {
                c.warm_finished(0, ms, Some(Outcome::Ack));
                c.observe(
                    0,
                    &frame(message::BLOCK_REPORT, 31, &[req[0], 0, 1, req[7]]),
                    ms + 1,
                    false,
                );
                if req[0] == 0x4d {
                    pump.push(req[7]).unwrap();
                }
            }
        }
        assert_eq!(&pump[..], &[4]);
        c.observe(1, &extra, 4_000_000, false);
        assert!(!c.warm_due(0, 4_001_000));
    });
}

#[test]
fn an_unsent_offer_is_reoffered_until_satisfied_or_retired() {
    check(|c| {
        c.observe(
            0,
            &frame(message::BLOCK_REPORT, 4, &id(105102, 1336)),
            5,
            false,
        );
        for n in 1..1400 {
            let ms = n * 1010;
            if let Some(req) = offer(c, 0, ms) {
                if req[0] == 0 {
                    c.warm_finished(0, ms, Some(Outcome::Ack));
                    continue;
                }
                assert!(c.warm_current(0));
                assert_eq!(offer(c, 0, ms + 10), Some(req)); // foreground took the unsent slot
                c.observe(
                    0,
                    &frame(message::BLOCK_REPORT, 4, &[req[0], 0, 1, 0]),
                    ms + 20,
                    false,
                );
                assert!(!c.warm_current(0));
                c.observe(
                    0,
                    &frame(message::TAKING_ADDRESS, 5, &[1, 4]),
                    ms + 21,
                    false,
                );
                let now = ms + 1000;
                let identity_read = offer(c, 0, now).unwrap();
                assert_eq!(&identity_read[..7], &[0, 0, 1, 16, 0, 0, 0]); // New address only.
                c.warm_finished(0, now, Some(Outcome::Ack));
                c.observe(
                    0,
                    &frame(message::BLOCK_REPORT, 5, &id(999, 1)),
                    now + 1,
                    false,
                );
                for later in 2..800 {
                    if let Some(r) = offer(c, 0, ms + 1000 * later) {
                        // An unanswered subnet survey may retry, but the retired address never does.
                        assert_eq!(&r[..7], &[0, 0, 1, 255, 255, 255, 127]);
                        c.warm_finished(0, ms + 1000 * later, Some(Outcome::Ack));
                        c.observe(
                            0,
                            &frame(message::BLOCK_REPORT, 5, &id(999, 1)),
                            ms + 1000 * later + 1,
                            false,
                        );
                    }
                }
                return;
            }
        }
        panic!("no model-specific read");
    });
}

#[test]
fn a_capture_gap_repairs_an_indexed_row_even_without_a_known_model_or_repeated_report() {
    check(|c| {
        let identity = frame(message::BLOCK_REPORT, 3, &id(999, 1));
        let row = |v| frame(message::BLOCK_REPORT, 3, &[0x44, 0, 3, 129, v]);
        for p in [0, 1] {
            c.observe(p, &identity, 1, false);
            c.observe(p, &row(6), 2, false);
        }
        // Finish initial discovery on both independent lines before the failure.
        for ms in (300..7000).step_by(5) {
            for p in [0, 1] {
                if let Some(req) = offer(c, p, ms) {
                    assert_eq!(req[0], 0);
                    c.warm_finished(p, ms, Some(Outcome::Ack));
                    c.observe(p, &identity, ms + 1, false);
                }
            }
        }
        let start = u32::MAX - 5000;
        c.gap(0, start); // The only announcement of the new value was corrupt here.
        c.gap(0, start.wrapping_add(20_000));
        let mut attempts = 0;
        for elapsed in (250..400_000u32).step_by(5) {
            let ms = start.wrapping_add(elapsed);
            assert!(offer(c, 1, ms).is_none());
            if let Some(req) = offer(c, 0, ms) {
                assert!(elapsed >= 60_000);
                c.warm_finished(0, ms, Some(Outcome::Ack));
                if req[0] == 0 {
                    c.observe(0, &identity, ms.wrapping_add(1), false);
                } else {
                    assert_eq!(req, [0x44, 0, 1, 4, 0, 0, 0, 129, 0, 0, 0]);
                    attempts += 1;
                    if attempts == 2 {
                        c.observe(0, &row(7), ms.wrapping_add(1), false);
                    }
                }
            }
        }
        assert_eq!(attempts, 2);
        let key = Key {
            block: [0x44, 0],
            instance: 129,
            ..Key::identity(Endpoint::at(0, 1, 3))
        };
        assert_eq!(
            c.store.value(c.entry(key).unwrap()).unwrap(),
            (3, &[129, 7][..], true)
        );
        assert_eq!(c.state.discoveries, 0); // Known loss is not a silent setting change.
        assert!(!c.warm_due(0, start.wrapping_add(4_000_000)));
    });
}
