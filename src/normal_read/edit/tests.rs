use super::*;

const MELT: [u8; 12] = [0x12, 1, 0x75, 0, 0, 0, 3, 2, 0, 0, 0x68, 1];
const ID_READ: &[u8] = &[0x6d, 0x70, 0, 11, 0, 0, 0x12, 1, 0, 0, 0, 0, 0, 0, 0];
const ID: [u8; 12] = [0x6e, 0x71, 0x28, 0x48, 0, 0, 0x1f, 0x49, 0x9d, 1, 0xca, 4];
const READ: &[u8] = &[0x6d, 0x70, 0, 11, 0x75, 0, 0x12, 1, 0, 0, 0, 0, 0, 0, 0];
const REPORT: [u8; 9] = [0x6e, 0x71, 0x28, 0x45, 0x75, 0, 3, 0, 0];

#[test]
fn melt_needs_fresh_same_address_model_then_fresh_word_before_one_write() {
    let mut edit = BlockEdit::parse(&MELT, 0).unwrap();
    edit.sent(Outcome::ArbitrationLost);
    edit.observe(&ID);
    assert_eq!(edit.frame(2), Request::new(2, ID_READ));
    edit.sent(Outcome::Ack);
    for (offset, bit) in [(2, 0x10), (3, 0x80)] {
        // Same identity on a different subnet or node.
        let mut other = ID;
        other[offset] ^= bit;
        edit.observe(&other);
    }
    edit.observe(&REPORT);
    assert!(edit.frame(2).is_none() && edit.take_result(2).is_none());
    edit.observe(&ID);
    edit.observe(&REPORT); // Too early to establish a value.
    assert_eq!(edit.frame(2), Request::new(2, READ));
    edit.sent(Outcome::NoAck);
    assert!(!edit.writing());
    edit.observe(&REPORT);
    assert_eq!(
        edit.frame(2),
        Request::new(2, &[0x6d, 0xf0, 0, 6, 0x12, 1, 0x75, 0, 0x68, 1])
    );
    edit.started();
    edit.sent(Outcome::ArbitrationLost);
    assert!(!edit.queued());
    assert_eq!(&edit.take_result(2).unwrap().payload()[5..], &[2, 0, 1, 2]);
}

#[test]
fn melt_refuses_unconfirmed_or_changed_model_before_update_starts() {
    for (offset, value) in [(6, 0x07), (6, 0xff), (7, 0xfa), (10, 0), (11, 0)] {
        let mut invalid = ID;
        invalid[offset] = value; // product-only, malformed, wrong product or wrong J
        for phase in 0..4 {
            let mut edit = BlockEdit::parse(&MELT, 0).unwrap();
            edit.sent(Outcome::Ack);
            if phase >= 1 {
                edit.observe(&ID);
            }
            if phase >= 2 {
                edit.sent(Outcome::Ack);
            }
            if phase == 3 {
                edit.observe(&REPORT);
                assert!(edit.writing());
            }
            edit.observe(&invalid);
            edit.observe(&ID);
            edit.observe(&REPORT);
            assert!(edit.frame(2).is_none());
            assert_eq!(
                &edit.take_result(2).unwrap().payload()[5..],
                &[2, 1, 0, 0xff]
            );
        }
    }
}

#[test]
fn timer_edits_require_the_whole_word_in_the_range_for_that_654_setting() {
    for (block, min, max) in [(0x74, 30u16, 1440u16), (0x75, 0, 360), (0x79, 30, 1440)] {
        let key = |old: u16, new: u16, support| {
            let [a, b] = old.to_le_bytes();
            let [c, d] = new.to_le_bytes();
            [0x12, 1, block, 0, 0, 0, support, 2, a, b, c, d]
        };
        for (a, b) in [(min, max), (max, min)] {
            let edit = BlockEdit::parse(&key(a, b, 3), 0).unwrap();
            assert_eq!(edit.frame(2), Request::new(2, ID_READ));
        }
        for invalid in [min.wrapping_sub(1), max + 1, u16::MAX] {
            assert!(BlockEdit::parse(&key(invalid, max, 3), 0).is_none());
            assert!(BlockEdit::parse(&key(min, invalid, 3), 0).is_none());
        }
        if min != 0 {
            assert!(BlockEdit::parse(&key(0, min, 3), 0).is_none());
            assert!(BlockEdit::parse(&key(min, 0, 3), 0).is_none());
        }
        for bad in [
            key(60, 61, 1),
            key(60, 316, 2),
            key(60, 61, 7),
            key(60, 60, 3),
        ] {
            assert!(BlockEdit::parse(&bad, 0).is_none());
        }
    }
    for (offset, value) in [
        (2, 0x73),
        (2, 0x76),
        (2, 0x7d),
        (3, 1),
        (4, 1),
        (7, 1),
        (7, 3),
    ] {
        let mut bad = MELT;
        bad[offset] = value;
        assert!(BlockEdit::parse(&bad, 0).is_none(), "{offset} {value}");
    }
}

