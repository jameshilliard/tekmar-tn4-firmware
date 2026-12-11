use super::super::baud::{Acquisition, Decoder};
use super::super::lpc2146::{timer, uart0};
use super::super::output::{Kind, Output};
use super::super::panel::Panel;
use super::super::transmit::{Attempt, LineDriver};
use super::{CCR, Capture, CaptureInput, INPUTS, IR, TC, TIMERS, next_edge_flags, read, write};
use core::mem::MaybeUninit;
use tekmar_tn4_firmware::block_cache::{
    Cache, Key, Layout, Routes, SLOTS, State, StatusCache, Store, Values,
};
use tekmar_tn4_firmware::diagnostics::errors::{ALL_SOURCES, ErrorBook, HostError, LineError};
use tekmar_tn4_firmware::diagnostics::timing::LinkTiming;
use tekmar_tn4_firmware::tn4::{ALL_PORTS_MASK, LAST_PORT, MAX_BYTES, PORT_COUNT};
use tekmar_tn4_firmware::tpck::{capture, raw, trace};
const MOVE_QUEUE_CAPACITY: usize = 128;
use embassy_futures::yield_now;
use tekmar_tn4_firmware::uptime::{Sample, Uptime};
use tekmar_tn4_firmware::{
    diagnostics,
    inventory::{AddressMove, Answer, BlockProbe, Broadcast, Inventory, LineProbe, NormalLine},
    normal_read::{NormalOperation, outcome_byte},
    tn4::{
        Frame, LinkResponse, Receiver, Trailer,
        tx::{Mode, Outcome, Request},
    },
    tpck,
    trpc::{AfterDrain, BridgeError, Call, Reply, method, service},
};

pub struct Receivers<'a> {
    _capture: Capture,
    rx: &'a mut [Receiver; PORT_COUNT],
    rising: [bool; PORT_COUNT],
}

impl<'a> Receivers<'a> {
    pub fn start(storage: &'a mut MaybeUninit<[Receiver; PORT_COUNT]>) -> Self {
        let capture = Capture::arm();
        let high = INPUTS.map(|input| capture.initial & (1 << input.pin) != 0);
        // Construct each decoder at its permanent address, not a port-sized
        // temporary array on the capture task's stack.
        let slots = storage.as_mut_ptr().cast::<Receiver>();
        for (p, level) in high.into_iter().enumerate() {
            // SAFETY: high and the array have exactly PORT_COUNT entries.
            unsafe {
                slots.add(p).write(Receiver::starting_at(level));
            }
        }
        Self {
            // SAFETY: the loop initialized every element of this exclusive store.
            rx: unsafe { storage.assume_init_mut() },
            rising: high.map(|level| !level),
            _capture: capture,
        }
    }

    pub fn poll(&mut self, now: [u32; 2], mut report: impl FnMut(usize, Frame<'_>)) {
        let pending = TIMERS.map(|t| read(t + IR));
        for (port, ((input, rising), rx)) in INPUTS
            .iter()
            .zip(&mut self.rising)
            .zip(self.rx.iter_mut())
            .enumerate()
        {
            let (timer, ch) = (input.timer, input.channel);
            let t = timer.base();
            let flag = 1 << (timer::FIRST_CAPTURE_IRQ + ch);
            let mut emit = |f: Frame<'_>| report(port, f);
            if pending[timer as usize] & flag != 0 {
                let at = input.timestamp();
                write(t + IR, flag);
                let next = next_edge_flags(*rising);
                write(
                    t + CCR,
                    (read(t + CCR)
                        & !(timer::CAPTURE_FIELD_MASK << (timer::CAPTURE_FIELD_BITS * ch)))
                        | (next << (timer::CAPTURE_FIELD_BITS * ch)),
                );
                rx.edge(at, *rising, &mut emit);
                *rising = !*rising;
            }
            rx.advance(now[timer as usize], emit);
        }
    }
}

struct CapturedFrame {
    bytes: [u8; MAX_BYTES],
    len: u8,
    flags: u8,
    observed: bool,
}

impl CapturedFrame {
    const EMPTY: Self = Self {
        bytes: [0; MAX_BYTES],
        len: 0,
        flags: 0,
        observed: false,
    };

