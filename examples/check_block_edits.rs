//! Host-side oracle runner: exercise the actual firmware implementation, without a bus.
use std::io::{self, BufRead};
use tekmar_tn4_firmware::{
    normal_read::NormalOperation,
    tn4::tx::{Outcome, Request},
    trpc::method,
};

fn hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn confirm_model(slot: &mut NormalOperation, query: &[u8], report: &[u8]) {
    let model = match query[4..6] {
        [0x14, 0] => [0x8e, 0x9a, 1, 0xc6, 4],               // 553
        [0x74 | 0x75 | 0x79, 0] => [0x49, 0x9d, 1, 0xca, 4], // 654
        _ => return,
    };
    let mut identity_query = query.to_vec();
    identity_query[4..6].fill(0); // Same destination, unindexed block zero.
    assert_eq!(slot.frame(0), Request::new(0, &identity_query));
    slot.sent(Outcome::Ack, 0);
    let mut identity = report[..4].to_vec();
    identity[3] = (identity[3] & 0xc0) | 8;
    identity.extend_from_slice(&[0, 0, 0x1f]);
    identity.extend_from_slice(&model);
    slot.observe(0, &identity, 0, |_| panic!("unexpected identity event"));
}

fn main() {
    let mut checked = 0;
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        let [action, key, query, report, update] = words[..] else {
            panic!("bad test vector");
        };
        let slot = NormalOperation::parse(method::NORMAL_BLOCK_EDIT, &hex(key), 0);
        if matches!(action, "noop" | "reject") {
            assert!(slot.is_err(), "admitted {action} {key}");
        } else {
            assert_eq!(action, "edit");
            let mut slot = slot.unwrap_or_else(|_| panic!("rejected {key}"));
            let query = hex(query);
            let report = hex(report);
            confirm_model(&mut slot, &query, &report);
            assert_eq!(slot.frame(0), Request::new(0, &query), "{key}");
            slot.sent(Outcome::NoAck, 0);
            let _ = slot.observe(0, &report, 1, |_| panic!("unexpected status frame"));
            assert!(slot.single_attempt(), "{key}");
            assert_eq!(slot.frame(0), Request::new(0, &hex(update)), "{key}");
            slot.sent(Outcome::Ack, 0);
            assert_eq!(&slot.take_result(0).unwrap().payload()[5..], &[0, 0, 1, 0]);
        }
        checked += 1;
    }
    assert!(checked > 0);
    println!("{checked} firmware edit vectors passed");
}
