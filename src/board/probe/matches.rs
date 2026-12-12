//! Each CAPn input has its own MRn on the same free-running timer.
//! Only the foreground admits a frame. From SOF through release the
//! interrupt executor owns the sender, including arbitration and echo.
use super::{CaptureInput, IR, MCR, TC, read, timer, write};
use crate::board::transmit::Attempt;
use core::cell::Cell;
use critical_section::Mutex;
use tekmar_tn4_firmware::{
    diagnostics::timing::TransmitTiming,
    tn4::{PORT_COUNT, tx::Outcome},
};

type Slot = &'static mut Option<Attempt>;

struct Flight {
    slot: Slot,
    start_us: u32,
    start_ms: u32,
}

struct Channel {
    flight: Cell<Option<Flight>>,
    timing: Cell<TransmitTiming>,
}

static CHANNELS: [Mutex<Channel>; PORT_COUNT] = [const {
    Mutex::new(Channel {
        flight: Cell::new(None),
        timing: Cell::new(TransmitTiming::EMPTY),
    })
}; PORT_COUNT];

impl CaptureInput {
    fn match_flag(self) -> u32 {
        1 << self.channel
    }

    fn match_enable(self) -> u32 {
        timer::MATCH_IRQ << (timer::MATCH_FIELD_BITS * self.channel)
    }

    fn compare(self, due: u32) {
        let address = self.timer.base() + timer::MATCH0 + size_of::<u32>() * self.channel;
        write(address, due);
    }

    fn disarm(self) {
        let t = self.timer.base();
        write(t + MCR, read(t + MCR) & !self.match_enable());
        write(t + IR, self.match_flag());
    }
}

// Transfer the unique slot reference, not a second copy of the packet.
// The IRQ leaves a finished attempt intact for ordered foreground reporting.
pub(super) struct Line {
    local: Option<Slot>,
}

impl Line {
    pub fn new(slot: Slot) -> Self {
        Self { local: Some(slot) }
    }

    pub fn empty(&self) -> bool {
        matches!(self.local.as_deref(), Some(None))
    }

    pub fn queued(&self) -> bool {
        self.attempt().is_some_and(|a| !a.started())
    }

    pub fn started(&self) -> bool {
        self.local.is_none() || self.attempt().is_some_and(Attempt::started)
    }

    pub fn owns_received_frame(&self) -> bool {
        self.local.is_none() || self.attempt().is_some_and(Attempt::owns_received_frame)
    }

    pub fn attempt(&self) -> Option<&Attempt> {
        self.local.as_deref()?.as_ref()
    }

    pub fn attempt_mut(&mut self) -> Option<&mut Attempt> {
        self.local.as_deref_mut()?.as_mut()
    }

    pub fn set(&mut self, attempt: Option<Attempt>) {
        if let Some(slot) = self.local.as_deref_mut() {
            *slot = attempt;
        }
    }

    pub fn collect(&mut self, port: usize) {
        if self.local.is_some() {
            return;
        }
        if let Some(channel) = CHANNELS.get(port) {
            critical_section::with(|cs| {
                let cell = &channel.borrow(cs).flight;
                if let Some(active) = cell.take() {
                    if active
                        .slot
                        .as_ref()
                        .is_some_and(|a| a.completion().is_some())
                    {
                        self.local = Some(active.slot);
                    } else {
                        cell.set(Some(active));
                    }
                }
            });
        }
    }

    pub fn start(
        &mut self,
        port: usize,
        may_start: bool,
        ms: u32,
        notify: impl FnOnce(&[u8]),
    ) -> bool {
        let Some(channel) = CHANNELS.get(port) else {
            return false;
        };
        let Some(&input) = super::INPUTS.get(port) else {
            return false;
        };
        critical_section::with(|cs| {
            let Some(attempt) = self.attempt_mut() else {
                return false;
            };
            let t = input.timer.base();
            let now = read(t + TC);
            attempt.poll(now, may_start);
            let Some(due) = attempt.deadline() else {
                return false;
            };
            notify(attempt.body());
            let Some(slot) = self.local.take() else {
                return false;
            };
            let line = channel.borrow(cs);
            let mut timing = line.timing.get();
            timing.start(now);
            line.timing.set(timing);
            line.flight.set(Some(Flight {
                slot,
                start_us: now,
                start_ms: ms,
            }));
            write(t + IR, input.match_flag());
            input.compare(due);
            write(t + MCR, read(t + MCR) | input.match_enable());
            // A match is equality-triggered. Never wait for a counter wrap
            // if the first deadline elapsed while the channel was armed.
            if read(t + TC).wrapping_sub(due) as i32 >= 0 {
                line.service(input);
            }
            true
        })
    }
}

impl Channel {
    #[inline(never)]
    fn measure(&self, active: &Flight, at: u32, missed: Option<u32>) {
        let mut timing = self.timing.get();
        let ms = if missed.is_some() {
            active
                .start_ms
                .wrapping_add(at.wrapping_sub(active.start_us) / 1000)
        } else {
            0
        };
        timing.service(at, missed, ms);
        self.timing.set(timing);
    }

    fn service(&self, input: CaptureInput) {
        let t = input.timer.base();
        write(t + IR, input.match_flag());
        let Some(active) = self.flight.take() else {
            input.disarm();
            return;
        };
        if let Some(attempt) = active.slot.as_mut()
            && let Some(due) = attempt.deadline()
        {
            let at = read(t + TC);
            attempt.poll(at, false);
            let missed = attempt
                .completion()
                .is_some_and(|c| c.outcome == Outcome::Late);
            if let Some(next) = attempt.deadline() {
                // Sender advances from the scheduled time, never from ISR entry.
                input.compare(next);
            } else {
                input.disarm();
            }
            self.measure(&active, at, missed.then_some(due));
        } else {
            input.disarm();
        }
        self.flight.set(Some(active));
    }
}

pub(super) fn dispatch(pending: [u32; 2], cs: critical_section::CriticalSection<'_>) {
    for (input, channel) in super::INPUTS.iter().zip(&CHANNELS) {
        if pending[input.timer as usize] & input.match_flag() != 0 {
            channel.borrow(cs).service(*input);
        }
    }
}

pub(super) fn timing(port: u8) -> TransmitTiming {
    CHANNELS
        .get(usize::from(port))
        .map_or(TransmitTiming::EMPTY, |channel| {
            critical_section::with(|cs| channel.borrow(cs).timing.get())
        })
}
