#![no_std]
#![no_main]

use core::{arch::global_asm, ptr};

global_asm!(include_str!("startup.S"), options(raw));
mod runtime;
use board::probe as application;

mod board {
    use super::ptr;
    pub(super) mod baud;
    mod lpc2146;
    mod output;
    pub mod panel;
    pub mod probe;
    mod transmit;

    const PLL0CON: usize = 0xe01f_c080;
    const PLL0CFG: usize = 0xe01f_c084;
    const PLL0STAT: usize = 0xe01f_c088;
    const PLL0FEED: usize = 0xe01f_c08c;
    const PCONP: usize = 0xe01f_c0c4;
    const APBDIV: usize = 0xe01f_c100;
    const PINSEL0: usize = 0xe002_c000;
    use lpc2146::uart0;
    const PLL_ENABLE: u32 = 1;
    const PLL_CONNECT: u32 = 1 << 1;
    const PLL_LOCKED: u32 = 1 << 10;
    const CRYSTAL_HZ: u32 = 12_000_000;
    const PLL_MULTIPLIER: u32 = lpc2146::PCLK_HZ / CRYSTAL_HZ;
    const PLL_PSEL_DIV2: u32 = 1 << 5;
    const PLL_FEED_SEQUENCE: [u32; 2] = [0xaa, 0x55];
    const APB_SAME_AS_CPU: u32 = 1;
    const UART0_POWER: u32 = 1 << 3;
    const UART0_PIN_MASK: u32 = 0xf;
    const UART0_PIN_FUNCTIONS: u32 = 0x5; // TXD0 / RXD0
    const IAP_REINVOKE_ISP: u32 = 57;

    // Private helpers: callers supply aligned LPC2146 peripheral registers only.
    pub(super) fn read(addr: usize) -> u32 {
        unsafe { ptr::read_volatile(addr as *const u32) }
    }
    pub(super) fn write(addr: usize, value: u32) {
        unsafe { ptr::write_volatile(addr as *mut u32, value) }
    }

    fn pll_control(value: u32) {
        write(PLL0CON, value);
        for byte in PLL_FEED_SEQUENCE {
            write(PLL0FEED, byte);
        }
    }

    pub fn init() {
        // A ROM Go into SRAM can leave its final reply in UART0's shift register.
        #[cfg(feature = "ram-trial")]
        while read(uart0::LSR) & uart0::TEMT == 0 {}
        pll_control(0);
        // UART autobaud at 187500 needs more than the crystal alone (UM10139 10.3.13).
        write(PLL0CFG, PLL_PSEL_DIV2 | (PLL_MULTIPLIER - 1));
        pll_control(PLL_ENABLE);
        while read(PLL0STAT) & PLL_LOCKED == 0 {}
        pll_control(PLL_ENABLE | PLL_CONNECT);
        unsafe extern "C" {
            fn arm7_enable_mam();
        }
        // Repeat the reset sequence at 48 MHz with IRQ/FIQ still masked.
        unsafe { arm7_enable_mam() }
        write(APBDIV, APB_SAME_AS_CPU);
        write(PCONP, read(PCONP) | UART0_POWER);
        write(
            PINSEL0,
            (read(PINSEL0) & !UART0_PIN_MASK) | UART0_PIN_FUNCTIONS,
        );
        write(uart0::FDR, uart0::INTEGER_DIVIDER);
        write(uart0::LCR, uart0::FORMAT_8N1);
        write(uart0::IER, 0);
        write(uart0::FCR, uart0::FIFO_ENABLE_AND_RESET);
        write(uart0::TER, uart0::TX_ENABLE);
    }

    use tekmar_tn4_firmware::diagnostics::errors::{ErrorBook, HostError};

    #[derive(Default)]
    struct UartRx {
        damaged: bool,
    }

    impl UartRx {
        // LSR clears receive error flags even when read just to check TX readiness.
        fn status(&mut self, errors: &mut ErrorBook, ms: u32) -> u32 {
            let status = read(uart0::LSR);
            if status & uart0::RX_ERRORS != 0 {
                self.damaged = true;
                for (flag, reason) in [
                    (uart0::OVERRUN, HostError::UartOverrun),
                    (uart0::PARITY, HostError::UartParity),
                    (uart0::FRAMING, HostError::UartFraming),
                    (uart0::BREAK, HostError::UartBreak),
                ] {
                    if status & flag != 0 {
                        errors.host(reason, ms);
                    }
                }
            }
            status
        }

        fn try_receive(&mut self, errors: &mut ErrorBook, ms: u32) -> Result<Option<u8>, ()> {
            let status = self.status(errors, ms);
            let byte = (status & uart0::RX_READY != 0).then(|| read(uart0::DATA) as u8);
            if core::mem::take(&mut self.damaged) {
                Err(())
            } else {
                Ok(byte)
            }
        }
    }

    pub fn enter_isp() -> ! {
        pll_control(0); // ROM ISP expects to run from the crystal.
        unsafe extern "C" {
            fn rom_iap(command: *const u32, result: *mut u32) -> !;
        }
        let command = [IAP_REINVOKE_ISP, 0, 0, 0, 0];
        let mut result = [0; 5];
        // Capture teardown masks IRQ/FIQ; command tables and stack are in user RAM.
        unsafe { rom_iap(command.as_ptr(), result.as_mut_ptr()) }
    }
}

/// # Safety
/// Reset must own this initialized static exclusively and pass it exactly once.
unsafe fn reset_resource<T>(storage: *mut T) -> &'static mut T {
    unsafe { &mut *storage }
}

#[unsafe(no_mangle)]
static mut BOOT_EXECUTOR: runtime::BootExecutor = runtime::BootExecutor::EMPTY;

/// # Safety
/// Reset passes exclusive ownership of BOOT_EXECUTOR after RAM initialization.
#[unsafe(no_mangle)]
unsafe extern "C" fn firmware_main(executor: &'static mut runtime::BootExecutor) -> ! {
    board::init();
    // Reset transfers exclusive ownership; neither resource can be taken again
    // by safe Rust. The large objects stay in their linker-assigned RAM banks.
    executor.start(unsafe { application::BootResources::from_reset() })
}