#[test]
fn queued_timer_write_is_revoked_by_stale_or_short_report_or_competing_update() {
    for other in [
        &[0x6e, 0x71, 0x28, 0x45, 0x75, 0, 1, 0, 0][..],
        &[0x6e, 0x71, 0x28, 0x45, 0x75, 0, 3, 1, 0],
        &[0x6e, 0x71, 0x28, 0x45, 0x75, 0, 3, 0, 1],
        &[0x6e, 0x71, 0x28, 0x44, 0x75, 0, 3, 0],
        &[0x6d, 0xf0, 0, 6, 0x12, 0x21, 0x75, 0, 0x44, 1],
    ] {
        let mut edit = BlockEdit::parse(&MELT, 0).unwrap();
        edit.sent(Outcome::NoAck);
        edit.observe(&ID);
        edit.sent(Outcome::Ack);
        edit.observe(&REPORT);
        assert!(edit.writing());
        edit.observe(other);
        assert_eq!(
            &edit.take_result(2).unwrap().payload()[5..],
            &[2, 1, 0, 0xff]
        );
    }
    let mut edit = BlockEdit::parse(&MELT, 0).unwrap();
    edit.sent(Outcome::NoAck);
    edit.observe(&ID);
    // A local sender can also invalidate the edit between the two guard reads.
    edit.invalidate_on_change(&[0x6d, 0xf0, 0, 6, 0x12, 1, 0x75, 0, 0, 1]);
    assert_eq!(
        &edit.take_result(2).unwrap().payload()[5..],
        &[2, 1, 1, 0xff]
    );
}

#[test]
fn schedule_rtc_is_preserved_only_when_supported_and_is_never_editable() {
    // Unsupported first-five placeholders must also survive an edit.
    let key = [
        0x12, 1, 0x0f, 0, 0, 0, 0x21, 6, 1, 9, 8, 7, 6, 0xa5, 2, 9, 8, 7, 6, 0xa5,
    ];
    let report = [0x6e, 0x71, 0x28, 0x49, 0x0f, 0, 0x21, 1, 9, 8, 7, 6, 0xa5];
    let mut edit = BlockEdit::parse(&key, 0).unwrap();
    edit.sent(Outcome::Ack);
    edit.observe(&report);
    assert_eq!(
        edit.frame(2),
        Request::new(
            2,
            &[0x6d, 0xf0, 0, 10, 0x12, 1, 0x0f, 0, 2, 9, 8, 7, 6, 0xa5]
        )
    );
    let mut stale = report;
    stale[12] = 0;
    edit.observe(&stale);
    assert_eq!(
        &edit.take_result(2).unwrap().payload()[5..],
        &[2, 1, 0, 0xff]
    );

    for (support, before, proposed) in [
        (0x21, 0xa5, 0),
        (0x21, 0, 1),
        (0x01, 1, 1),
        (0x01, 1, 0),
        (0x01, 0, 1),
    ] {
        let mut bad = key;
        bad[6] = support;
        bad[13] = before;
        bad[19] = proposed;
        assert!(BlockEdit::parse(&bad, 0).is_none());
    }
    let mut padded = [
        0x12, 1, 0x0f, 0, 0, 0, 1, 5, 1, 9, 8, 7, 6, 2, 9, 8, 7, 6, 0,
    ];
    assert!(BlockEdit::parse(&padded, 0).is_some());
    padded[18] = 1;
    assert!(BlockEdit::parse(&padded, 0).is_none());
    padded[18] = 0;
    padded[6] = 0x21;
    assert!(BlockEdit::parse(&padded, 0).is_none());
}

const UNITS: [u8; 20] = [
    0x12, 1, 0x14, 0, 0, 0, 3, 6, 2, 0, 0xa5, 8, 7, 6, 2, 1, 0xa5, 8, 7, 6,
];
const ID_553: [u8; 12] = [0x6e, 0x71, 0x28, 0x48, 0, 0, 0x1f, 0x8e, 0x9a, 1, 0xc6, 4];
const PREFERENCES: [u8; 13] = [0x6e, 0x71, 0x28, 0x49, 0x14, 0, 3, 2, 0, 0xa5, 8, 7, 6];

