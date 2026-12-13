//! Verify physical flash before executing anything outside sector zero.
#![no_std]
#![no_main]

use core::arch::global_asm;
use sha2::{Digest, Sha256};
use tekmar_tn4_firmware as _;

global_asm!(include_str!("start.S"), options(raw));

const FLASH_BYTES: usize = 256 * 1024;
const APP: usize = 4096;
const VECTORS: usize = 64;
const RECORD: usize = 0x100;
const MAGIC: usize = 8;
const TARGET: usize = 4;
const DIGEST: usize = 32;
const FOOTER: usize = 12 + DIGEST;
const MIN_IMAGE: usize = APP + 0x200 + FOOTER;

unsafe extern "C" {
    static __flash_tail: [u8; FLASH_BYTES - VECTORS];
}

#[unsafe(no_mangle)]
extern "C" fn verify_application(vectors: &[u8; VECTORS]) -> bool {
    // SAFETY: the linker locates this read-only region after the vectors.
    let flash = unsafe { &__flash_tail };
    let boot = RECORD - VECTORS;
    let app = APP + boot;
    if &flash[boot..boot + MAGIC] != b"TN4BOOT1"
        || &flash[app..app + MAGIC] != b"TEKMARFW"
        || flash[boot + MAGIC..boot + MAGIC + TARGET] != flash[app + MAGIC..app + MAGIC + TARGET]
    {
        return false;
    }
    // The complete image length immediately follows the application vectors.
    let Some(&bytes) = flash[APP..].first_chunk::<4>() else {
        return false;
    };
    let length = u32::from_le_bytes(bytes) as usize;
    if !(MIN_IMAGE..=FLASH_BYTES).contains(&length) || !length.is_multiple_of(4) {
        return false;
    }
    let end = length - VECTORS;
    let mut hash = Sha256::new();
    hash.update(vectors);
    hash.update(&flash[..end - DIGEST]);
    hash.finalize().as_slice() == &flash[end - DIGEST..end]
}
