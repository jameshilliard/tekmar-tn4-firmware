use super::{PINSEL0, lpc2146::gpio, read, write};
use tekmar_tn4_firmware::diagnostics::errors::{ErrorBook, LineError};
use tekmar_tn4_firmware::hardware::BOARD;
use tekmar_tn4_firmware::tn4::tx::{Action, Mode, Outcome, Request, Sender};

const FIO: usize = gpio::FIO0;
const MASK: usize = FIO + gpio::MASK;
const PIN: usize = FIO + gpio::PIN;
const SET: usize = FIO + gpio::SET;
const CLR: usize = FIO + gpio::CLR;
const TX_PINS: &[usize] = BOARD.tx_pins();

pub(super) struct Attempt {
    sender: Sender,
    pin: LineDriver,
    completion: Option<Completion>,
}

#[derive(Clone, Copy)]
pub(super) struct Completion {
    pub outcome: Outcome,
    pub fault_at: Option<u32>,
    pub sampled_at: u32,
}

pub(super) struct LineDriver {
    tx: u32,
    rx: u32,
    mask: u32,
    enabled: bool,
}

impl LineDriver {
    pub(super) fn claim(port: u8, rx_pin: u32, errors: &mut ErrorBook, ms: u32) -> Option<Self> {
        let pin = *TX_PINS.get(usize::from(port))?;
        let tx = 1 << pin;
        let rx = 1 << rx_pin;
        if read(FIO) & tx != 0
            || (read(PINSEL0 + size_of::<u32>() * (pin / gpio::PINS_PER_MUX_REGISTER))
                >> (gpio::MUX_BITS * (pin % gpio::PINS_PER_MUX_REGISTER)))
                & gpio::MUX_MASK
                != 0
        {
            errors.line(usize::from(port), LineError::PinUnavailable, ms);
            return None; // not an unclaimed GPIO input
        }
        let mask = read(MASK);
        write(MASK, mask & !(rx | tx));
        Some(Self {
            tx,
            rx,
            mask,
            enabled: false,
        })
    }

    pub(super) fn drive(&mut self, high: bool) {
        write(if high { SET } else { CLR }, self.tx);
        if !self.enabled {
            critical_section::with(|_| write(FIO, read(FIO) | self.tx));
            self.enabled = true;
        }
    }
    fn release(&mut self) {
        if self.enabled {
            write(CLR, self.tx);
            critical_section::with(|_| write(FIO, read(FIO) & !self.tx));
            self.enabled = false;
        }
    }
}

impl Drop for LineDriver {
    fn drop(&mut self) {
        self.release();
        write(
            MASK,
            (read(MASK) & !(self.tx | self.rx)) | (self.mask & (self.tx | self.rx)),
        );
    }
}

impl Attempt {
    pub(super) fn body(&self) -> &[u8] {
        self.sender.body()
    }

    pub(super) fn started(&self) -> bool {
        self.sender.started()
    }

    pub(super) fn owns_received_frame(&self) -> bool {
        self.deadline().is_some()
            || self
                .completion
                .is_some_and(|tx| matches!(tx.outcome, Outcome::Ack | Outcome::NoAck))
    }

    pub(super) fn deadline(&self) -> Option<u32> {
        self.sender.deadline()
    }

    pub(super) fn completion(&self) -> Option<Completion> {
        self.completion
    }

    pub(super) fn respond(&mut self, dominant: bool) {
        debug_assert!(!self.started());
        if dominant {
            self.pin.drive(true);
        } else {
            self.pin.release();
        }
    }

    #[inline(never)]
    pub(super) fn new(
        request: &Request,
        rx_pin: u32,
        now: u32,
        mode: Mode,
        errors: &mut ErrorBook,
        ms: u32,
    ) -> Option<Self> {
        Some(Self {
            pin: LineDriver::claim(request.port, rx_pin, errors, ms)?,
            sender: Sender::new(request, now, mode),
            completion: None,
        })
    }

    pub(super) fn yield_arbitration(&mut self, now: u32) {
        let reset = self.sender.retry_arbitration(now);
        debug_assert!(reset);
        self.completion = None;
    }

    pub(super) fn poll(&mut self, now: u32, may_start: bool) {
        if self.completion.is_some() || (!may_start && self.sender.hold_if_waiting(now)) {
            return;
        }
        let (outcome, fault_at) = match self.sender.poll(now, read(PIN) & self.pin.rx != 0) {
            Action::Drive(high) => {
                self.pin.drive(high);
                return;
            }
            Action::Finish(outcome) => (outcome, None),
            Action::Fault { outcome, next_bit } => (outcome, Some(next_bit)),
            Action::None => return,
        };
        // Release immediately; trace ordering must not hold the physical pin.
        self.pin.release();
        self.completion = Some(Completion {
            outcome,
            fault_at,
            sampled_at: now,
        });
    }
}
