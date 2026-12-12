//! Link-only control, never installed or run on a board.
#![no_std]
#![no_main]

#[cfg(not(without_guard))]
use tekmar_tn4_firmware as _;

core::arch::global_asm!(
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/startup.S")),
    options(raw)
);

// Reset passes this symbol to firmware_main; the link-only control needs no executor.
#[unsafe(no_mangle)]
static BOOT_EXECUTOR: u8 = 0;

// The shared vector table references this even with IRQs permanently masked.
#[unsafe(no_mangle)]
extern "C" fn poll_irq() {}

#[unsafe(no_mangle)]
extern "C" fn firmware_main() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

// The negative link roots this function; the positive link discards it.
#[unsafe(no_mangle)]
extern "C" fn panic_link_control() -> ! {
    panic!("intentional link-test panic")
}

#[cfg(without_guard)]
#[panic_handler]
fn substitute(_: &core::panic::PanicInfo<'_>) -> ! {
    firmware_main()
}
