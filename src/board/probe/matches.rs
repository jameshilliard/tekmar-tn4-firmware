//! Each CAPn input shares its timer's MRn between reception, responses
//! and active transmission. Only the foreground can admit a new sender.
use super::{CaptureInput, IR, MCR, TC, read, timer, write};
use crate::board::transmit::{Attempt, LineDriver};
use core::{cell::Cell, mem::MaybeUninit};
use critical_section::{CriticalSection, Mutex};
use tekmar_tn4_firmware::{
    diagnostics::{errors::ErrorBook, timing::TransmitTiming},
    tn4::{
        PORT_COUNT,
        link::{Inbox, Link, Listen},
        tx::Outcome,
    },
};

type Slot = &'static mut Option<Attempt>;

struct Flight {
    slot: Slot,
    start_us: u32,
    start_ms: u32,
}

pub(super) struct Channel {
    link: Link,
    listen: Listen,
    pin: Option<LineDriver>,
    flight: Option<Flight>,
    timing: TransmitTiming,
    inbox: &'static mut Inbox,
}

type Shared = Mutex<Cell<Option<&'static mut Channel>>>;
static CHANNELS: [Shared; PORT_COUNT] = [const { Mutex::new(Cell::new(None)) }; PORT_COUNT];

// Borrow the unique channel only with IRQs masked. No second owner can
// touch the line or replace a frame while it is being collected.
fn access<R>(port: usize, cs: CriticalSection<'_>, f: impl FnOnce(&mut Channel) -> R) -> Option<R> {
    let cell = CHANNELS.get(port)?.borrow(cs);
    let channel = cell.take()?;
    let result = f(channel);
    cell.set(Some(channel));
    Some(result)
}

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

    fn arm(self, due: u32, cs: CriticalSection<'_>) {
        let t = self.timer.base();
        self.compare(due);
        let control = read(t + MCR);
        if control & self.match_enable() == 0 {
            write(t + MCR, control | self.match_enable());
        }
        // MRn signals equality only. If we missed it during programming,
        // wake the same task to recheck the original slot after IRQ return.
        if read(t + TC).wrapping_sub(due) as i32 >= 0 && read(t + IR) & self.match_flag() == 0 {
            let cell = DUE.borrow(cs);
            let mut next = cell.get();
            next[self.timer as usize] |= self.match_flag();
            cell.set(next);
            if let Some(task) = super::LINE_TASK.borrow(cs).get() {
                embassy_executor::raw::wake_task(task);
            }
        }
    }

    fn disarm(self) {
        let t = self.timer.base();
        write(t + MCR, read(t + MCR) & !self.match_enable());
        write(t + IR, self.match_flag());
    }
}

pub(super) fn install(
    storage: &'static mut [MaybeUninit<Channel>; PORT_COUNT],
    received: &'static mut [Inbox; PORT_COUNT],
    initial: u32,
    errors: &mut ErrorBook,
) -> [LineState; PORT_COUNT] {
    let mut states = [LineState::default(); PORT_COUNT];
    for (p, (slot, inbox)) in storage.iter_mut().zip(received).enumerate() {
        let input = super::INPUTS[p];
        let pin = LineDriver::claim(p as u8, input.pin, errors, 0);
        states[p].available = pin.is_some();
        let channel = slot.write(Channel {
            link: Link::new(initial & (1 << input.pin) != 0),
            listen: Listen::Normal,
            pin,
            flight: None,
            timing: TransmitTiming::EMPTY,
            inbox,
        });
        if let Some(due) = channel.link.deadline(channel.listen) {
            critical_section::with(|cs| input.arm(due, cs));
        }
        critical_section::with(|cs| CHANNELS[p].borrow(cs).set(Some(channel)));
    }
    states
}

pub(super) fn stop() {
    critical_section::with(|cs| {
        for slot in &CHANNELS {
            if let Some(channel) = slot.borrow(cs).take() {
                channel.pin = None;
            }
        }
    });
}

#[derive(Clone, Copy, Default)]
pub(super) struct LineState {
    pub available: bool,
    pub idle: bool,
    pub stuck: bool,
    pub recovering: bool,
    pub busy: bool,
}

impl LineState {
    pub fn busy(&self) -> bool {
        self.busy
    }
}

