#![no_std]

// All bare-metal consumers use this handler; host programs use their own runtime.
#[cfg(target_os = "none")]
mod panic_guard {
    use core::panic::PanicInfo;

    #[cfg(panic = "immediate-abort")]
    compile_error!("target firmware cannot use immediate-abort: it bypasses the panic handler");

    // The board linker script requires this provider, even for standalone binaries.
    #[used]
    #[unsafe(no_mangle)]
    static __tekmar_no_panic_guard: [u8; 0] = [];

    #[panic_handler]
    fn panic(_: &PanicInfo) -> ! {
        // Intentionally undefined: any surviving call must fail the final link.
        unsafe extern "C" {
            fn ERROR_tekmar_tn4_firmware_contains_a_reachable_panic() -> !;
        }
        unsafe { ERROR_tekmar_tn4_firmware_contains_a_reachable_panic() }
    }
}

pub mod block_cache;
mod device_pool;
pub mod diagnostics;
pub mod hardware;
pub mod inventory;
pub mod normal_read;
pub mod onboard_test;
mod report_cursor;
pub mod tn4;
pub mod tpck;
pub mod trpc;
pub mod uptime;
