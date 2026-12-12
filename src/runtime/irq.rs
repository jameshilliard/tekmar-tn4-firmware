//! LPC2146 interrupt executor. The VIC combines timer and software requests;
//! ARM7 vectors directly to our single IRQ handler, not through VICVectAddr.
use crate::{
    application,
    board::{read, write},
};
use core::{mem::MaybeUninit, ptr};
use embassy_executor::{Spawner, raw::Executor};

const MEMMAP: usize = 0xe01f_c040;
const VIC: usize = 0xffff_f000;
const STATUS: usize = VIC;
const SELECT: usize = VIC + 0x0c;
const ENABLE: usize = VIC + 0x10;
const DISABLE: usize = VIC + 0x14;
const PEND: usize = VIC + 0x18;
const UNPEND: usize = VIC + 0x1c;
const SOFTWARE: u32 = 1 << 1;
const TIMERS: u32 = (1 << 4) | (1 << 5);
const SOURCES: u32 = TIMERS | SOFTWARE;

static mut INTERRUPT_EXECUTOR: MaybeUninit<Executor> = MaybeUninit::uninit();

/// # Safety
/// Called once by reset with interrupts masked, before any IRQ can run.
pub(super) unsafe fn start() -> Spawner {
    write(DISABLE, u32::MAX);
    write(SELECT, 0);
    write(UNPEND, SOURCES);
    #[cfg(not(feature = "ram-trial"))]
    write(MEMMAP, 1); // user flash vectors
    #[cfg(feature = "ram-trial")]
    {
        // The bootloader remaps only the first 64 bytes of SRAM.
        unsafe { ptr::copy_nonoverlapping(0x4000_1000 as *const u32, 0x4000_0000 as *mut u32, 16) };
        write(MEMMAP, 2);
    }
    let slot = unsafe { crate::reset_resource(&raw mut INTERRUPT_EXECUTOR) };
    slot.write(Executor::new(ptr::dangling_mut())).spawner()
}

pub(super) fn pend() {
    write(PEND, SOFTWARE);
}

pub(crate) fn enable() {
    unsafe extern "C" {
        fn arm7_enable_irq();
    }
    write(ENABLE, SOURCES);
    unsafe { arm7_enable_irq() }
}

pub(crate) fn disable() {
    unsafe extern "C" {
        fn arm7_mask_interrupts() -> u32;
    }
    unsafe { arm7_mask_interrupts() };
    write(DISABLE, SOURCES);
    write(UNPEND, SOURCES);
}

/// # Safety
/// Only entered from arm7_irq after start, on the banked IRQ stack with
/// both IRQ and FIQ masked. Nothing else polls this executor.
#[unsafe(no_mangle)]
unsafe extern "C" fn poll_irq() {
    write(UNPEND, SOFTWARE);
    if read(STATUS) & TIMERS != 0 {
        application::wake_capture();
    }
    let executor = unsafe { &*(&raw const INTERRUPT_EXECUTOR).cast::<Executor>() };
    unsafe { executor.poll() }
}