    fn save(&mut self, frame: Frame<'_>) {
        self.observed = true;
        if matches!(frame.trailer, Trailer::Ack | Trailer::NoAck) {
            // One hardware capture edge per line cannot delimit two valid frames.
            let Some(dest) = self.bytes.get_mut(..frame.bytes.len()) else {
                self.len = 0;
                return;
            };
            dest.copy_from_slice(frame.bytes);
            self.len = frame.bytes.len() as u8;
            self.flags = (u8::from(frame.trailer == Trailer::Ack) * capture::ACK)
                | (u8::from(frame.early_start) * capture::EARLY_START);
        }
    }
}

#[derive(Clone, Copy)]
enum NormalTx {
    Idle,
    Probe(BlockProbe),
    CacheRead,
    StatusProbe,
    BlockVerify,
    HostOperation,
    #[cfg(feature = "485")]
    StockHost,
    Discovery(LineProbe),
    Setting,
    Broadcast(Broadcast),
}

impl NormalTx {
    fn trace_origin(self, operation: &NormalOperation) -> u8 {
        match self {
            Self::Setting => trace::SETTING,
            Self::Broadcast(_) => trace::BROADCAST,
            Self::Discovery(_) => trace::DISCOVERY,
            Self::Probe(_) | Self::CacheRead => trace::PROBE,
            Self::StatusProbe | Self::BlockVerify => trace::SWEEP,
            Self::HostOperation => operation.trace_origin(),
            #[cfg(feature = "485")]
            Self::StockHost => trace::STOCK_HOST,
            Self::Idle => trace::UNKNOWN_ORIGIN,
        }
    }
}

fn poll_attempt(
    attempt: &mut Attempt,
    port: usize,
    may_start: bool,
    ms: u32,
    timing: &mut LinkTiming,
) {
    let Some(input) = INPUTS.get(port) else {
        return;
    };
    let at = read(input.timer.base() + TC);
    let deadline = attempt.deadline();
    attempt.poll(at, may_start);
    if let Some(due) = deadline {
        let missed = attempt
            .completion()
            .is_some_and(|tx| tx.outcome == Outcome::Late);
        timing.poll_transmit(port, at, missed.then_some(due), ms);
    } else if attempt.started() && attempt.completion().is_none() {
        timing.start_transmit(port, at);
    }
}

fn poll_started(
    sending: &mut [Option<Attempt>; PORT_COUNT],
    response: &[LinkResponse; PORT_COUNT],
    ms: u32,
    timing: &mut LinkTiming,
) {
    // A started sender owns the pin. Do not let this pass start a queued
    // send or consume the outcome before earlier RX records are published.
    for (port, entry) in sending.iter_mut().enumerate() {
        if let Some(attempt) = entry
            && attempt.deadline().is_some()
            && response.get(port).is_some_and(|reply| !reply.busy())
        {
            poll_attempt(attempt, port, false, ms, timing);
        }
    }
}

fn raw_attempt(
    p: usize,
    body: Option<&[u8]>,
    errors: &mut ErrorBook,
    ms: u32,
) -> Result<Attempt, u8> {
    let req = body
        .and_then(|body| Request::new(p as u8, body))
        .ok_or(raw::rejected::INVALID_BODY)?;
    let input = INPUTS.get(p).ok_or(raw::rejected::INVALID_BODY)?;
    Attempt::new(
        &req,
        input.pin,
        read(input.timer.base() + TC),
        Mode::Raw,
        errors,
        ms,
    )
    .ok_or(raw::rejected::PIN_UNAVAILABLE)
}

pub(crate) struct BootResources {
    receivers: &'static mut MaybeUninit<[Receiver; PORT_COUNT]>,
    cache: Cache<'static>,
    inventory: &'static mut Inventory,
    moves: &'static mut heapless::Deque<AddressMove, MOVE_QUEUE_CAPACITY>,
    errors: &'static mut ErrorBook,
    traffic: &'static mut diagnostics::traffic::Traffic,
    reads: &'static mut [NormalOperation; PORT_COUNT],
    received: &'static mut [CapturedFrame; PORT_COUNT],
    out: &'static mut Output,
    sending: &'static mut [Option<Attempt>; PORT_COUNT],
}

impl BootResources {
    /// # Safety
    /// Only the reset entry may call this, once, after initializing all RAM banks.
    pub(crate) unsafe fn from_reset() -> Self {
        use crate::reset_resource;
        static mut DECODERS: MaybeUninit<[Receiver; PORT_COUNT]> = MaybeUninit::uninit();
        #[unsafe(link_section = ".low_bss")]
        static mut BLOCKS: [Key; SLOTS] = [Key::EMPTY; SLOTS];
        static mut VALUES: Values = Values::EMPTY;
        #[unsafe(link_section = ".bss.cache_state")]
        static mut ROUTES: Routes = Routes::EMPTY;
        #[unsafe(link_section = ".bss.cache_state")]
        static mut STATUS: StatusCache = StatusCache::new();
        #[unsafe(link_section = ".bss.cache_state")]
        static mut LAYOUT: Layout = Layout::EMPTY;
        #[unsafe(link_section = ".bss.cache_state")]
        static mut CACHE_STATE: State = State::EMPTY;
        #[cfg_attr(not(feature = "ram-trial"), unsafe(link_section = ".bss.inventory"))]
        static mut INVENTORY: Inventory = Inventory::new();
        static mut MOVES: heapless::Deque<AddressMove, MOVE_QUEUE_CAPACITY> =
            heapless::Deque::new();
        #[cfg_attr(not(feature = "ram-trial"), unsafe(link_section = ".bss.error_book"))]
        static mut ERRORS: ErrorBook = ErrorBook::EMPTY;
        #[unsafe(link_section = ".bss.traffic")]
        static mut TRAFFIC: diagnostics::traffic::Traffic = diagnostics::traffic::Traffic::EMPTY;
        #[unsafe(link_section = ".bss.normal_reads")]
        static mut READS: [NormalOperation; PORT_COUNT] =
            [const { NormalOperation::EMPTY }; PORT_COUNT];
        #[unsafe(link_section = ".low_bss")]
        static mut RECEIVED: [CapturedFrame; PORT_COUNT] =
            [const { CapturedFrame::EMPTY }; PORT_COUNT];
        #[unsafe(link_section = ".bss.uart_output")]
        static mut OUTPUT: Output = Output::EMPTY;
        #[unsafe(link_section = ".low_bss")]
        static mut SENDERS: MaybeUninit<[Option<Attempt>; PORT_COUNT]> = MaybeUninit::uninit();

        // These statics have no other access path. Do not assume None is all-zero.
        unsafe {
            Self {
                receivers: reset_resource(&raw mut DECODERS),
                cache: Cache {
                    store: Store {
                        keys: reset_resource(&raw mut BLOCKS),
                        values: reset_resource(&raw mut VALUES),
                        layout: reset_resource(&raw mut LAYOUT),
                    },
                    routes: reset_resource(&raw mut ROUTES),
                    state: reset_resource(&raw mut CACHE_STATE),
                    status: reset_resource(&raw mut STATUS),
                },
                inventory: reset_resource(&raw mut INVENTORY),
                moves: reset_resource(&raw mut MOVES),
                errors: reset_resource(&raw mut ERRORS),
                traffic: reset_resource(&raw mut TRAFFIC),
                reads: reset_resource(&raw mut READS),
                received: reset_resource(&raw mut RECEIVED),
                out: reset_resource(&raw mut OUTPUT),
                sending: reset_resource(&raw mut SENDERS).write([const { None }; PORT_COUNT]),
            }
        }
    }
}

fn receive_gap(cache: &mut Cache, line: &mut NormalLine, port: usize, time: Sample) {
    cache.gap(port, time.millis);
    line.map_gap(time.seconds);
}

pub(crate) async fn run(resources: BootResources) -> ! {
    let BootResources {
        receivers,
        mut cache,
        inventory,
        moves,
        errors,
        traffic,
        reads,
        received,
        out,
        sending,
    } = resources;
    let mut panel = Panel::init();
    let mut read_mask = 0u8;
    let mut uart = super::super::UartRx::default();
    let mut stuck = [false; PORT_COUNT];
    inventory.set_reporting(panel.reporting_at_boot(), 0);
    let mut bus = Receivers::start(receivers);
    let mut decoder = Decoder::default();
    #[cfg(feature = "485")]
    let mut stock_queue = tpck::host485::NativeQueue::EMPTY;
    let mut baud = Acquisition::new();
    let mut mode = tpck::mode::Selection::NORMAL;
    let mut trace_mask = 0u8;
    let mut reboot = false;
    let mut occupied = [false; PORT_COUNT];
    let mut owner = [NormalTx::Idle; PORT_COUNT];
    let mut response: [LinkResponse; PORT_COUNT] =
        core::array::from_fn(|_| LinkResponse::default());
    let mut response_pin: [Option<LineDriver>; PORT_COUNT] = core::array::from_fn(|_| None);
    let mut ack_mask = 0u8;
    let mut uptime = Uptime::default();
    let mut timing = LinkTiming::EMPTY;
    let mut last_service = None;
    loop {
        let raw = mode.raw();
        let raw_extensions = mode.extended();
        let us = crate::board::panel::now();
        timing.begin_pass(us);
        let time = uptime.sample(us);
        let seconds = time.seconds;
        cache.presence_time(seconds);
        let now = TIMERS.map(|t| read(t + TC));
        bus.poll(now, |p, frame| {
            if let Some(slot) = received.get_mut(p) {
                slot.save(frame);
            }
        });
        poll_started(sending, &response, time.millis, &mut timing);
        if !raw && !reboot && last_service != Some(seconds) {
            last_service = Some(seconds);
            cache.expire(time.millis);
            inventory.tick(seconds);
        }
        if read_mask != 0 {
            for (port, read) in reads.iter_mut().enumerate() {
                if read_mask & (1 << port) != 0
                    && !(matches!(owner[port], NormalTx::HostOperation)
                        && sending[port].as_ref().is_some_and(Attempt::started))
                {
                    read.expire(time.millis);
                }
            }
        }
        for (p, frame) in received.iter_mut().enumerate() {
            if !core::mem::take(&mut frame.observed) {
                continue;
            }
            panel.observe(p);
            let len = usize::from(core::mem::take(&mut frame.len));
            if len == 0 {
                continue;
            }
            let Some(body) = frame.bytes.get(..len) else {
                traffic.invalid(p);
                receive_gap(&mut cache, inventory.line(p), p, time);
                errors.line(p, LineError::BadEnd, time.millis);
                continue;
            };
            let local_echo = sending[p]
                .as_ref()
                .is_some_and(Attempt::owns_received_frame);
            if !local_echo {
                traffic.received(p, body);
            }
            if frame.flags & capture::ACK == 0 {
                errors.line(p, LineError::RxNoAck, time.millis);
            }
            if raw {
                let flags = frame.flags | (u8::from(local_echo) * capture::LOCAL_ECHO);
                out.capture(
                    Kind::Rx(p as u8),
                    raw_extensions,
                    [body, raw_extensions.then_some(flags).as_slice()],
                    time.millis,
                    errors,
                );
            } else if !reboot && !local_echo {
                #[cfg(feature = "485")]
                out.stock_native(p, body, time, errors);
                if trace_mask & (1 << p) != 0 {
                    out.trace(
                        capture::NATIVE,
                        p,
                        time.millis,
                        [body, &[frame.flags]],
                        errors,
                    );
                }
                if frame.flags & capture::EARLY_START == 0 {
                    // An RX on one port can arrive mid-bit on another. Keep
                    // trace encoding, cache work and inventory dispatch apart.
                    poll_started(sending, &response, time.millis, &mut timing);
                    let saved = cache.observe(p, body, time.millis, false);
                    poll_started(sending, &response, time.millis, &mut timing);
                    if let Some(i) = saved
                        && cache.state.subscribed
                        && !cache.state.reset_notice
                        && (!out.can_report()
                            || !out.enqueue(Kind::Control, tpck::TRPC, cache.notify(i).payload()))
                    {
                        cache.state.reset_notice = true;
                    }
                    if read_mask & (1 << p) != 0
                        && !reads[p].observe(p as u8, body, time.millis, |part| {
                            if !out.can_receive() {
                                return false;
                            }
                            out.enqueue(Kind::Control, tpck::TRPC, part.payload())
                        })
                    {
                        errors.line(p, LineError::NativeReadDrop, time.millis);
                    }
                    if let Some(moved) = inventory.observe(p, body, seconds) {
                        if moves.is_full() {
                            moves.pop_front();
                            errors.host(HostError::AddressNoticeDrop, time.millis);
                        }
                        let _ = moves.push_back(moved);
                    }
                } else {
                    receive_gap(&mut cache, inventory.line(p), p, time);
                }
            }
            // Dispatch can queue a full reply or update many devices. Do not
            // accumulate that work across lines before servicing the pins.
            poll_started(sending, &response, time.millis, &mut timing);
        }
        timing.end_receive(crate::board::panel::now());
        for p in 0..PORT_COUNT {
            let listening = !reboot && !sending[p].as_ref().is_some_and(Attempt::started);
            let mut fault_at = bus.rx[p].take_drive_fault();
            if fault_at.is_some() {
                receive_gap(&mut cache, inventory.line(p), p, time);
                errors.line(p, LineError::ResponseDrive, time.millis);
                inventory.line(p).sent(Outcome::EchoMismatch);
            }
            if let Some(at) = bus.rx[p].take_gap_fault() {
                receive_gap(&mut cache, inventory.line(p), p, time);
                errors.line(p, LineError::EarlyStart, time.millis);
                if !raw && listening {
                    inventory.line(p).start_backoff();
                    fault_at = Some(at);
                }
            }
            if let Some(fault) = bus.rx[p].take_failure() {
                if !sending[p].as_ref().is_some_and(Attempt::started) {
                    traffic.invalid(p);
                    receive_gap(&mut cache, inventory.line(p), p, time);
                }
                let code = match fault.reason {
                    capture::invalid::STUFFING => LineError::Stuffing,
                    capture::invalid::CRC => LineError::Crc,
                    capture::invalid::CRC_DELIMITER => LineError::CrcDelimiter,
                    capture::invalid::BAD_END => LineError::BadEnd,
                    _ => LineError::BadEnd,
                };
                errors.line(p, code, time.millis);
                let [lo, hi] = fault.bits.to_le_bytes();
                let parts: [&[u8]; 2] = [&[fault.reason, lo, hi], fault.bytes];
                if raw && raw_extensions {
                    out.capture(Kind::Invalid(p as u8), true, parts, time.millis, errors);
                } else if !raw && listening {
                    if trace_mask & (1 << p) != 0 {
                        out.trace(capture::INVALID, p, time.millis, parts, errors);
                    }
                    if fault_at.is_none() {
                        inventory.line(p).frame_error();
                        fault_at = Some(fault.next_bit);
                    }
                }
            }
            if let Some(at) = fault_at {
                response[p].recover(&mut bus.rx[p], at);
            }
            if bus.rx[p].stuck_dominant() {
                if !stuck[p] {
                    receive_gap(&mut cache, inventory.line(p), p, time);
                    errors.line(p, LineError::StuckDominant, time.millis);
                }
                stuck[p] = true;
                if !raw {
                    inventory.line(p).down();
                }
            } else {
                stuck[p] = false;
            }
            let counter = INPUTS[p].timer.base() + TC;
            let t = read(counter);
            let mut may_start =
                raw || inventory.line(p).may_start(t, bus.rx[p].idle()) && !bus.rx[p].recovering();
            if !raw && !reboot {
                let foreground = inventory.has_command(p) || inventory.has_broadcast(p);
                let read_active = read_mask & (1 << p) != 0;
                #[cfg(feature = "485")]
                let stock_pending = stock_queue.pending(p);
                #[cfg(not(feature = "485"))]
                let stock_pending = false;
                let host_read = read_active && reads[p].queued();
                let discovery = inventory.line(p).pending();
                let cache_idle = !foreground
                    && !read_active
                    && !stock_pending
                    && discovery.is_none()
                    && !inventory.has_reads(p);
                inventory.command_expire(p, seconds);
                let cancel = match owner[p] {
                    NormalTx::StatusProbe | NormalTx::BlockVerify => {
                        !cache_idle || !cache.status_probe_current(p)
                    }
                    NormalTx::CacheRead => !cache_idle || !cache.warm_current(p),
                    NormalTx::Probe(probe) => {
                        foreground
                            || read_active
                            || stock_pending
                            || !inventory.probe_current(probe, seconds)
                    }
                    NormalTx::Idle => false,
                    #[cfg(feature = "485")]
                    NormalTx::StockHost => false,
                    NormalTx::Discovery(probe) => {
                        foreground || read_active || stock_pending || discovery != Some(probe)
                    }
                    NormalTx::HostOperation => foreground || !host_read,
                    NormalTx::Setting => !inventory.command_frame_current(p),
                    NormalTx::Broadcast(tx) => inventory.stale_broadcast(p, tx, seconds),
                };
                if cancel && sending[p].as_ref().is_some_and(|a| !a.started()) {
                    if response[p].busy() {
                        // The queued sender still owns the response pin; never start its stale frame.
                        may_start = false;
                    } else {
                        sending[p] = None;
                        if let NormalTx::Probe(probe) = owner[p] {
                            inventory.defer_probe(probe, seconds);
                        }
                        if matches!(owner[p], NormalTx::StatusProbe) {
                            cache.status_probe_cancelled(p);
                        }
                        owner[p] = NormalTx::Idle;
                    }
                }
                if read_active
                    && !matches!(owner[p], NormalTx::HostOperation)
                    && out.can_dispatch()
                    && let Some(result) = reads[p].take_result(p as u8)
                {
                    // Subscribers must see older peer frames or their loss before completion.
                    out.boundary(Kind::Fence, result.payload());
                    inventory.end_native_edit(p, seconds);
                    read_mask &= !(1 << p);
                }
                #[cfg(feature = "485")]
                if !foreground
                    && !host_read
                    && sending[p].is_none()
                    && !response[p].busy()
                    && let Some(req) = stock_queue.take(p)
                {
                    response_pin[p] = None;
                    sending[p] =
                        Attempt::new(&req, INPUTS[p].pin, t, Mode::Normal, errors, time.millis);
                    if sending[p].is_some() {
                        owner[p] = NormalTx::StockHost;
                    } else {
                        out.enqueue(Kind::Control, tpck::TN4, &[tpck::host485::INVALID_RECORD]);
                    }
                }
                if (foreground || host_read || discovery.is_some() || inventory.has_reads(p))
                    && sending[p].is_none()
                    && !response[p].busy()
                {
                    if let Some(req) = inventory.command_frame(p) {
                        sending[p] =
                            Attempt::new(&req, INPUTS[p].pin, t, Mode::Normal, errors, time.millis);
                        if sending[p].is_some() {
                            owner[p] = NormalTx::Setting;
                        } else {
                            inventory.command_unavailable(p);
                        }
                    } else if out.can_receive()
                        && let Some(reply) = inventory.command_reply(p)
                    {
                        out.enqueue(Kind::Control, tpck::TRPC, reply.payload());
                    } else if let Some((tx, attempt)) =
                        inventory.claim_broadcast(p, seconds, |tx| {
                            let req = tx.frame(p as u8)?;
                            let attempt = Attempt::new(
                                &req,
                                INPUTS[p].pin,
                                t,
                                Mode::Normal,
                                errors,
                                time.millis,
                            )?;
                            Some((tx, attempt))
                        })
                    {
                        sending[p] = Some(attempt);
                        owner[p] = NormalTx::Broadcast(tx);
                    } else if !foreground
                        && host_read
                        && let Some(req) = reads[p].frame(p as u8)
                    {
                        sending[p] =
                            Attempt::new(&req, INPUTS[p].pin, t, Mode::Normal, errors, time.millis);
                        if sending[p].is_some() {
                            owner[p] = NormalTx::HostOperation;
                        } else {
                            reads[p].unavailable();
                        }
                    } else if !foreground
                        && !read_active
                        && let Some(probe) = discovery
                        && let Some(req) = probe.frame(p as u8)
                    {
                        sending[p] =
                            Attempt::new(&req, INPUTS[p].pin, t, Mode::Normal, errors, time.millis);
                        if sending[p].is_some() {
                            owner[p] = NormalTx::Discovery(probe);
                        }
                    } else if !foreground
                        && !read_active
                        && let Some(probe) = inventory.next_probe(p, time)
                        && let Some(req) = Request::new(p as u8, &probe.body())
                    {
                        sending[p] =
                            Attempt::new(&req, INPUTS[p].pin, t, Mode::Normal, errors, time.millis);
                        if sending[p].is_some() {
                            owner[p] = NormalTx::Probe(probe);
                        }
                    }
                }
                if cache_idle
                    && sending[p].is_none()
                    && !response[p].busy()
                    && may_start
                    && bus.rx[p].idle()
                    && !sending.iter().flatten().any(Attempt::started)
                {
                    // A due status slice can take one turn even during a long
                    // repair walk. Spacing leaves the other turns for blocks.
                    let quiet = cache.warm_quiet(p, time.millis);
                    let next = quiet
                        .then(|| cache.next_status_probe(p, time.millis))
                        .flatten()
                        .map(|r| (r, NormalTx::StatusProbe))
                        .or_else(|| {
                            if !cache.warm_due(p, time.millis) {
                                return None;
                            }
                            cache
                                .next_warm(p, time.millis)
                                .map(|r| (r, NormalTx::CacheRead))
                        })
                        .or_else(|| {
                            if !quiet {
                                return None;
                            }
                            cache
                                .next_block_verify(p, time.millis)
                                .map(|r| (r, NormalTx::BlockVerify))
                        });
                    if let Some((req, kind)) = next {
                        sending[p] =
                            Attempt::new(&req, INPUTS[p].pin, t, Mode::Normal, errors, time.millis);
                        if sending[p].is_some() {
                            owner[p] = kind;
                        } else if matches!(kind, NormalTx::CacheRead) {
                            cache.warm_finished(p, time.millis, None);
                        } else if matches!(kind, NormalTx::StatusProbe) {
                            cache.status_probe_cancelled(p);
                        }
                    }
                }
            }
            // A queued send is still a receiver until it actually drives SOF.
            // Never acknowledge our own transmission. Raw RX ACK is opt-in.
            let ack_slot = if listening
                && (if raw {
                    ack_mask & (1 << p) != 0
                } else {
                    !bus.rx[p].early_start()
                }) {
                bus.rx[p].ack_slot()
            } else {
                None
            };
            let response_at = if response[p].busy() || ack_slot.is_some() {
                read(counter)
            } else {
                t
            };
            if let Some(high) = response[p].poll(response_at, ack_slot) {
                if let Some(waiting) = sending[p].as_mut() {
                    waiting.respond(high);
                } else if high {
                    response_pin[p] =
                        LineDriver::claim(p as u8, INPUTS[p].pin, errors, time.millis);
                    if let Some(pin) = response_pin[p].as_mut() {
                        pin.drive(true);
                    }
                } else {
                    response_pin[p] = None;
                }
                if high && !raw && (sending[p].is_some() || response_pin[p].is_some()) {
                    bus.rx[p].verify_response_drive();
                }
            }
            // Background work on independent lines need not compete for the
            // bit timers. A queued read never blocks a ready line or foreground TX.
            if matches!(
                owner[p],
                NormalTx::CacheRead
                    | NormalTx::StatusProbe
                    | NormalTx::BlockVerify
                    | NormalTx::Discovery(_)
                    | NormalTx::Probe(_)
            ) && sending[p].as_ref().is_some_and(|a| !a.started())
            {
                may_start &= !sending.iter().flatten().any(Attempt::started);
                if matches!(
                    owner[p],
                    NormalTx::CacheRead | NormalTx::StatusProbe | NormalTx::BlockVerify
                ) {
                    may_start &= cache.warm_quiet(p, time.millis);
                }
            }
            if let Some(attempt) = sending[p].as_mut() {
                if !response[p].busy() && attempt.completion().is_none() {
                    let queued = !attempt.started();
                    poll_attempt(attempt, p, may_start, time.millis, &mut timing);
                    if queued && attempt.started() {
                        if read_mask & (1 << p) != 0 && !matches!(owner[p], NormalTx::HostOperation)
                        {
                            reads[p].other_send_started(attempt.body());
                        }
                        match owner[p] {
                            NormalTx::Setting => inventory.command_started(p),
                            NormalTx::HostOperation => reads[p].started(),
                            _ => {}
                        }
                    }
                }
                let Some(completion) = attempt.completion() else {
                    continue;
                };
                let result = completion.outcome;
                if !raw && matches!(result, Outcome::Ack | Outcome::NoAck) {
                    cache.observe(p, attempt.body(), time.millis, true);
                }
                #[cfg(feature = "485")]
                if !raw
                    && matches!(owner[p], NormalTx::StockHost)
                    && matches!(result, Outcome::Ack | Outcome::NoAck)
                {
                    out.stock_native(p, attempt.body(), time, errors);
                }
                traffic.transmitted(p, attempt.body(), result);
                if let Some(code) = LineError::from_outcome(result) {
                    errors.line(p, code, time.millis);
                }
                if !raw && trace_mask & (1 << p) != 0 {
                    out.trace(
                        trace::TX,
                        p,
                        time.millis,
                        [
                            attempt.body(),
                            &[owner[p].trace_origin(&reads[p]), outcome_byte(result)],
                        ],
                        errors,
                    );
                }
                if !raw
                    && result == Outcome::ArbitrationLost
                    && !matches!(owner[p], NormalTx::Setting)
                    && !(matches!(owner[p], NormalTx::HostOperation) && reads[p].single_attempt())
                {
                    attempt.yield_arbitration(completion.sampled_at);
                    continue;
                }
                sending[p] = None;
                if !raw {
                    if let Some(at) = completion.fault_at {
                        response[p].recover(&mut bus.rx[p], at);
                    }
                    inventory.line(p).sent(result);
                    match core::mem::replace(&mut owner[p], NormalTx::Idle) {
                        NormalTx::Setting => inventory.command_sent(p, result),
                        NormalTx::Probe(probe) => inventory.probe_sent(probe, time.millis),
                        NormalTx::CacheRead => cache.warm_finished(p, time.millis, Some(result)),
                        NormalTx::StatusProbe
                            if matches!(result, Outcome::Ack | Outcome::NoAck) =>
                        {
                            cache.status_probe_sent(p, time.millis)
                        }
                        NormalTx::HostOperation => reads[p].sent(result, time.millis),
                        NormalTx::Discovery(probe) => {
                            inventory.line(p).finished(probe, result, seconds)
                        }
                        _ => {}
                    }
                    continue;
                }
                if !raw_extensions {
                    continue;
                }
                let body = [
                    raw::TX_RESULT,
                    p as u8,
                    if result == Outcome::Ack {
                        raw::status::ACKNOWLEDGED
                    } else {
                        raw::status::ATTEMPTED
                    },
                    outcome_byte(result),
                ];
                out.raw_result(
                    p as u8,
                    if result == Outcome::Ack {
                        &body[..3]
                    } else {
                        &body
                    },
                );
            }
        }
        let after_lines = crate::board::panel::now();
        timing.end_lines(after_lines);
        panel.poll_at(after_lines);
        if !raw
            && !reboot
            && cache.routes_pending()
            && !sending.iter().flatten().any(Attempt::started)
            && !response.iter().any(LinkResponse::busy)
            && bus.rx.iter().all(|line| line.idle())
        {
            cache.reconcile_next();
        }
        if out.can_receive()
            && let Some(moved) = moves.pop_front()
        {
            out.enqueue(Kind::Control, tpck::TRPC, moved.report().payload());
        }
        if out.can_receive()
            && let Some(reply) = inventory.walk_next()
        {
            out.enqueue(Kind::Control, tpck::TRPC, reply.payload());
        }
        // Several TPCK frames can arrive back-to-back at the negotiated baud.
        // Empty the 16-byte UART FIFO, but return to the line timers after
        // dispatching one command even if more bytes are already available.
        out.flush_trace_gap(false);
        out.flush_raw_gap(false);
        if !reboot && !mode.transitioning() {
            baud.poll(
                now[0],
                &mut decoder,
                read(super::FIO0PIN) & super::gpio::RXD0 == 0,
                out.pending(),
                || {
                    !out.frame_started()
                        && uart.status(errors, time.millis) & (uart0::TEMT | uart0::RX_READY)
                            == uart0::TEMT
                },
            );
        }
        'receive: for _ in 0..uart0::FIFO_BYTES {
            if reboot
                || mode.transitioning()
                || baud.measuring()
                || (baud.can_transmit() && !out.can_dispatch())
            {
                break 'receive;
            }
            let byte = uart.try_receive(errors, time.millis);
            if byte != Ok(None) {
                baud.activity(now[0]);
            }
            match byte {
                Err(()) => {
                    baud.invalid();
                    decoder.reset();
                }
                Ok(Some(b)) => {
                    if let Some(packet) = decoder.push(b, |code| {
                        baud.invalid();
                        errors.host(code, time.millis);
                    }) {
                        baud.accepted();
                        #[cfg(feature = "485")]
                        if !raw {
                            use tpck::host485::{Input, PrivateAction, classify};
                            match classify(packet) {
                                Some(Input::Private(call)) => {
                                    match call.handle(|channel| panel.contact(channel)) {
                                        Some(PrivateAction::Reply(r)) => {
                                            out.enqueue(Kind::Control, tpck::TRPC, r.payload());
                                        }
                                        Some(PrivateAction::Indicator { system, on }) => {
                                            panel.indicator(system, on)
                                        }
                                        None => {}
                                    }
                                    break 'receive;
                                }
                                Some(Input::Native { selector, body })
                                    if stock_queue.submit(selector, body) =>
                                {
                                    break 'receive;
                                }
                                _ if packet.kind == tpck::TN4 => {
                                    out.enqueue(
                                        Kind::Control,
                                        tpck::TN4,
                                        &[tpck::host485::INVALID_RECORD],
                                    );
                                    break 'receive;
                                }
                                _ => {}
                            }
                        }
                        if packet.kind == tpck::TN4 {
                            if raw && let [capture::NATIVE, port, ..] = packet.data {
                                let p = usize::from(*port);
                                let body = raw::send_body(packet.data);
                                if !raw_extensions && *port == raw::ALL_PORTS {
                                    if !sending.iter().any(Option::is_some)
                                        && !response.iter().any(LinkResponse::busy)
                                    {
                                        // Stage the whole broadcast before any sender can start.
                                        for (p, slot) in sending.iter_mut().enumerate() {
                                            response_pin[p] = None;
                                            *slot = raw_attempt(p, body, errors, time.millis).ok();
                                            if slot.is_none() {
                                                sending.fill_with(|| None);
                                                break;
                                            }
                                        }
                                    }
                                } else if p >= PORT_COUNT || occupied[p] {
                                    if raw_extensions {
                                        let (kind, code) = if p >= PORT_COUNT {
                                            (Kind::Control, raw::port_error::INVALID_PORT)
                                        } else {
                                            (
                                                Kind::Overlap(*port),
                                                raw::port_error::SEND_IN_PROGRESS,
                                            )
                                        };
                                        out.enqueue(
                                            kind,
                                            tpck::TN4,
                                            &[raw::PORT_ERROR, *port, code],
                                        );
                                    }
                                } else if sending[p].is_none() {
                                    let attempt = if response[p].busy() {
                                        Err(raw::rejected::LINK_RESPONSE_ACTIVE)
                                    } else {
                                        response_pin[p] = None;
                                        raw_attempt(p, body, errors, time.millis)
                                    };
                                    occupied[p] = raw_extensions;
                                    match attempt {
                                        Ok(attempt) => sending[p] = Some(attempt),
                                        Err(reason) if raw_extensions => out.raw_result(
                                            *port,
                                            &[raw::TX_RESULT, *port, raw::status::REJECTED, reason],
                                        ),
                                        Err(_) => {}
                                    }
                                }
                            }
                        } else if let Some(call) = Call::parse(packet) {
                            if !raw
                                && matches!(
                                    call.method,
                                    method::SET_BRIDGE_MODE | method::ENTER_FIRMWARE_UPDATE
                                )
                                && call.service == service::UPDATE
                            {
                                for (p, attempt) in sending.iter_mut().enumerate() {
                                    if !response[p].busy()
                                        && matches!(
                                            owner[p],
                                            NormalTx::Probe(_)
                                                | NormalTx::Discovery(_)
                                                | NormalTx::CacheRead
                                                | NormalTx::StatusProbe
                                                | NormalTx::BlockVerify
                                        )
                                        && attempt.as_ref().is_some_and(|a| !a.started())
                                    {
                                        *attempt = None;
                                        if let NormalTx::Probe(probe) = owner[p] {
                                            inventory.defer_probe(probe, seconds);
                                        }
                                        owner[p] = NormalTx::Idle;
                                    }
                                }
                            }
                            let busy = !moves.is_empty()
                                || inventory.walking()
                                || inventory.has_mode_requests()
                                || read_mask != 0
                                || (0..PORT_COUNT).any(|p| {
                                    #[cfg(feature = "485")]
                                    if stock_queue.pending(p) {
                                        return true;
                                    }
                                    inventory.has_command(p) || inventory.has_broadcast(p)
                                })
                                || occupied.contains(&true)
                                || sending.iter().any(Option::is_some)
                                || response.iter().any(LinkResponse::busy);
                            let reply = match (call.method, call.service, call.body) {
                                (method::TRAFFIC_COUNTS, service::REQUEST, _) => {
                                    traffic.read(&call)
                                }
                                (method::LINK_TIMING, service::REQUEST, []) => {
                                    call.ok(&timing.service())
                                }
                                (method::LINK_TIMING, service::REQUEST, [p @ 0..=LAST_PORT]) => {
                                    call.ok(&timing.transmit(*p))
                                }
                                (method::LINK_TIMING, _, _) => {
                                    call.error(BridgeError::InvalidRequest)
                                }
                                (method::SET_BRIDGE_MODE, service::UPDATE, body) => {
                                    match mode.select(body, busy) {
                                        Err(error) => call.error(error),
                                        Ok(reset) => {
                                            if reset {
                                                cache.reset();
                                                trace_mask = 0;
                                                inventory.reset();
                                                last_service = None;
                                                panel.reset_sequence();
                                            }
                                            // A newly attached Raw host is passive until it opts in.
                                            ack_mask = 0;
                                            response_pin = core::array::from_fn(|_| None);
                                            call.ok(call.body)
                                        }
                                    }
                                }
                                (
                                    method::NORMAL_TRACE
                                    | method::NORMAL_IDENTITY
                                    | method::NORMAL_BLOCK_READ
                                    | method::NORMAL_BLOCK_EDIT
                                    | method::NORMAL_ANNOUNCE
                                    | method::NORMAL_STAGE_COMMAND
                                    | method::NORMAL_SERVICE_FRAME
                                    | method::NORMAL_DISCOVER
                                    | method::NORMAL_STATUS_READ
                                    | method::NORMAL_BLOCK_CACHE
                                    | method::NORMAL_STATUS_CACHE
                                    | method::NORMAL_PRESENCE,
                                    _,
                                    _,
                                ) if raw => call.error(BridgeError::WrongMode),
                                (method::NORMAL_BLOCK_CACHE, _, _) => cache.handle(&call),
                                (method::NORMAL_STATUS_CACHE, _, _) => {
                                    cache.status.handle(&call, seconds)
                                }
                                (method::NORMAL_PRESENCE, _, _) => cache.presence_request(&call),
                                (
                                    method::NORMAL_BLOCK_READ
                                    | method::NORMAL_STATUS_READ
                                    | method::NORMAL_DISCOVER,
                                    service::REQUEST,
                                    [p @ 0..=LAST_PORT, key @ ..],
                                )
                                | (
                                    method::NORMAL_BLOCK_EDIT
                                    | method::NORMAL_ANNOUNCE
                                    | method::NORMAL_STAGE_COMMAND
                                    | method::NORMAL_SERVICE_FRAME,
                                    service::UPDATE,
                                    [p @ 0..=LAST_PORT, key @ ..],
                                ) => match NormalOperation::parse(call.method, key, time.millis) {
                                    Err(e) => call.error(e),
                                    Ok(slot)
                                        if read_mask & (1 << *p) == 0
                                            && slot.heating_edit_target().is_none_or(
                                                |(subnet, node)| {
                                                    inventory.begin_native_mode_edit(
                                                        usize::from(*p),
                                                        subnet,
                                                        node,
                                                        seconds,
                                                    )
                                                },
                                            ) =>
                                    {
                                        if let Some(read) = reads.get_mut(usize::from(*p)) {
                                            *read = slot;
                                            read_mask |= 1 << *p;
                                            call.ok(call.body)
                                        } else {
                                            call.error(BridgeError::InvalidRequest)
                                        }
                                    }
                                    Ok(_) => call.error(BridgeError::Busy),
                                },
                                (
                                    method::NORMAL_BLOCK_READ
                                    | method::NORMAL_BLOCK_EDIT
                                    | method::NORMAL_ANNOUNCE
                                    | method::NORMAL_STAGE_COMMAND
                                    | method::NORMAL_SERVICE_FRAME
                                    | method::NORMAL_DISCOVER
                                    | method::NORMAL_STATUS_READ,
                                    _,
                                    _,
                                ) => call.error(BridgeError::InvalidRequest),
                                (
                                    method::NORMAL_IDENTITY,
                                    service::REQUEST,
                                    [p @ 0..=LAST_PORT, subnet, node @ 1..=31],
                                ) => {
                                    if inventory.line(usize::from(*p)).identify(*subnet, *node) {
                                        call.ok(call.body)
                                    } else {
                                        call.error(BridgeError::Busy)
                                    }
                                }
                                (
                                    method::NORMAL_TRACE,
                                    service::UPDATE,
                                    [mask @ 0..=ALL_PORTS_MASK],
                                ) => {
                                    trace_mask = *mask;
                                    call.ok(&[*mask])
                                }
                                (method::NORMAL_TRACE, service::REQUEST, []) => {
                                    call.ok(&diagnostics::trace_drops(
                                        trace_mask,
                                        core::array::from_fn(|p| {
                                            errors.count(p, LineError::TraceDrop)
                                        }),
                                    ))
                                }
                                (method::PORT_DROPS, service::REQUEST, [p @ 0..=LAST_PORT]) => call
                                    .ok(&diagnostics::port_drops(
                                        *p,
                                        [LineError::RawValidDrop, LineError::RawInvalidDrop]
                                            .map(|code| errors.count(usize::from(*p), code)),
                                    )),
                                (method::ERROR_REPORTING, service::REQUEST, []) => {
                                    call.ok(&[errors.mask()])
                                }
                                (method::ERROR_REPORTING, service::UPDATE, [mask])
                                    if mask & !ALL_SOURCES == 0 =>
                                {
                                    errors.set_mask(*mask);
                                    call.ok(&[*mask])
                                }
                                (method::ERROR_REPORTING, service::REQUEST, [source, code]) => {
                                    match errors.read(*source, *code) {
                                        Some(record) => call.ok(&record),
                                        None => call.error(BridgeError::InvalidRequest),
                                    }
                                }
                                (method::PANEL, service::REQUEST, []) => call.ok(&panel.report()),
                                (method::LED_TEST, service::UPDATE, []) => {
                                    panel.start_test();
                                    call.ok(&[])
                                }
                                (
                                    method::LINK_ACK_MASK,
                                    service::UPDATE,
                                    [mask @ 0..=ALL_PORTS_MASK],
                                ) if raw && !busy => {
                                    for (p, pin) in response_pin.iter_mut().enumerate() {
                                        if mask & (1 << p) == 0 {
                                            *pin = None;
                                        }
                                    }
                                    ack_mask = *mask;
                                    call.ok(&[*mask])
                                }
                                (method::LINK_ACK_MASK, service::UPDATE, [_]) if busy => {
                                    call.error(BridgeError::Busy)
                                }
                                (method::CAPTURE_COUNTERS, service::REQUEST, []) => {
                                    let counts = bus.rx.each_ref().map(|r| r.stats.edges);
                                    let stamps = INPUTS.map(CaptureInput::timestamp);
                                    call.ok(&diagnostics::capture(now, counts, stamps))
                                }
                                (
                                    method::SET_BRIDGE_MODE
                                    | method::PORT_DROPS
                                    | method::PANEL..=method::NORMAL_STATUS_READ,
                                    _,
                                    _,
                                ) => call.error(BridgeError::InvalidRequest),
                                _ => {
                                    if let Some(reply) = call.management(raw, busy) {
                                        reply
                                    } else if raw {
                                        call.error(BridgeError::WrongMode)
                                    } else {
                                        match inventory.handle(&call, seconds) {
                                            Answer::Reply(reply) => reply,
                                            Answer::Unhandled => call.unsupported(),
                                            Answer::Silent => {
                                                break 'receive;
                                            }
                                        }
                                    }
                                }
                            };
                            reboot = reply.after_drain == AfterDrain::EnterRom;
                            let kind = if reboot {
                                Kind::Reboot
                            } else if mode.transitioning() {
                                Kind::Mode
                            } else if matches!(
                                call.method,
                                method::NORMAL_TRACE
                                    | method::SET_BRIDGE_MODE
                                    | method::ERROR_REPORTING
                            ) {
                                Kind::Fence
                            } else {
                                Kind::Control
                            };
                            if matches!(kind, Kind::Fence | Kind::Mode | Kind::Reboot) {
                                out.boundary(kind, reply.payload());
                            } else {
                                out.enqueue(kind, tpck::TRPC, reply.payload());
                            }
                        }
                        break 'receive;
                    }
                }
                Ok(None) => break,
            }
        }
        let raw = mode.raw();
        if !raw
            && !reboot
            && out.can_report()
            && let Some(r) = cache.status.report()
            && !out.enqueue(Kind::Control, tpck::TRPC, r.payload())
        {
            cache.status.lost();
        }
        if !raw
            && !reboot
            && out.can_report()
            && let Some(reply) = cache.presence_report()
            && !out.enqueue(Kind::Control, tpck::TRPC, reply.payload())
        {
            cache.presence_lost();
        }
        if !raw && !reboot && cache.state.subscribed && cache.state.reset_notice && out.can_report()
        {
            cache.state.reset_notice =
                !out.enqueue(Kind::Control, tpck::TRPC, cache.reset_report().payload());
        }
        #[cfg(feature = "485")]
        if !raw
            && !reboot
            && out.can_report()
            && let Some(reply) = panel.stock_report()
        {
            out.enqueue(Kind::Control, tpck::TRPC, reply.payload());
        }
        if !raw
            && !reboot
            && out.can_receive()
            && let Some(reply) = inventory.next_mode_reply()
        {
            out.enqueue(Kind::Control, tpck::TRPC, reply.payload());
        }
        if !raw
            && !reboot
            && out.can_receive()
            && let Some(notice) = panel.take_notice()
        {
            out.enqueue(Kind::Control, tpck::TRPC, notice.report().payload());
        }
        if !raw
            && !reboot
            && out.can_report()
            && inventory.has_reports()
            && let Some(report) = inventory.next_report(seconds)
        {
            out.enqueue(Kind::Control, tpck::TRPC, report.payload());
        }
        if !reboot
            && (!raw || mode.extended())
            && out.can_diagnose()
            && let Some(body) = errors.next_report()
        {
            out.enqueue(
                Kind::Diagnostic,
                tpck::TRPC,
                Reply::report(method::ERROR_REPORTING, &body).payload(),
            );
        }
        let sent = if baud.can_transmit() || out.frame_started() {
            out.pump(&mut uart, errors, time.millis)
        } else {
            None
        };
        if sent.is_some() {
            baud.sent(now[0], out.pending());
        }
        match sent {
            Some(Kind::Result(p)) => {
                if let Some(slot) = occupied.get_mut(usize::from(p)) {
                    *slot = false;
                }
            }
            Some(Kind::Mode) => {
                let header = mode.acknowledged();
                out.set_header(header);
                decoder.set_header(header);
            }
            Some(Kind::Reboot) => {
                drop(response_pin);
                drop(bus);
                panel.stop();
                super::super::enter_isp();
            }
            _ => {}
        }
        yield_now().await;
    }
}