// A queued attempt remains in the foreground. At SOF only its unique
// slot reference moves, not another copy of the packet.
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
        self.local
            .as_deref()
            .and_then(Option::as_ref)
            .is_some_and(|a| !a.started())
    }

    pub fn started(&self) -> bool {
        !self.empty() && !self.queued()
    }

    pub fn attempt_mut(&mut self) -> Option<&mut Attempt> {
        self.local.as_deref_mut()?.as_mut()
    }

    pub fn set(&mut self, attempt: Option<Attempt>) {
        if let Some(slot) = self.local.as_deref_mut() {
            *slot = attempt;
        }
    }

    pub fn collect(&mut self, port: usize, state: &mut LineState) -> Option<Inbox> {
        critical_section::with(|cs| {
            access(port, cs, |c| {
                state.idle = c.link.rx.idle();
                state.stuck = c.link.rx.stuck_dominant();
                state.recovering = c.link.rx.recovering();
                state.busy = c.link.responding(c.listen);
                if let Some(active) = c.flight.take() {
                    if active
                        .slot
                        .as_ref()
                        .is_some_and(|a| a.completion().is_some())
                    {
                        self.local = Some(active.slot);
                    } else {
                        c.flight = Some(active);
                    }
                }
                c.inbox
                    .pending()
                    .then(|| core::mem::replace(c.inbox, Inbox::EMPTY))
            })
            .flatten()
        })
    }

    pub fn start(
        &mut self,
        port: usize,
        may_start: bool,
        ms: u32,
        notify: impl FnOnce(&[u8]),
    ) -> bool {
        let Some(input) = super::INPUTS.get(port) else {
            return false;
        };
        critical_section::with(|cs| {
            access(port, cs, |c| {
                let (Some(attempt), Some(pin)) = (self.attempt_mut(), &mut c.pin) else {
                    return false;
                };
                if c.link.responding(c.listen) || c.inbox.pending() {
                    return false;
                }
                let t = input.timer.base();
                let now = read(t + TC);
                attempt.poll(
                    now,
                    may_start && (c.listen != Listen::Normal || c.link.rx.idle()),
                    pin,
                );
                let Some(due) = attempt.deadline() else {
                    return false;
                };
                notify(attempt.body());
                let Some(slot) = self.local.take() else {
                    return false;
                };
                c.timing.start(now);
                c.flight = Some(Flight {
                    slot,
                    start_us: now,
                    start_ms: ms,
                });
                write(t + IR, input.match_flag());
                input.arm(due, cs);
                true
            })
            .unwrap_or(false)
        })
    }
}

impl Channel {
    fn tx_deadline(&self) -> Option<u32> {
        self.flight.as_ref()?.slot.as_ref()?.deadline()
    }

    #[inline(never)]
    fn transmit(&mut self, at: u32, due: u32) {
        let (Some(active), Some(pin)) = (self.flight.as_mut(), self.pin.as_mut()) else {
            return;
        };
        let Some(attempt) = active.slot.as_mut() else {
            return;
        };
        attempt.poll(at, false, pin);
        let done = attempt.completion();
        let missed = done.is_some_and(|c| c.outcome == Outcome::Late);
        let ms = if missed {
            active
                .start_ms
                .wrapping_add(at.wrapping_sub(active.start_us) / 1000)
        } else {
            0
        };
        self.timing.service(at, missed.then_some(due), ms);
        if let Some(fault) = done.and_then(|c| c.fault_at) {
            self.link.recover(fault);
        }
    }

    #[inline(never)]
    fn receive(&mut self, now: u32, edge: Option<(u32, bool)>, local: bool) {
        self.link.sample(now, edge, local, self.listen, self.inbox);
    }

    fn respond(&mut self, now: u32) {
        if let Some(high) = self.link.response(now, self.listen)
            && let Some(pin) = self.pin.as_mut()
        {
            if high {
                pin.drive(true);
                if self.listen == Listen::Normal {
                    self.link.rx.verify_response_drive();
                }
            } else {
                pin.release();
            }
        }
    }

    #[inline(never)]
    fn service(&mut self, input: &CaptureInput, flags: u32, cs: CriticalSection<'_>) {
        let t = input.timer.base();
        let edge = input.capture(flags);
        let tx = self.tx_deadline();
        if flags & input.match_flag() != 0 {
            write(t + IR, input.match_flag());
        } else if tx.is_some()
            && let Some((at, _)) = edge
        {
            // Echo transitions must not move the active sender's clock.
            self.receive(at, edge, true);
            return;
        }
        let now = read(t + TC);
        self.receive(now, edge, tx.is_some());
        if let Some(due) = tx
            && now.wrapping_sub(due) as i32 >= 0
        {
            self.transmit(now, due);
        }
        // During a send the same half-bit ticks also decode our echo.
        // A Normal TX fault hands the next slot directly to recovery.
        if let Some(due) = self.tx_deadline() {
            // An active sender stops before reaching half its next interval.
            input.compare(due);
            return;
        }
        self.respond(now);
        if let Some(due) = self.link.deadline(self.listen) {
            input.arm(due, cs);
        } else {
            input.disarm();
        }
    }
}

static DUE: Mutex<Cell<[u32; 2]>> = Mutex::new(Cell::new([0; 2]));

pub(super) fn dispatch(pending: [u32; 2], cs: CriticalSection<'_>) {
    let due = DUE.borrow(cs).take();
    for (p, input) in super::INPUTS.iter().enumerate() {
        let i = input.timer as usize;
        let flags = pending[i] | due[i];
        if flags & (input.match_flag() | input.capture_flag()) != 0 {
            access(p, cs, |channel| channel.service(input, flags, cs));
        }
    }
}

pub(super) fn timing(port: u8) -> TransmitTiming {
    critical_section::with(|cs| access(usize::from(port), cs, |c| c.timing))
        .unwrap_or(TransmitTiming::EMPTY)
}

pub(super) fn counts() -> [u32; PORT_COUNT] {
    critical_section::with(|cs| {
        core::array::from_fn(|p| access(p, cs, |c| c.link.rx.stats.edges).unwrap_or_default())
    })
}

pub(super) fn transition_busy(cs: CriticalSection<'_>) -> bool {
    (0..PORT_COUNT).any(|p| {
        access(p, cs, |c| c.link.responding(c.listen) || c.inbox.pending()).unwrap_or(true)
    })
}

pub(super) fn configure(cs: CriticalSection<'_>, raw: bool, ack_mask: u8) {
    for p in 0..PORT_COUNT {
        access(p, cs, |c| {
            c.listen = if !raw {
                Listen::Normal
            } else if ack_mask & (1 << p) != 0 {
                Listen::AckOnly
            } else {
                Listen::Passive
            };
        });
    }
}
