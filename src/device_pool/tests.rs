extern crate std;
use super::*;
use std::vec::Vec;

#[test]
fn exact_fit_and_failed_reservations_do_not_publish_partial_records() {
    let mut pool = DevicePool::EMPTY;
    let n = BYTES - DEVICE - ROW - 17;
    pool.payload_mut()[..n].fill(0x41);
    pool.used = n as u16;
    assert_eq!(
        pool.add_status(pool.status_used(), 17, |dst| {
            dst.fill(0x12);
            None
        }),
        None
    );
    assert_eq!(pool.status_used(), 0);
    assert_eq!(
        pool.add_status(pool.status_used(), 17, |dst| {
            dst.fill(0x23);
            Some(())
        }),
        Some(17)
    );
    assert_eq!(pool.push([1, 2, 3]), Some(0));
    bytemuck::bytes_of_mut(pool.admit(0, 0).unwrap()).fill(0x34);
    assert_eq!(pool.free(), 0);
    assert_eq!(pool.push([1, 2, 4]), None);
    assert!(pool.admit(0, 1).is_none());
    assert!(
        pool.add_status(pool.status_used(), 1, |_| panic!("full"))
            .is_none()
    );
    assert!(pool.remove_status(16, 17).is_none());
    assert!(pool.remove_status(18, 17).is_none());
    assert!(pool.admit(PORT_COUNT, 0).is_none());
    assert!(pool.admit(0, NODES).is_none());
    assert!(pool.payload().iter().all(|&b| b == 0x41));
    assert_eq!(pool.status(17), Some(&[0x23; 17][..]));
    assert_eq!(&pool.rows().next().unwrap()[..3], &[1, 2, 3]);
    assert_eq!(
        bytemuck::bytes_of(pool.device(0, 0).unwrap()),
        &[0x34; DEVICE]
    );
    pool.clear_devices();
    pool.remove(0);
    assert_eq!(pool.status(17), Some(&[0x23; 17][..]));
    pool.remove_status(17, 17).unwrap();
    assert_eq!(pool.free(), BYTES - n);
}

#[test]
fn mixed_churn_preserves_every_live_byte_and_one_contiguous_gap() {
    let mut pool = DevicePool::EMPTY;
    let mut seed = 0x7d7213_u32;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % n
    };
    let mut devices = [None; SLOTS];
    let mut routes: Vec<[u8; ROW]> = Vec::new();
    let mut samples: Vec<Vec<u8>> = Vec::new();
    for step in 1..=6000 {
        let i = random(SLOTS);
        let (p, node) = (i / NODES, i % NODES);
        let value = step as u8;
        match random(9) {
            0 | 1 => {
                let admitted = devices[i].is_some() || pool.free() >= DEVICE;
                let row = pool.admit(p, node);
                assert_eq!(row.is_some(), admitted);
                if let Some(d) = row {
                    bytemuck::bytes_of_mut(d).fill(value);
                    devices[i] = Some(value);
                }
            }
            2 => {
                pool.remove_device(p, node);
                devices[i] = None;
            }
            3 if devices[i].is_some() => {
                let new = random(NODES);
                pool.move_device(p, node, new).unwrap();
                devices[p * NODES + new] = devices[i].take();
            }
            4 if pool.free() >= ROW => {
                assert_eq!(pool.push([0; 3]), Some(routes.len()));
                pool.row_mut(routes.len()).unwrap().fill(value);
                routes.push([value; ROW]);
            }
            5 if !routes.is_empty() => {
                let n = random(routes.len());
                pool.remove(n);
                routes.swap_remove(n);
            }
            6 => {
                let size = 1 + random(73);
                if pool.free() >= size {
                    pool.add_status(pool.status_used(), size, |dst| {
                        dst.fill(value);
                        Some(())
                    })
                    .unwrap();
                    samples.push(std::vec![value;size]);
                }
            }
            7 if !samples.is_empty() => {
                let n = random(samples.len());
                let offset = samples[..=n].iter().map(Vec::len).sum::<usize>();
                pool.remove_status(offset as u16, samples.remove(n).len())
                    .unwrap();
            }
            _ => {
                let len = random(pool.capacity() + 1);
                pool.payload_mut()[..len].fill(0xa5);
                pool.used = len as u16;
            }
        }
        let live = devices.iter().flatten().count() * DEVICE
            + routes.len() * ROW
            + samples.iter().map(Vec::len).sum::<usize>()
            + usize::from(pool.used);
        assert_eq!(live + pool.free(), BYTES);
        assert!(
            pool.payload()[..usize::from(pool.used)]
                .iter()
                .all(|&b| b == 0xa5)
        );
        assert!(pool.rows().eq(routes.iter().map(|r| r.as_slice())));
        let mut offset = 0;
        for sample in &samples {
            offset += sample.len() as u16;
            assert_eq!(&pool.status(offset).unwrap()[..sample.len()], sample);
        }
        assert_eq!(offset, pool.status_used());
        for (slot, expected) in devices.iter().enumerate() {
            let row = pool.device(slot / NODES, slot % NODES);
            assert_eq!(
                row.map(bytemuck::bytes_of),
                expected.map(|b| [b; DEVICE]).as_ref().map(|d| d.as_slice())
            );
        }
        // A single reservation consuming every remaining byte always fits.
        let space = pool.free();
        if space > 0 {
            let offset = pool
                .add_status(pool.status_used(), space, |d| {
                    d.fill(0xca);
                    Some(())
                })
                .unwrap();
            assert_eq!(pool.free(), 0);
            pool.remove_status(offset, space).unwrap();
        }
    }
}
