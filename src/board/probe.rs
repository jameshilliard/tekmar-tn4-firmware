//! Timer capture and active TX at IRQ priority; decode in the foreground.
use super::{
    PCONP, PINSEL0,
    lpc2146::{PRESCALE_MICROSECONDS, gpio, timer},
    read, write,
};
use core::{cell::Cell, future::poll_fn, task::Poll};
use critical_section::Mutex;
use embassy_executor::raw;
use tekmar_tn4_firmware::tn4::{Edges, PORT_COUNT};

const TIMERS: [usize; 2] = [timer::TIMER0, 0xe000_8000];
const IR: usize = 0;
use timer::{CONTROL as TCR, COUNTER as TC, MATCH_CONTROL as MCR, PRESCALE as PR};
const CAPTURE_PIN_FUNCTION: u32 = 2;
const CCR: usize = timer::CAPTURE_CONTROL;
const CR0: usize = 0x2c;
const CTCR: usize = timer::COUNT_CONTROL;
const TIMER_POWER: u32 = timer::TIMER0_POWER | (1 << 2);
const FIO0MASK: usize = gpio::FIO0 + gpio::MASK;
const FIO0PIN: usize = gpio::FIO0 + gpio::PIN;

#[derive(Clone, Copy)]
enum CaptureTimer {
    Timer0,
    Timer1,
}

impl CaptureTimer {
    fn base(self) -> usize {
        TIMERS[self as usize]
    }
}

#[derive(Clone, Copy)]
struct CaptureInput {
    pin: u32,
    timer: CaptureTimer,
    channel: usize,
}
impl CaptureInput {
    const fn new(pin: u32, timer: CaptureTimer, channel: usize) -> Self {
        Self {
            pin,
            timer,
            channel,
        }
    }
    fn timestamp(self) -> u32 {
        read(self.timer.base() + CR0 + size_of::<u32>() * self.channel)
    }
}
// Physical P0 pin, peripheral timer and CAP channel in gateway port order.
const INPUTS: [CaptureInput; PORT_COUNT] = [
    CaptureInput::new(4, CaptureTimer::Timer0, 1),
    CaptureInput::new(11, CaptureTimer::Timer1, 1),
    CaptureInput::new(6, CaptureTimer::Timer0, 2),
    CaptureInput::new(10, CaptureTimer::Timer1, 0),
    #[cfg(not(feature = "485"))]
    CaptureInput::new(2, CaptureTimer::Timer0, 0),
];

fn next_edge_flags(high: bool) -> u32 {
    timer::CAPTURE_IRQ
        | if high {
            timer::CAPTURE_FALLING
        } else {
            timer::CAPTURE_RISING
        }
}

static LINE_TASK: Mutex<Cell<Option<raw::TaskRef>>> = Mutex::new(Cell::new(None));
static EDGES: [Mutex<Cell<Edges>>; PORT_COUNT] =
    [const { Mutex::new(Cell::new(Edges::EMPTY)) }; PORT_COUNT];

pub(crate) fn wake_lines() {
    // The initial spawn has already queued the first poll. Subsequent
    // timer IRQs will poll immediately, so no extra software IRQ is needed.
    if let Some(task) = critical_section::with(|cs| LINE_TASK.borrow(cs).get()) {
        raw::wake_task_no_pend(task);
    }
}

pub(crate) fn line_task(_: ()) -> impl Future<Output = ()> {
    poll_fn(|cx| {
        let pending = TIMERS.map(|t| read(t + IR));
        critical_section::with(|cs| {
            LINE_TASK
                .borrow(cs)
                .set(raw::try_task_from_waker(cx.waker()));
            matches::dispatch(pending, cs);
            capture_edges(pending, cs);
        });
        Poll::<()>::Pending
    })
}

// Keep the receive batch off the stack during TX bit generation.
#[inline(never)]
fn capture_edges(pending: [u32; 2], cs: critical_section::CriticalSection<'_>) {
    for (input, queue) in INPUTS.iter().zip(&EDGES) {
        let flag = 1 << (timer::FIRST_CAPTURE_IRQ + input.channel);
        if pending[input.timer as usize] & flag == 0 {
            continue;
        }
        let t = input.timer.base();
        let at = input.timestamp();
        write(t + IR, flag);
        let shift = timer::CAPTURE_FIELD_BITS * input.channel;
        let ccr = read(t + CCR);
        let high = ccr & (timer::CAPTURE_RISING << shift) != 0;
        write(
            t + CCR,
            (ccr & !(timer::CAPTURE_FIELD_MASK << shift)) | (next_edge_flags(high) << shift),
        );
        let cell = queue.borrow(cs);
        let mut batch = cell.get();
        batch.push(at, high);
        cell.set(batch);
    }
}

pub struct Capture {
    mux: u32,
    power: u32,
    mask: u32,
    initial: u32,
}

impl Capture {
    fn arm() -> Self {
        let mut saved = Self {
            mux: read(PINSEL0),
            power: read(PCONP),
            mask: read(FIO0MASK),
            initial: 0,
        };
        write(PCONP, saved.power | TIMER_POWER);
        for t in TIMERS {
            write(t + TCR, timer::RESET); // stop and reset counter and prescaler
            write(t + MCR, 0);
            write(
                t + timer::EXTERNAL_MATCH,
                read(t + timer::EXTERNAL_MATCH) & timer::MATCH_LEVELS,
            );
            write(t + CCR, 0);
            write(t + CTCR, 0); // timer mode, not external event counter
            write(t + PR, PRESCALE_MICROSECONDS); // 48 MHz peripheral clock -> microseconds
        }
        let mut mux = saved.mux;
        let mut mask = saved.mask;
        for CaptureInput { pin, .. } in INPUTS {
            mux = (mux & !(gpio::MUX_MASK << (gpio::MUX_BITS as u32 * pin)))
                | (CAPTURE_PIN_FUNCTION << (gpio::MUX_BITS as u32 * pin));
            mask &= !(1 << pin);
        }
        write(PINSEL0, mux);
        write(FIO0MASK, mask);
        saved.initial = read(FIO0PIN);
        let mut captures = [0; TIMERS.len()];
        for input in INPUTS {
            let flags = next_edge_flags(saved.initial & (1 << input.pin) != 0);
            captures[input.timer as usize] |= flags << (timer::CAPTURE_FIELD_BITS * input.channel);
        }
        for (t, ccr) in TIMERS.into_iter().zip(captures) {
            write(t + IR, timer::CLEAR_ALL_IRQS);
            write(t + CCR, ccr);
            write(t + TCR, timer::ENABLE);
        }
        crate::runtime::enable();
        saved
    }
}

mod matches;
mod stream;
pub(crate) use stream::{BootResources, run};

impl Drop for Capture {
    fn drop(&mut self) {
        crate::runtime::disable();
        for t in TIMERS {
            write(t + CCR, 0);
            write(t + MCR, 0);
            write(t + TCR, 0);
            write(t + IR, timer::CLEAR_ALL_IRQS);
        }
        write(PINSEL0, self.mux);
        write(FIO0MASK, self.mask);
        write(
            PCONP,
            (read(PCONP) & !TIMER_POWER) | (self.power & TIMER_POWER),
        );
    }
}
