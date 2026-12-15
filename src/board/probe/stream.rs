use super::super::baud::{Acquisition, Decoder};
use super::super::lpc2146::uart0;
use super::super::output::{Kind, Output};
use super::super::panel::Panel;
use super::super::transmit::Attempt;
use super::matches::{self, Channel, Line, LineState};
use super::{Capture, CaptureInput, INPUTS, TC, TIMERS, read};
use core::mem::MaybeUninit;
use tekmar_tn4_firmware::block_cache::{Cache, Layout, Routes, State, StatusCache, Store};
use tekmar_tn4_firmware::diagnostics::errors::{ALL_SOURCES, ErrorBook, HostError, LineError};
use tekmar_tn4_firmware::diagnostics::timing::LinkTiming;
use tekmar_tn4_firmware::tn4::{ALL_PORTS_MASK, LAST_PORT, PORT_COUNT};
use tekmar_tn4_firmware::tpck::{capture, raw, trace};
const MOVE_QUEUE_CAPACITY: usize = 128;
use embassy_futures::yield_now;
use tekmar_tn4_firmware::uptime::{Sample, Uptime};
use tekmar_tn4_firmware::{
    diagnostics,
    inventory::{AddressMove, Answer, BlockProbe, Broadcast, Inventory, LineProbe},
    normal_read::{NormalOperation, outcome_byte},
    tn4::{
        link::Inbox,
        tx::{Mode, Outcome, Request},
    },
    tpck,
    trpc::{AfterDrain, BridgeError, Call, Reply, method, service},
};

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

fn raw_attempt(
    p: usize,
    body: Option<&[u8]>,
    available: bool,
    errors: &mut ErrorBook,
    ms: u32,
) -> Result<Attempt, u8> {
    let req = body
        .and_then(|body| Request::new(p as u8, body))
        .ok_or(raw::rejected::INVALID_BODY)?;
    let input = INPUTS.get(p).ok_or(raw::rejected::INVALID_BODY)?;
    Attempt::new(
        &req,
        available,
        read(input.timer.base() + TC),
        Mode::Raw,
        errors,
        ms,
    )
    .ok_or(raw::rejected::PIN_UNAVAILABLE)
}

pub(crate) struct BootResources {
    receivers: &'static mut [MaybeUninit<Channel>; PORT_COUNT],
    cache: Cache<'static>,
    moves: &'static mut heapless::Deque<AddressMove, MOVE_QUEUE_CAPACITY>,
    errors: &'static mut ErrorBook,
    reads: &'static mut [NormalOperation; PORT_COUNT],
    received: &'static mut [Inbox; PORT_COUNT],
    out: &'static mut Output,
    sending: &'static mut [Option<Attempt>; PORT_COUNT],
}

impl BootResources {
    /// # Safety
    /// Only the reset entry may call this, once, after initializing all RAM banks.
    pub(crate) unsafe fn from_reset() -> Self {
        use crate::reset_resource;
        static mut DECODERS: [MaybeUninit<Channel>; PORT_COUNT] =
            [const { MaybeUninit::uninit() }; PORT_COUNT];
        static mut ROUTES: Routes = Routes::EMPTY;
        #[unsafe(link_section = ".low_bss")]
        static mut STATUS: StatusCache = StatusCache::new();
        #[unsafe(link_section = ".low_bss")]
        static mut LAYOUT: Layout = Layout::EMPTY;
        #[unsafe(link_section = ".low_bss")]
        static mut CACHE_STATE: State = State::EMPTY;
        #[cfg_attr(not(feature = "ram-trial"), unsafe(link_section = ".bss.inventory"))]
        static mut INVENTORY: Inventory = Inventory::new();
        static mut MOVES: heapless::Deque<AddressMove, MOVE_QUEUE_CAPACITY> =
            heapless::Deque::new();
        static mut ERRORS: ErrorBook = ErrorBook::EMPTY;
        static mut READS: [NormalOperation; PORT_COUNT] =
            [const { NormalOperation::EMPTY }; PORT_COUNT];
        static mut RECEIVED: [Inbox; PORT_COUNT] = [const { Inbox::EMPTY }; PORT_COUNT];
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
                        layout: reset_resource(&raw mut LAYOUT),
                        inventory: reset_resource(&raw mut INVENTORY),
                    },
                    routes: reset_resource(&raw mut ROUTES),
                    state: reset_resource(&raw mut CACHE_STATE),
                    status: reset_resource(&raw mut STATUS),
                },
                moves: reset_resource(&raw mut MOVES),
                errors: reset_resource(&raw mut ERRORS),
                reads: reset_resource(&raw mut READS),
                received: reset_resource(&raw mut RECEIVED),
                out: reset_resource(&raw mut OUTPUT),
                sending: reset_resource(&raw mut SENDERS).write([const { None }; PORT_COUNT]),
            }
        }
    }
}