#[test]
fn units_can_only_change_one_known_byte_in_an_exact_six_byte_image() {
    for support in [0, 1, 4, 0x42, 0xff] {
        let mut bad = UNITS;
        bad[6] = support;
        assert!(BlockEdit::parse(&bad, 0).is_none());
    }
    for i in [8, 10, 11, 12, 13, 14, 16, 17, 18, 19] {
        let mut bad = UNITS;
        bad[6] = 0x3f; // Even a supported sibling must be identical.
        bad[i] ^= 1;
        assert!(BlockEdit::parse(&bad, 0).is_none());
    }
    for (i, value) in [(7, 5), (7, 7), (9, 2), (15, 2), (15, 0)] {
        let mut bad = UNITS;
        bad[i] = value;
        assert!(BlockEdit::parse(&bad, 0).is_none());
    }
    let mut edit = BlockEdit::parse(&UNITS, 0).unwrap();
    assert_eq!(edit.frame(2), Request::new(2, ID_READ));
    edit.sent(Outcome::Ack);
    edit.observe(&ID_553);
    assert_eq!(
        edit.frame(2),
        Request::new(
            2,
            &[0x6d, 0x70, 0, 11, 0x14, 0, 0x12, 1, 0, 0, 0, 0, 0, 0, 0]
        )
    );
    edit.sent(Outcome::NoAck);
    edit.observe(&PREFERENCES);
    assert_eq!(
        edit.frame(2),
        Request::new(
            2,
            &[0x6d, 0xf0, 0, 10, 0x12, 1, 0x14, 0, 2, 1, 0xa5, 8, 7, 6]
        )
    );
    let mut changed = PREFERENCES;
    changed[9] ^= 1; // Unsupported placeholder changed before SOF.
    edit.observe(&changed);
    assert_eq!(
        &edit.take_result(2).unwrap().payload()[5..],
        &[2, 1, 1, 0xff]
    );
}

#[test]
fn units_require_a_confirmed_product_j_pair_and_permitted_reported_access() {
    for (product, j, permitted) in [
        (103301u32, 1191u16, &[2, 3][..]),
        (103301, 1206, &[2, 3]),
        (104103, 1191, &[2, 3]),
        (104103, 1206, &[2, 3]),
        (102304, 1182, &[2, 3]),
        (107201, 1234, &[0, 1, 2, 3, 4]),
        (99202, 1128, &[2, 3, 4]),
        (105102, 1222, &[2, 3]),
        (105102, 1336, &[2, 3]),
        (105801, 1226, &[2, 3]),
        (105102, 0, &[]),
        (105102, 1226, &[]),
        (99201, 1128, &[]),
    ] {
        let mut id = ID_553;
        id[7..10].copy_from_slice(&product.to_le_bytes()[..3]);
        id[10..].copy_from_slice(&j.to_le_bytes());
        for support in [2, 3] {
            for access in [0, 1, 2, 3, 4, 5, 255] {
                let mut key = UNITS;
                key[6] = support;
                key[8] = access;
                key[14] = access;
                let mut edit = BlockEdit::parse(&key, 0).unwrap();
                edit.sent(Outcome::Ack);
                edit.observe(&id);
                let allowed =
                    !permitted.is_empty() && (support == 2 || permitted.contains(&access));
                assert_eq!(edit.queued(), allowed, "{product}/{j} {support:x} {access}");
                if !allowed {
                    assert_eq!(
                        &edit.take_result(0).unwrap().payload()[5..],
                        &[0, 1, 0, 0xff]
                    );
                }
            }
        }
    }
}

#[test]
fn a_different_allowed_identity_or_j_still_revokes_the_units_edit() {
    for replacement in [ID, {
        let mut newer = ID_553;
        newer[10..].copy_from_slice(&[0x38, 5]);
        newer
    }] {
        let mut edit = BlockEdit::parse(&UNITS, 0).unwrap();
        edit.sent(Outcome::Ack);
        edit.observe(&ID_553);
        edit.sent(Outcome::Ack);
        edit.observe(&PREFERENCES);
        assert!(edit.writing());
        edit.observe(&replacement);
        assert_eq!(
            &edit.take_result(0).unwrap().payload()[5..],
            &[0, 1, 0, 0xff]
        );
    }
}
