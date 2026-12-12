extern crate std;
use super::*;
use crate::tn4::tx::{Mode, Outcome, Sender};

fn verify_absent(c: &mut Cache, ep: Endpoint) {
    for ms in [100_000, 170_000] {
        c.expire(ms);
        assert!(c.state.presence.next_probe(ep.port()) == Some(ep));
        assert!(c.state.presence.completed(ep, ms, true));
        c.expire(ms + 10_000);
    }
}

use crate::block_cache::presence::RETENTION_SECONDS;

fn request(c: &mut Cache, service: u8, body: &[u8]) -> std::vec::Vec<u8> {
    c.presence_request(&Call {
        method: method::NORMAL_PRESENCE,
        service,
        body,
    })
    .payload()[5..]
        .to_vec()
}
fn report(c: &mut Cache, n: u8, b: u16, payload: &[u8]) {
    let [a, z] = b.to_le_bytes();
    let mut body = Vec::<u8, 63>::from_slice(&[a, z, 1]).unwrap();
    body.extend_from_slice(payload).unwrap();
    c.observe(0, &frame(message::BLOCK_REPORT, n, &body), 0, false);
}
#[test]
fn last_heard_requires_rx_and_unchanged_rx_is_not_a_lifecycle_change() {
    check(|c| {
        request(c, service::UPDATE, &[1]);
        c.presence_time(5);
        let f = frame(message::SETPOINT_STATUS, 3, &[0; 8]);
        c.observe(0, &f, 0, true);
        c.observe(0, &frame(message::BLOCK_REQUEST, 0, READ), 0, false);
        c.gap(0, 0);
        assert_eq!(request(c, service::REQUEST, &[])[2], 0);
        c.observe(0, &f, 0, false);
        let new = c.presence_report().unwrap();
        assert_eq!(new.payload()[5], 1);
        assert_eq!(&new.payload()[14..], &[0, 1, 3, 1, 5, 0, 0, 0]);
        c.presence_time(15);
        c.observe(0, &f, 0, false);
        assert!(c.presence_report().is_none());
        assert_eq!(
            request(c, service::REQUEST, &[1, 0]),
            [1, 0, 0, 1, 3, 1, 15, 0, 0, 0]
        );
        c.presence_time(200);
        c.observe(0, &f, 0, false);
        assert_eq!(c.presence_report().unwrap().payload()[5], 2);
        c.observe(0, &frame(message::SETPOINT_STATUS, 4, &[]), 0, false);
        c.observe(0, &frame(message::SETPOINT_STATUS, 5, &[]), 0, false);
        assert_eq!(c.presence_report().unwrap().payload()[5], 3);
    })
}
#[test]
fn pressure_reclaims_verified_device_identity_settings_and_counts_together() {
    check(|c| {
        let id = frame(message::BLOCK_REPORT, 1, &[0, 0, 0x3f, 1, 2, 3, 4, 5, 6]);
        c.observe(0, &id, 0, false);
        for n in 0..SLOTS - 2 {
            report(c, 1, 0x100 + n as u16, &[1]);
        }
        report(c, 2, 0x2020, &[2]);
        c.presence_time(RETENTION_SECONDS + 1);
        report(c, 2, 0x2020, &[2]);
        assert_eq!(usize::from(c.state.used), SLOTS);
        report(c, 3, 0x3020, &[3]);
        assert_eq!((c.state.used as usize, c.state.missed), (SLOTS, 1));
        let old = Endpoint::at(0, 1, 1);
        assert!(c.entry(Key::identity(old)).is_some());
        assert_eq!(c.store.traffic.pool.len(), 3);
        verify_absent(c, old);
        assert_eq!(c.state.used, 1);
        assert_eq!(c.store.traffic.pool.len(), 2);
        assert!(c.entry(Key::identity(old)).is_none());
        report(c, 3, 0x3020, &[3]);
        let stats = request(c, service::REQUEST, &[]);
        assert_eq!(u32::from_le_bytes(stats[15..19].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(stats[19..23].try_into().unwrap()),
            (SLOTS - 1) as u32
        );
        assert!(c.state.reset_notice);
        c.observe(0, &id, 0, false);
        let slot = c.entry(Key::identity(Endpoint::at(0, 1, 1))).unwrap();
        assert!(c.store.needs_walk(slot));
    })
}

#[test]
fn a_return_without_a_wire_fault_invalidates_only_that_peers_values() {
    check(|c| {
        report(c, 1, 0x14, &[1]);
        report(c, 2, 0x14, &[2]);
        c.presence_time(200);
        c.observe(0, &frame(message::SETPOINT_STATUS, 1, &[]), 200_000, false);
        for (n, trusted) in [(1, false), (2, true)] {
            let k = Key {
                block: [0x14, 0],
                ..Key::identity(Endpoint::at(0, 1, n))
            };
            assert_eq!(c.store.trusted(c.entry(k).unwrap()), trusted);
        }
    });
}
#[test]
fn payload_pressure_and_recent_only_saturation_have_distinct_outcomes() {
    check(|c| {
        report(c, 2, 0x2020, &[1]);
        let slots = (crate::device_pool::BYTES - 2 * crate::device_pool::ROW - 1) / 59;
        for n in 0..slots {
            report(c, 1, 0x100 + n as u16, &[42; 59]);
        }
        c.presence_time(180);
        report(c, 2, 0x100, &[42; 59]);
        assert_eq!((usize::from(c.state.used), c.state.missed), (slots + 1, 1));
        verify_absent(c, Endpoint::at(0, 1, 1));
        report(c, 2, 0x100, &[42; 59]);
        assert_eq!((c.state.used, c.state.missed), (2, 1));
    })
}

#[test]
fn directory_saturation_never_replaces_a_recent_endpoint_and_wrap_is_not_a_return() {
    check(|c| {
        c.presence_time(u32::MAX - 5);
        let cap = usize::from(request(c, service::REQUEST, &[])[1]);
        for subnet in 0..cap {
            c.heard(Endpoint::at(0, subnet as u8, 1), true);
        }
        c.presence_time(4);
        request(c, service::UPDATE, &[1]);
        c.heard(Endpoint::at(0, 0, 1), true);
        assert!(c.presence_report().is_none());
        let added = Endpoint::at(0, 255, 1);
        c.heard(added, true);
        let stats = request(c, service::REQUEST, &[]);
        assert_eq!(stats[2] as usize, cap);
        assert_eq!(u32::from_le_bytes(stats[11..15].try_into().unwrap()), 1);
        c.presence_time(RETENTION_SECONDS - 1);
        verify_absent(c, Endpoint::at(0, (cap - 1) as u8, 1));
        c.heard(added, true);
        let stats = request(c, service::REQUEST, &[]);
        assert_eq!(stats[2] as usize, cap);
        assert_eq!(u32::from_le_bytes(stats[11..15].try_into().unwrap()), 1);
        assert!(c.presence_report().is_some());
        assert!((0..cap).any(|i| request(c, service::REQUEST, &[1, i as u8])[3] == 255));
    })
}

#[test]
fn quiet_probe_requires_two_complete_requests_and_accepts_any_rx() {
    check(|c| {
        let path = Endpoint::at(0, 1, 3);
        c.heard(path, true);
        c.presence_time(RETENTION_SECONDS);
        c.expire(100_000);
        assert!(c.warm_due(0, 100_000));
        let request = c.next_warm(0, 100_000).unwrap();
        assert_eq!(
            &Sender::new(&request, 0, Mode::Normal).body()[4..11],
            &[0, 0, 1, 4, 0, 0, 0]
        );
        c.warm_finished(0, 100_000, Some(Outcome::NoAck));
        c.expire(110_000);
        assert_eq!(request_count(c), 1);
        c.expire(170_000);
        c.next_warm(0, 170_000).unwrap();
        c.warm_finished(0, 170_000, Some(Outcome::Ack));
        c.gap(0, 171_000);
        c.expire(180_000);
        assert_eq!(request_count(c), 1);
        c.expire(240_000);
        c.next_warm(0, 240_000).unwrap();
        c.warm_finished(0, 240_000, Some(Outcome::NoAck));
        c.observe(0, &frame(message::SETPOINT_STATUS, 3, &[]), 241_000, false);
        c.expire(251_000);
        assert_eq!(request_count(c), 1);
        assert!(c.state.presence.recently_heard(path));
        assert!(!c.state.presence.completed(path, 251_000, true));
    });
}

#[test]
fn a_stalled_port_cannot_block_another_ports_quiet_device_check() {
    check(|c| {
        let stalled = Endpoint::at(0, 1, 1);
        let quiet = Endpoint::at(1, 1, 2);
        c.heard(quiet, true);
        c.heard(stalled, true);
        c.presence_time(RETENTION_SECONDS);
        c.expire(99_000);
        assert!(c.state.presence.next_probe(0) == Some(stalled));
        verify_absent(c, quiet);
        assert_eq!(request_count(c), 1);
        assert!(c.state.presence.next_probe(0) == Some(stalled));
        assert!(c.state.presence.completed(stalled, 181_000, false));
        c.expire(241_000);
        assert!(c.state.presence.completed(stalled, 241_000, true));
        c.expire(251_000);
        assert_eq!(request_count(c), 1);
        c.expire(311_000);
        assert!(c.state.presence.completed(stalled, 311_000, true));
        c.observe(
            0,
            &frame(message::BLOCK_REPORT, 1, &[0, 0, 0x3f, 1, 2, 3, 4, 5, 6]),
            312_000,
            false,
        );
        c.expire(321_000);
        assert_eq!(request_count(c), 1);
        assert!(c.entry(Key::identity(stalled)).is_some());
    });
}

fn request_count(c: &mut Cache) -> u8 {
    request(c, service::REQUEST, &[])[2]
}