fn receive_gap(cache: &mut Cache, port: usize, time: Sample) {
    cache.gap(port, time.millis);
    cache.store.inventory.line(port).map_gap(time.seconds);
}

pub(crate) async fn run(resources: BootResources) -> ! {
    let BootResources {
        receivers,
        mut cache,
        moves,
        errors,
        reads,
        received,
        out,
        sending,
    } = resources;
    let mut sending = sending.each_mut().map(Line::new);
    let mut panel = Panel::init();
    // An admitted host operation owns its bit through the terminal UART fence.
    let mut operation_mask = 0u8;
    let mut uart = super::super::UartRx::default();
    let mut stuck = [false; PORT_COUNT];
    cache
        .store
        .inventory
        .set_reporting(panel.reporting_at_boot(), 0);
    let bus = Capture::arm();
    let mut lines = matches::install(receivers, received, bus.initial, errors);
    bus.enable();
    let mut decoder = Decoder::default();
    #[cfg(feature = "485")]
    let mut stock_queue = tpck::host485::NativeQueue::EMPTY;
    let mut baud = Acquisition::new();
    let mut mode = tpck::mode::Selection::NORMAL;
    let mut trace_mask = 0u8;
    let mut reboot = false;
    let mut occupied = [false; PORT_COUNT];
    let mut owner = [NormalTx::Idle; PORT_COUNT];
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
        let maintenance = !raw && !reboot && last_service != Some(seconds);
        if maintenance {
            last_service = Some(seconds);
            cache.store.inventory.tick(seconds);
        }
        if operation_mask != 0 {
            for (port, read) in reads.iter_mut().enumerate() {
                if operation_mask & (1 << port) != 0
                    && !(matches!(owner[port], NormalTx::HostOperation) && sending[port].started())
                {
                    read.expire(time.millis);
                }
            }
        }
        for p in 0..PORT_COUNT {
            let Some(frame) = sending[p].collect(p, &mut lines[p]) else {
                continue;
            };
            if frame.overrun {
                receive_gap(&mut cache, p, time);
                errors.line(p, LineError::CaptureOverrun, time.millis);
            }
            if frame.observed {
                panel.observe(p);
            }
            if frame.drive_fault {
                receive_gap(&mut cache, p, time);
                errors.line(p, LineError::ResponseDrive, time.millis);
                cache.store.inventory.line(p).sent(Outcome::EchoMismatch);
            }
            if frame.gap {
                receive_gap(&mut cache, p, time);
                errors.line(p, LineError::EarlyStart, time.millis);
                if !raw && !reboot && !frame.local {
                    cache.store.inventory.line(p).start_backoff();
                }
            }
            let len = usize::from(frame.len);
            if len == 0 {
                continue;
            }
            let Some(body) = frame.bytes.get(..len) else {
                cache.store.inventory.traffic.invalid(p);
                receive_gap(&mut cache, p, time);
                errors.line(p, LineError::BadEnd, time.millis);
                continue;
            };
            let local_echo = frame.local;
            if frame.reason != 0 {
                if !local_echo {
                    cache.store.inventory.traffic.invalid(p);
                    receive_gap(&mut cache, p, time);
                }
                let code = match frame.reason {
                    capture::invalid::STUFFING => LineError::Stuffing,
                    capture::invalid::CRC => LineError::Crc,
                    capture::invalid::CRC_DELIMITER => LineError::CrcDelimiter,
                    _ => LineError::BadEnd,
                };
                errors.line(p, code, time.millis);
                let [lo, hi] = frame.bits.to_le_bytes();
                let parts: [&[u8]; 2] = [&[frame.reason, lo, hi], body];
                if raw && raw_extensions {
                    out.capture(Kind::Invalid(p as u8), true, parts, time.millis, errors);
                } else if !raw && !reboot && !local_echo {
                    if trace_mask & (1 << p) != 0 {
                        out.trace(capture::INVALID, p, time.millis, parts, errors);
                    }
                    if !frame.gap && !frame.drive_fault {
                        cache.store.inventory.line(p).frame_error();
                    }
                }
                continue;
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
                    let moved = cache.observe_inventory(p, body, seconds);
                    cache.observe(p, body, time.millis, false);
                    if operation_mask & (1 << p) != 0
                        && !reads[p].observe(p as u8, body, time.millis, |part| {
                            if !out.can_receive() {
                                return false;
                            }
                            out.enqueue(Kind::Control, tpck::TRPC, part.payload())
                        })
                    {
                        errors.line(p, LineError::NativeReadDrop, time.millis);
                    }
                    if let Some(moved) = moved {
                        if moves.is_full() {
                            moves.pop_front();
                            errors.host(HostError::AddressNoticeDrop, time.millis);
                        }
                        let _ = moves.push_back(moved);
                    }
                } else {
                    receive_gap(&mut cache, p, time);
                }
            }
            // Count after an address or identity change has retired the old owner.
            if !local_echo {
                cache.received(p, body);
            }
        }
        timing.end_receive(crate::board::panel::now());
        for p in 0..PORT_COUNT {
            if lines[p].stuck {
                if !stuck[p] {
                    receive_gap(&mut cache, p, time);
                    errors.line(p, LineError::StuckDominant, time.millis);
                }
                stuck[p] = true;
                if !raw {
                    cache.store.inventory.line(p).down();
                }
            } else {
                stuck[p] = false;
            }
            let counter = INPUTS[p].timer.base() + TC;
            let t = read(counter);
            let mut may_start = raw
                || cache.store.inventory.line(p).may_start(t, lines[p].idle)
                    && !lines[p].recovering;
            if !raw && !reboot {
                let foreground =
                    cache.store.inventory.has_command(p) || cache.store.inventory.has_broadcast(p);
                let read_active = operation_mask & (1 << p) != 0;
                #[cfg(feature = "485")]
                let stock_pending = stock_queue.pending(p);
                #[cfg(not(feature = "485"))]
                let stock_pending = false;
                let host_read = read_active && reads[p].queued();
                let discovery = cache.store.inventory.line(p).pending();
                let cache_idle = !foreground
                    && !read_active
                    && !stock_pending
                    && discovery.is_none()
                    && !cache.store.inventory.has_reads(p);
                cache.store.inventory.command_expire(p, seconds);
                let cancel = match owner[p] {
                    NormalTx::StatusProbe | NormalTx::BlockVerify => {
                        !cache_idle || !cache.status_probe_current(p)
                    }
                    NormalTx::CacheRead => !cache_idle || !cache.warm_current(p),
                    NormalTx::Probe(probe) => {
                        foreground
                            || read_active
                            || stock_pending
                            || !cache.store.inventory.probe_current(probe, seconds)
                    }
                    NormalTx::Idle => false,
                    #[cfg(feature = "485")]
                    NormalTx::StockHost => false,
                    NormalTx::Discovery(probe) => {
                        foreground || read_active || stock_pending || discovery != Some(probe)
                    }
                    NormalTx::HostOperation => foreground || !host_read,
                    NormalTx::Setting => !cache.store.inventory.command_frame_current(p),
                    NormalTx::Broadcast(tx) => {
                        cache.store.inventory.stale_broadcast(p, tx, seconds)
                    }
                };
                if cancel && sending[p].queued() {
                    if lines[p].busy {
                        // A link response has priority over this stale request.
                        may_start = false;
                    } else {
                        sending[p].set(None);
                        if let NormalTx::Probe(probe) = owner[p] {
                            cache.store.inventory.defer_probe(probe, seconds);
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
                    cache.store.inventory.end_native_edit(p, seconds);
                    operation_mask &= !(1 << p);
                }
                #[cfg(feature = "485")]
                if !foreground
                    && !host_read
                    && sending[p].empty()
                    && !lines[p].busy
                    && let Some(req) = stock_queue.take(p)
                {
                    sending[p].set(Attempt::new(
                        &req,
                        lines[p].available,
                        t,
                        Mode::Normal,
                        errors,
                        time.millis,
                    ));
                    if !sending[p].empty() {
                        owner[p] = NormalTx::StockHost;
                    } else {
                        out.enqueue(Kind::Control, tpck::TN4, &[tpck::host485::INVALID_RECORD]);
                    }
                }
                if (foreground
                    || host_read
                    || discovery.is_some()
                    || cache.store.inventory.has_reads(p))
                    && sending[p].empty()
                    && !lines[p].busy
                {
                    if let Some(req) = cache.store.inventory.command_frame(p) {
                        sending[p].set(Attempt::new(
                            &req,
                            lines[p].available,
                            t,
                            Mode::Normal,
                            errors,
                            time.millis,
                        ));
                        if !sending[p].empty() {
                            owner[p] = NormalTx::Setting;
                        } else {
                            cache.store.inventory.command_unavailable(p);
                        }
                    } else if out.can_receive()
                        && let Some(reply) = cache.store.inventory.command_reply(p)
                    {
                        out.enqueue(Kind::Control, tpck::TRPC, reply.payload());
                    } else if let Some((tx, attempt)) =
                        cache.store.inventory.claim_broadcast(p, seconds, |tx| {
                            let req = tx.frame(p as u8)?;
                            let attempt = Attempt::new(
                                &req,
                                lines[p].available,
                                t,
                                Mode::Normal,
                                errors,
                                time.millis,
                            )?;
                            Some((tx, attempt))
                        })
                    {
                        sending[p].set(Some(attempt));
                        owner[p] = NormalTx::Broadcast(tx);
                    } else if !foreground
                        && host_read
                        && let Some(req) = reads[p].frame(p as u8)
                    {
                        sending[p].set(Attempt::new(
                            &req,
                            lines[p].available,
                            t,
                            Mode::Normal,
                            errors,
                            time.millis,
                        ));
                        if !sending[p].empty() {
                            owner[p] = NormalTx::HostOperation;
                        } else {
                            reads[p].unavailable();
                        }
                    } else if !foreground
                        && !read_active
                        && let Some(probe) = discovery
                        && let Some(req) = probe.frame(p as u8)
                    {
                        sending[p].set(Attempt::new(
                            &req,
                            lines[p].available,
                            t,
                            Mode::Normal,
                            errors,
                            time.millis,
                        ));
                        if !sending[p].empty() {
                            owner[p] = NormalTx::Discovery(probe);
                        }
                    } else if !foreground
                        && !read_active
                        && let Some(probe) = cache.store.inventory.next_probe(p, time)
                        && let Some(req) = Request::new(p as u8, &probe.body())
                    {
                        sending[p].set(Attempt::new(
                            &req,
                            lines[p].available,
                            t,
                            Mode::Normal,
                            errors,
                            time.millis,
                        ));
                        if !sending[p].empty() {
                            owner[p] = NormalTx::Probe(probe);
                        }
                    }
                }
                if cache_idle
                    && sending[p].empty()
                    && !lines[p].busy
                    && may_start
                    && lines[p].idle
                    && !sending.iter().any(Line::started)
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
                        sending[p].set(Attempt::new(
                            &req,
                            lines[p].available,
                            t,
                            Mode::Normal,
                            errors,
                            time.millis,
                        ));
                        if !sending[p].empty() {
                            owner[p] = kind;
                        } else if matches!(kind, NormalTx::CacheRead) {
                            cache.warm_finished(p, time.millis, None);
                        } else if matches!(kind, NormalTx::StatusProbe) {
                            cache.status_probe_cancelled(p);
                        }
                    }
                }
            }
            // Pace background traffic without blocking other foreground sends.
            if matches!(
                owner[p],
                NormalTx::CacheRead
                    | NormalTx::StatusProbe
                    | NormalTx::BlockVerify
                    | NormalTx::Discovery(_)
                    | NormalTx::Probe(_)
            ) && sending[p].queued()
            {
                may_start &= !sending.iter().any(Line::started);
                if matches!(
                    owner[p],
                    NormalTx::CacheRead | NormalTx::StatusProbe | NormalTx::BlockVerify
                ) {
                    may_start &= cache.warm_quiet(p, time.millis);
                }
            }
            if !lines[p].busy
                && sending[p].queued()
                && sending[p].start(p, may_start, time.millis, |body| {
                    if operation_mask & (1 << p) != 0
                        && !matches!(owner[p], NormalTx::HostOperation)
                    {
                        reads[p].other_send_started(body);
                    }
                })
            {
                match owner[p] {
                    NormalTx::Setting => cache.store.inventory.command_started(p),
                    NormalTx::HostOperation => reads[p].started(),
                    _ => {}
                }
            }
            if let Some(attempt) = sending[p].attempt_mut() {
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
                cache.transmitted(p, attempt.body(), result);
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
                sending[p].set(None);
                if !raw {
                    cache.store.inventory.line(p).sent(result);
                    match core::mem::replace(&mut owner[p], NormalTx::Idle) {
                        NormalTx::Setting => cache.store.inventory.command_sent(p, result),
                        NormalTx::Probe(probe) => {
                            cache.store.inventory.probe_sent(probe, time.millis)
                        }
                        NormalTx::CacheRead => cache.warm_finished(p, time.millis, Some(result)),
                        NormalTx::StatusProbe
                            if matches!(result, Outcome::Ack | Outcome::NoAck) =>
                        {
                            cache.status_probe_sent(p, time.millis)
                        }
                        NormalTx::StatusProbe => cache.status_probe_cancelled(p),
                        NormalTx::BlockVerify
                            if matches!(result, Outcome::Ack | Outcome::NoAck) =>
                        {
                            cache.block_verify_sent(p, time.millis)
                        }
                        NormalTx::HostOperation => reads[p].sent(result, time.millis),
                        NormalTx::Discovery(probe) => cache
                            .store
                            .inventory
                            .line(p)
                            .finished(probe, result, seconds),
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
        if maintenance {
            // First consume every peer observation and line fault in this pass.
            cache.expire(time.millis);
        }
        panel.poll_at(after_lines);
        if !raw
            && !reboot
            && cache.routes_pending()
            && !sending.iter().any(Line::started)
            && !lines.iter().any(LineState::busy)
            && lines.iter().all(|line| line.idle)
        {
            cache.reconcile_next();
        }
        if out.can_receive()
            && let Some(moved) = moves.pop_front()
        {
            out.enqueue(Kind::Control, tpck::TRPC, moved.report().payload());
        }
        if out.can_receive()
            && let Some(reply) = cache.store.inventory.walk_next()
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
                                    if sending.iter().all(Line::empty)
                                        && !lines.iter().any(LineState::busy)
                                    {
                                        // Stage the whole broadcast before any sender can start.
                                        for (p, slot) in sending.iter_mut().enumerate() {
                                            slot.set(
                                                raw_attempt(
                                                    p,
                                                    body,
                                                    lines[p].available,
                                                    errors,
                                                    time.millis,
                                                )
                                                .ok(),
                                            );
                                            if slot.empty() {
                                                for line in &mut sending {
                                                    line.set(None);
                                                }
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
                                } else if sending[p].empty() {
                                    let attempt = if lines[p].busy {
                                        Err(raw::rejected::LINK_RESPONSE_ACTIVE)
                                    } else {
                                        raw_attempt(
                                            p,
                                            body,
                                            lines[p].available,
                                            errors,
                                            time.millis,
                                        )
                                    };
                                    occupied[p] = raw_extensions;
                                    match attempt {
                                        Ok(attempt) => sending[p].set(Some(attempt)),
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
                                && (call.method == method::SET_BRIDGE_MODE || call.requests_rom())
                                && call.service == service::UPDATE
                            {
                                for (p, line) in sending.iter_mut().enumerate() {
                                    if !lines[p].busy
                                        && matches!(
                                            owner[p],
                                            NormalTx::Probe(_)
                                                | NormalTx::Discovery(_)
                                                | NormalTx::CacheRead
                                                | NormalTx::StatusProbe
                                                | NormalTx::BlockVerify
                                        )
                                        && line.queued()
                                    {
                                        line.set(None);
                                        if let NormalTx::Probe(probe) = owner[p] {
                                            cache.store.inventory.defer_probe(probe, seconds);
                                        }
                                        if matches!(owner[p], NormalTx::StatusProbe) {
                                            cache.status_probe_cancelled(p);
                                        }
                                        owner[p] = NormalTx::Idle;
                                    }
                                }
                            }
                            let busy = !moves.is_empty()
                                || cache.store.inventory.walking()
                                || cache.store.inventory.has_mode_requests()
                                || operation_mask != 0
                                || (0..PORT_COUNT).any(|p| {
                                    #[cfg(feature = "485")]
                                    if stock_queue.pending(p) {
                                        return true;
                                    }
                                    cache.store.inventory.has_command(p)
                                        || cache.store.inventory.has_broadcast(p)
                                })
                                || occupied.contains(&true)
                                || sending.iter().any(|line| !line.empty())
                                || lines.iter().any(LineState::busy);
                            let reply = match (call.method, call.service, call.body) {
                                (method::TRAFFIC_COUNTS, service::REQUEST, _) => {
                                    cache.store.inventory.traffic.read(&call)
                                }
                                (method::LINK_TIMING, service::REQUEST, []) => {
                                    call.ok(&timing.service())
                                }
                                (method::LINK_TIMING, service::REQUEST, [p @ 0..=LAST_PORT]) => {
                                    call.ok(&matches::timing(*p).transmit(*p))
                                }
                                (method::LINK_TIMING, _, _) => {
                                    call.error(BridgeError::InvalidRequest)
                                }
                                (method::SET_BRIDGE_MODE, service::UPDATE, body) => {
                                    let selected = critical_section::with(|cs| {
                                        let reset = mode
                                            .select(body, busy || matches::transition_busy(cs))?;
                                        // A newly attached Raw host is passive until it opts in.
                                        matches::configure(cs, mode.raw(), 0);
                                        Ok(reset)
                                    });
                                    match selected {
                                        Err(error) => call.error(error),
                                        Ok(reset) => {
                                            if reset {
                                                cache.reset();
                                                trace_mask = 0;
                                                cache.store.inventory.reset();
                                                last_service = None;
                                                panel.reset_sequence();
                                            }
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
                                    | method::NORMAL_PRESENCE
                                    | method::NORMAL_SUBSCRIPTIONS
                                    | method::NORMAL_OPERATIONS,
                                    _,
                                    _,
                                ) if raw => call.error(BridgeError::WrongMode),
                                (method::NORMAL_SUBSCRIPTIONS, service::REQUEST, []) => {
                                    call.ok(&cache.subscriptions(trace_mask, errors.mask()))
                                }
                                (method::NORMAL_OPERATIONS, service::REQUEST, []) => {
                                    call.ok(&[operation_mask])
                                }
                                (
                                    method::NORMAL_SUBSCRIPTIONS | method::NORMAL_OPERATIONS,
                                    _,
                                    _,
                                ) => call.error(BridgeError::InvalidRequest),
                                (method::NORMAL_BLOCK_CACHE, _, _) => cache.handle(&call),
                                (method::NORMAL_STATUS_CACHE, _, _) => {
                                    cache.status_handle(&call, seconds)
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
                                        if operation_mask & (1 << *p) == 0
                                            && slot.heating_edit_target().is_none_or(
                                                |(subnet, node)| {
                                                    cache.store.inventory.begin_native_mode_edit(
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
                                            operation_mask |= 1 << *p;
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
                                    if cache
                                        .store
                                        .inventory
                                        .line(usize::from(*p))
                                        .identify(*subnet, *node)
                                    {
                                        call.ok(call.body)
                                    } else {
                                        call.error(BridgeError::Busy)
                                    }
                                }
                                (method::NORMAL_TRACE, service::UPDATE, [mask]) => {
                                    if let Some(next) = diagnostics::subscription_mask(
                                        trace_mask,
                                        *mask,
                                        ALL_PORTS_MASK,
                                    ) {
                                        trace_mask = next;
                                        call.ok(call.body)
                                    } else {
                                        call.error(BridgeError::InvalidRequest)
                                    }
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
                                (method::ERROR_REPORTING, service::UPDATE, [mask]) => {
                                    if let Some(next) = diagnostics::subscription_mask(
                                        errors.mask(),
                                        *mask,
                                        ALL_SOURCES,
                                    ) {
                                        errors.set_mask(next);
                                        call.ok(call.body)
                                    } else {
                                        call.error(BridgeError::InvalidRequest)
                                    }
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
                                ) if raw && !busy => critical_section::with(|cs| {
                                    if matches::transition_busy(cs) {
                                        call.error(BridgeError::Busy)
                                    } else {
                                        matches::configure(cs, true, *mask);
                                        call.ok(&[*mask])
                                    }
                                }),
                                (method::LINK_ACK_MASK, service::UPDATE, [_]) if busy => {
                                    call.error(BridgeError::Busy)
                                }
                                (method::CAPTURE_COUNTERS, service::REQUEST, []) => {
                                    let counts = matches::counts();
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
                                    let management = if call.requests_rom() {
                                        critical_section::with(|cs| {
                                            let reply = call.management(
                                                raw,
                                                busy || matches::transition_busy(cs),
                                            );
                                            if reply.as_ref().is_some_and(|r| {
                                                r.after_drain == AfterDrain::EnterRom
                                            }) {
                                                matches::configure(cs, true, 0);
                                            }
                                            reply
                                        })
                                    } else {
                                        call.management(raw, busy)
                                    };
                                    if let Some(reply) = management {
                                        reply
                                    } else if raw {
                                        call.error(BridgeError::WrongMode)
                                    } else {
                                        match cache.store.inventory.handle(&call, seconds) {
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
            && let Some(r) = cache.status_report()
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
        if !raw
            && !reboot
            && out.can_report()
            && let Some(reply) = cache.block_report()
            && !out.enqueue(Kind::Control, tpck::TRPC, reply.payload())
        {
            cache.block_lost();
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
            && let Some(reply) = cache.store.inventory.next_mode_reply()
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
            && cache.store.inventory.has_reports()
            && let Some(report) = cache.store.inventory.next_report(seconds)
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
                drop(bus);
                panel.stop();
                super::super::enter_isp();
            }
            _ => {}
        }
        yield_now().await;
    }
}
