//! Volatile Normal-mode block evidence. Only peer reports establish values.
use crate::tn4::{self, NODE_MASK, PORT_COUNT, block, message};
use crate::trpc::{BridgeError, Call, Reply, method, service};
mod changes;
mod presence;
mod pressure;
mod routes;
mod status;
mod storage;
mod warm;
use routes::Endpoint;
pub use routes::Routes;
pub use status::StatusCache;
pub use storage::{Layout, Store};

// The sparse ID space can never fill before even the smallest records exhaust SRAM.
pub const SLOTS: usize = (crate::device_pool::BYTES / storage::HEADER + 1).next_power_of_two();
pub const INLINE: usize = 8; // one byte for each support-mask bit
const MAX_DATA: usize = tn4::PAYLOAD_MASK as usize - 3; // block ID and mask
const HISTORY: usize = 8;
pub(crate) const MAX_ROW: usize = 3 + 2 + 8 + 5 + 1 + MAX_DATA;
const TRUSTED: u8 = 0x80;
const TOMBSTONE: u8 = 1; // occupied route codes start at 0x20
const STATS: u8 = 0;
const ROW: u8 = 1;
const AUDIT: u8 = 2;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Key {
    route: u8,
    subnet: u8,
    block: [u8; 2],
    instance: u8,
}

impl Key {
    pub const EMPTY: Self = Self {
        route: 0,
        subnet: 0,
        block: [0; 2],
        instance: 0,
    };
    fn endpoint(self) -> Endpoint {
        Endpoint {
            route: self.route,
            subnet: self.subnet,
        }
    }
    fn at(self, ep: Endpoint) -> Self {
        Self {
            route: ep.route,
            subnet: ep.subnet,
            ..self
        }
    }
    fn identity(ep: Endpoint) -> Self {
        Self {
            block: [block::DEVICE_INFO, 0],
            ..Self::EMPTY
        }
        .at(ep)
    }
    fn port(self) -> u8 {
        (self.route >> 5).saturating_sub(1)
    }
    fn node(self) -> u8 {
        self.route & NODE_MASK
    }
    fn address(self) -> [u8; 5] {
        let [lo, hi] = self.block;
        [self.port(), self.subnet, self.node(), lo, hi]
    }
    fn hash(self) -> usize {
        let mixed = u32::from(u16::from_le_bytes(self.block)).wrapping_mul(0x9e37_79b1)
            // A confirmed alias may be retagged without moving its hash slot.
            ^ u32::from(self.node()).wrapping_mul(0x85eb_ca77)
            ^ u32::from(self.subnet).wrapping_mul(0xc2b2_ae3d)
            ^ u32::from(self.instance).wrapping_mul(0x27d4_eb2d);
        (mixed >> 16) as usize % SLOTS
    }
}

fn selector_mask(block: u16) -> u8 {
    match block {
        0x38..=0x3b => 7, // schedule ID shares the byte with flags
        0x3c
        | 0x3d
        | 0x43..=0x49
        | 0x4d
        | 0x5a
        | 0x7a
        | 0x7b
        | 0x8b..=0x92
        | 0x98
        | 0xc5..=0xcf
        | 0xd1
        | 0xd2 => u8::MAX,
        _ => 0,
    }
}

#[derive(Clone, Copy, Default)]
struct Read {
    nodes: u32,
    at: u32,
    block: u16,
    subnet: u8,
    instance: u8,
}

#[derive(Clone, Copy, Default)]
struct Evidence {
    key: Key,
    time: u32,
    changed: u8,
    before: [u8; INLINE],
    after: [u8; INLINE],
}

pub struct State {
    presence: presence::Directory,
    walks: [warm::Walk; PORT_COUNT],
    reads: [Read; PORT_COUNT],
    history: [Evidence; HISTORY],
    next: usize,
    changes: changes::Changes,
    used: u16,
    route_cursor: u16,
    victim: u16,
    discoveries: u32,
    missed: u32,
    clean_ports: u8,
}

impl State {
    pub const EMPTY: Self = Self {
        presence: presence::Directory::EMPTY,
        walks: [warm::Walk::EMPTY; PORT_COUNT],
        reads: [Read {
            nodes: 0,
            at: 0,
            block: 0,
            subnet: 0,
            instance: 0,
        }; PORT_COUNT],
        history: [Evidence {
            key: Key::EMPTY,
            time: 0,
            changed: 0,
            before: [0; INLINE],
            after: [0; INLINE],
        }; HISTORY],
        next: 0,
        changes: changes::Changes::EMPTY,
        used: 0,
        route_cursor: 0,
        victim: 0,
        discoveries: 0,
        missed: 0,
        clean_ports: 0,
    };
}

pub struct Cache<'a> {
    pub store: Store<'a>,
    pub routes: &'a mut Routes,
    pub state: &'a mut State,
    pub status: &'a mut StatusCache,
}

impl Cache<'_> {
    pub fn subscriptions(&self, trace: u8, errors: u8) -> crate::trpc::subscriptions::Streams {
        crate::trpc::subscriptions::Streams::active(
            self.store.inventory.reporting,
            self.state.changes.subscribed,
            self.status.changes.subscribed,
            self.state.presence.subscribed,
            self.store.inventory.setbacks,
            trace,
            errors,
        )
    }
}

fn logical(mask: u8, data: &[u8], len: usize) -> [u8; INLINE] {
    let positional = matches!(
        block::report_layout(mask, len),
        Some(block::ReportLayout::Positional)
    );
    let mut slots = [0; INLINE];
    let mut packed = 0;
    for (i, out) in slots.iter_mut().enumerate() {
        if mask & (1 << i) != 0 {
            *out = data
                .get(if positional { i } else { packed })
                .copied()
                .unwrap_or(0);
            packed += 1;
        }
    }
    slots
}

fn identity_fields(mask: u8, data: &[u8]) -> Option<[u8; 6]> {
    let fields = *data.first_chunk::<6>()?;
    (mask & 0x3f == 0x3f && (fields[3] != 0 || fields[4] != 0)).then_some(fields)
}

fn logical_change(
    old_mask: u8,
    old: &[u8],
    mask: u8,
    data: &[u8],
) -> (u8, [u8; INLINE], [u8; INLINE]) {
    let before = logical(old_mask, old, old.len());
    let after = logical(mask, data, data.len());
    let mut changed = 0;
    for (j, (a, b)) in before.iter().zip(after).enumerate() {
        if *a != b {
            changed |= 1 << j;
        }
    }
    (changed & old_mask & mask, before, after)
}

impl Cache<'_> {
    fn retired(&mut self, count: u16) {
        if count != 0 {
            self.store.reclaim();
            self.state.used -= count;
            self.state.changes.invalidated();
        }
    }
    fn forget(&mut self, port: u8, address: Option<(u8, u8)>) {
        self.invalidate_line(port);
        self.forget_hints(port, address);
        self.retire_where(&|p, _, routes| {
            address.is_none_or(|a| a == (p.subnet, p.node())) && routes.includes_port(p, port)
        });
        // A confirmed alias can retire the currently selected identity on another line.
        for walk in &mut self.state.walks {
            walk.invalidate();
        }
        let mut removed = 0;
        let mut cursor = 0;
        while let Some(i) = self.store.next(cursor) {
            cursor = i + 1;
            let k = self.store.key(i);
            if k.route > TOMBSTONE
                && address.is_none_or(|a| a == (k.subnet, k.node()))
                && self.routes.includes_port(k.endpoint(), port)
            {
                self.store.retire(i);
                removed += 1;
            }
        }
        self.retired(removed);
        self.store.inventory.traffic.retire(|[via, subnet, node]| {
            address.is_none_or(|a| a == (subnet, node))
                && (via == port
                    || self
                        .routes
                        .includes_port(self.routes.resolve(Endpoint::at(via, subnet, node)), port))
        });
        self.state
            .presence
            .forget(self.store.pool_mut(), self.routes, port, address);
        self.routes.forget(port, address);
        if let Some(read) = self.state.reads.get_mut(usize::from(port)) {
            read.nodes = 0;
        }
    }

    pub fn reset(&mut self) {
        self.status.clear();
        self.store.pool_mut().clear_status();
        self.store.pool_mut().clear_peers();
        self.store.clear();
        self.routes.clear();
        self.state.presence.reset();
        self.store.inventory.traffic.detach();
        self.state.used = 0;
        self.state.route_cursor = 0;
        self.state.reads.fill(Read::default());
        self.state.walks.fill(warm::Walk::EMPTY);
        self.state.clean_ports = 0;
        self.state.changes.subscribe(false);
        self.state.changes.invalidated();
    }

    pub fn gap(&mut self, port: usize, ms: u32) {
        self.invalidate_line(port as u8);
        self.status_gap(port);
        self.state.presence.gap(self.routes, port, ms);
        let Some(read) = self.state.reads.get_mut(port) else {
            return;
        };
        read.nodes = 0;
        self.repair_line(port, ms);
        if self.state.clean_ports & (1 << port) == 0 {
            return;
        }
        self.state.clean_ports &= !(1 << port);
        let mut cursor = 0;
        while let Some(i) = self.store.next(cursor) {
            cursor = i + 1;
            let k = self.store.key(i);
            if k.route > TOMBSTONE && self.routes.includes_port(k.endpoint(), port as u8) {
                self.repair_row(i, ms);
            }
        }
    }

    fn entry(&self, key: Key) -> Option<usize> {
        let i = self.store.locate(key)?;
        (self.store.key(i) == key).then_some(i)
    }

    fn identity(&self, ep: Endpoint) -> Option<[u8; 6]> {
        let (mask, data, _) = self.store.value(self.entry(Key::identity(ep))?)?;
        identity_fields(mask, data)
    }

    // Keys on both ports share the same probe chain. Preserve observations seen
    // on only one path. Conflicting pre-merge values have no known arrival order.
    #[inline(never)]
    fn merge(&mut self, home: Endpoint, via: Endpoint) {
        if !self.routes.confirm(home, via) {
            return;
        }
        self.invalidate_probe(home);
        self.invalidate_probe(via);
        self.forget_hints(via.port(), Some((via.subnet, via.node())));
        self.state.presence.merge(self.store.pool_mut(), home, via);
        self.merge_status(home, via);
        let mut removed = 0;
        let mut cursor = 0;
        while let Some(i) = self.store.next(cursor) {
            cursor = i + 1;
            let k = self.store.key(i);
            if k.endpoint() != via {
                continue;
            }
            let target = k.at(home);
            if let Some(j) = self.entry(target) {
                if k.block != [block::DEVICE_INFO, 0]
                    && self.store.value(i).map(|(m, b, _)| (m, b))
                        != self.store.value(j).map(|(m, b, _)| (m, b))
                {
                    self.store.retire(j);
                    removed += 1;
                }
                self.store.retire(i);
                removed += 1;
            } else {
                self.store.retag(i, target.route);
            }
        }
        self.retired(removed);
        if let Some(i) = self.entry(Key::identity(home)) {
            self.schedule_identity(i, home);
        }
        if let Some(walk) = self.state.walks.get_mut(usize::from(via.port())) {
            walk.invalidate();
        }
        if removed == 0 {
            self.state.changes.invalidated();
        }
    }

    #[inline(never)]
    fn learn(&mut self, path: Endpoint, incoming: Option<[u8; 6]>) {
        let Some(home) = self.routes.home(path) else {
            return;
        };
        if home != path && self.routes.resolve(path) == home {
            return;
        }
        let Some(id) = incoming.or_else(|| self.identity(path)) else {
            return;
        };
        if home != path {
            if self.identity(home) == Some(id) {
                self.merge(home, path);
            }
        } else {
            for p in 0..PORT_COUNT as u8 {
                let via = home.on(p);
                if via != home
                    && self.routes.home(via) == Some(home)
                    && self.routes.resolve(via) != home
                    && self.identity(via) == Some(id)
                {
                    self.merge(home, via);
                }
            }
        }
    }

    pub fn routes_pending(&self) -> bool {
        self.state.route_cursor != 0
    }

    /// Revisit evidence already in RAM after a map changes, even if peers stay quiet.
    /// Examine a single stable slot between passes servicing the capture pins.
    pub fn reconcile_next(&mut self) {
        let Some(i) = self.state.route_cursor.checked_sub(1) else {
            return;
        };
        self.state.route_cursor = i;
        let key = self.store.key(usize::from(i));
        if key.route > TOMBSTONE
            && key == Key::identity(key.endpoint())
            && self
                .routes
                .home(key.endpoint())
                .is_some_and(|home| home != key.endpoint())
        {
            self.learn(key.endpoint(), None);
        }
    }

    pub fn expire(&mut self, ms: u32) {
        self.check_presence(ms);
        for r in &mut self.state.reads {
            if ms.wrapping_sub(r.at) >= crate::normal_read::WINDOW_MS {
                r.nodes = 0;
            }
        }
    }

    /// Record a completed local request/update, or a validated peer frame. No I/O.
    #[inline(never)]
    pub fn observe(&mut self, port: usize, frame: &[u8], ms: u32, local: bool) -> Option<usize> {
        if port >= PORT_COUNT {
            return None;
        }
        let (bytes, data) = frame.split_first_chunk::<4>()?;
        let header = u32::from_be_bytes(*bytes);
        if data.len() != (header as usize & usize::from(tn4::PAYLOAD_MASK)) {
            return None;
        }
        let subnet = (header >> tn4::SUBNET_SHIFT) as u8;
        let node = (header >> tn4::NODE_SHIFT) as u8 & NODE_MASK;
        let method = (header >> tn4::MESSAGE_SHIFT) & tn4::MESSAGE_MASK;
        let path = Endpoint::at(port as u8, subnet, node);
        if !local && method == message::NETWORK_INIT_REQUEST && data.is_empty() {
            self.network_init(self.routes.resolve(path), ms);
        }
        if !local {
            let walk = self.state.walks.get_mut(port)?;
            walk.peer_at = ms;
            walk.heard_peer = true;
            if subnet == 0 && node != 0 {
                walk.seen_zero();
            } else if node != 0
                && method == message::BLOCK_REPORT
                && self.routes.direct(port).is_none()
            {
                walk.fallback(subnet);
            }
        }
        if !local
            && !matches!(
                method,
                message::MASTER_PRESENT | message::TAKING_ADDRESS | message::BLOCK_REPORT
            )
            && self.heard(path, false)
        {
            self.observe_status(
                self.routes.resolve(path),
                method,
                data,
                self.state.presence.seconds(),
            );
        }
        let read = self.state.reads.get_mut(port)?;
        match (method, data) {
            (message::BLOCK_REQUEST, [lo, hi, dest, a, b, c, d, arg @ ..]) => {
                read.nodes = 0;
                let block = u16::from_le_bytes([*lo, *hi]);
                let mask = selector_mask(block);
                let value = match arg {
                    [] if mask == 0 => 0,
                    [x, 0, 0, 0] => *x,
                    [x] if mask == 0 || matches!(block, 0x8b..=0x92 | 0x98) => *x,
                    [x, 0] if matches!(block, 0x43 | 0x44) => *x,
                    _ => return None,
                };
                if value & !mask == 0 {
                    *read = Read {
                        nodes: u32::from_le_bytes([*a, *b, *c, *d]),
                        at: ms,
                        block,
                        subnet: *dest,
                        instance: value,
                    };
                }
            }
            (message::BLOCK_UPDATE, _) => {
                if let Some(update) = block::Update::parse(data) {
                    let mut cursor = 0;
                    while let Some(i) = self.store.next(cursor) {
                        cursor = i + 1;
                        let k = self.store.key(i);
                        if k.route > TOMBSTONE
                            && k.node() == update.node & NODE_MASK
                            && k.subnet == update.subnet
                            && k.block == update.block
                            && self.routes.includes_port(k.endpoint(), port as u8)
                        {
                            self.repair_row(i, ms);
                        }
                    }
                }
            }
            (message::TAKING_ADDRESS, [old_subnet, old_node, ..]) if !local => {
                self.forget(port as u8, Some((*old_subnet, *old_node & NODE_MASK)));
                self.forget(port as u8, Some((subnet, node)));
                self.heard(path, false);
            }
            (message::MASTER_PRESENT, _) if !local => {
                let first = self.routes.direct(port).is_none();
                let old_loops = self.routes.loops(port).copied();
                let changed = self.routes.master(port, subnet, data);
                if changed {
                    self.forget(port as u8, None);
                }
                if let Some(loops) = self.routes.loops(port)
                    && (first || changed || Some(loops) != old_loops.as_ref())
                {
                    let walk = self.state.walks.get_mut(port)?;
                    walk.discover(subnet);
                    walk.survey_loops(subnet, loops);
                    if self.state.used != 0 {
                        self.state.route_cursor = SLOTS as u16;
                    }
                }
                while let Some(home) = self.routes.invalid_home() {
                    self.forget(home.port(), Some((home.subnet, home.node())));
                }
                if !self.heard(path, false) {
                    return None;
                }
                // A changed map invalidates old routes, not the new map itself.
                self.observe_status(
                    self.routes.resolve(path),
                    method,
                    data,
                    self.state.presence.seconds(),
                );
            }
            (message::BLOCK_REPORT, [lo, hi, mask, body @ ..]) if !local => {
                let block = u16::from_le_bytes([*lo, *hi]);
                let select = selector_mask(block);
                if block::report_layout(*mask, body.len()).is_none() || select != 0 && mask & 1 == 0
                {
                    // The source and block are intact; only these instances are suspect.
                    let target = self.routes.resolve(path);
                    let mut cursor = 0;
                    while let Some(i) = self.store.next(cursor) {
                        cursor = i + 1;
                        let k = self.store.key(i);
                        if k.endpoint() == target && k.block == [*lo, *hi] {
                            self.repair_row(i, ms);
                        }
                    }
                    self.state.missed = self.state.missed.saturating_add(1);
                    self.heard(path, false);
                    return None;
                }
                let key = Key {
                    route: ((port as u8 + 1) << 5) | node,
                    subnet,
                    block: [*lo, *hi],
                    instance: body.first().copied().unwrap_or(0) & select,
                };
                let bit = node.checked_sub(1).map_or(0, |n| 1u32 << n);
                let asked = read.nodes & bit != 0
                    && read.block == block
                    && read.subnet == subnet
                    && read.instance == key.instance
                    && ms.wrapping_sub(read.at) < crate::normal_read::WINDOW_MS;
                if asked {
                    read.nodes &= !bit;
                }
                let path = key.endpoint();
                let id = block == u16::from(block::DEVICE_INFO);
                if id {
                    let old = Key::identity(self.routes.resolve(path));
                    if let Some((old_mask, before, _)) =
                        self.entry(old).and_then(|i| self.store.value(i))
                        && logical_change(old_mask, before, *mask, body).0 != 0
                    {
                        self.forget(path.port(), Some((subnet, node)));
                    }
                    self.learn(path, identity_fields(*mask, body));
                } else if self.routes.resolve(path) == path
                    && self.routes.home(path).is_some_and(|h| h != path)
                {
                    self.learn(path, None);
                }
                // A gap on either confirmed path makes the shared baseline suspect.
                let canonical = self.routes.resolve(path);
                let valid_id =
                    id && mask & 0x1f == 0x1f && body.get(3..5).is_some_and(|j| j != [0, 0]);
                if valid_id && node != 0 {
                    self.state.walks.get_mut(port)?.identity_reply(subnet);
                }
                if !self.heard(path, valid_id) {
                    self.state.missed = self.state.missed.saturating_add(1);
                    return None;
                }
                self.state.clean_ports |= self.routes.ports(canonical);
                let key = key.at(canonical);
                let new_instances = self.newly_available(key, *mask, body);
                let saved = self.save(key, *mask, body, asked, ms, path);
                if valid_id
                    && node != 0
                    && let Some(i) = saved
                {
                    self.schedule_identity(i, canonical);
                } else if saved.is_some()
                    && new_instances
                    && let Some(i) = self.entry(Key::identity(canonical))
                {
                    self.schedule_identity(i, canonical);
                }
                if (!id || valid_id)
                    && let Some(walk) = self.state.walks.get_mut(usize::from(canonical.port()))
                {
                    walk.observed(key, ms);
                }
                return saved;
            }
            (message::TAKING_ADDRESS | message::BLOCK_REPORT, _) if !local => {
                // An unusable application payload does not invalidate its link source.
                self.heard(path, false);
            }
            _ => {}
        }
        None
    }

    #[inline(never)]
    fn save(
        &mut self,
        key: Key,
        mask: u8,
        data: &[u8],
        asked: bool,
        ms: u32,
        source: Endpoint,
    ) -> Option<usize> {
        let Some(i) = self.store.locate(key) else {
            self.state.presence.need_space();
            self.state.missed = self.state.missed.saturating_add(1);
            self.repair_missing(key, ms);
            return None;
        };
        let exists = self.store.key(i) == key;
        let mut evidence = None;
        if exists {
            let (old_mask, old_data, trusted) = self.store.value(i)?;
            if old_mask == mask && old_data == data {
                self.store.trust(i, true);
                return None;
            }
            let readdress = matches!(key.block, [0xc0 | 0xc1 | 0xd0, 0])
                && (old_mask & 1, old_data.first()) != (mask & 1, data.first());
            if trusted && asked && mask == old_mask {
                let (changed, before, after) = logical_change(old_mask, old_data, mask, data);
                if changed != 0 {
                    evidence = Some(Evidence {
                        key: key.at(source),
                        time: ms,
                        changed,
                        before,
                        after,
                    });
                }
            }
            if readdress {
                self.readdress_snowmelt(key.endpoint());
            }
        }
        let growth = if exists {
            data.len().saturating_sub(self.store.value_len(i))
        } else {
            storage::HEADER + data.len()
        };
        if self
            .reserve(growth, Some(i), Some(key.endpoint()))
            .is_none()
            || self.store.put(i, key, mask, data).is_none()
        {
            self.state.presence.need_space();
            if exists {
                self.store.retire(i);
                self.retired(1);
            }
            self.state.missed = self.state.missed.saturating_add(1);
            self.repair_missing(key, ms);
            return None;
        }
        if !exists {
            self.state.used += 1;
        }
        self.invalidate_probe(key.endpoint());
        self.state.changes.changed(i, false);
        if let Some(e) = evidence {
            *self.state.history.get_mut(self.state.next)? = e;
            self.state.next = (self.state.next + 1) % HISTORY;
            self.state.discoveries = self.state.discoveries.saturating_add(1);
        }
        Some(i)
    }

    #[inline(never)]
    fn row(&self, mut reply: Reply, i: usize, generation: u32) -> Reply {
        let k = self.store.key(i);
        if k.route > TOMBSTONE
            && let Some((mask, body, _)) = self.store.value(i)
        {
            reply.append(&(i as u16).to_le_bytes());
            reply.append(&generation.to_le_bytes());
            reply.append(&k.address());
            reply.append(&[mask]);
            reply.append(body);
        }
        reply
    }

    #[cfg(test)]
    fn notify(&self, i: usize) -> Reply {
        self.row(
            Reply::report(method::NORMAL_BLOCK_CACHE, &[ROW]),
            i,
            self.state.changes.generation,
        )
    }
    pub fn block_report(&mut self) -> Option<Reply> {
        let (reply, row) = self.state.changes.next(method::NORMAL_BLOCK_CACHE)?;
        Some(match row {
            Some((i, generation)) => self.row(reply, i, generation),
            None => reply,
        })
    }
    pub fn block_lost(&mut self) {
        self.state.changes.lost();
    }
    #[inline(never)]
    pub fn handle(&mut self, call: &Call<'_>) -> Reply {
        match (call.service, call.body) {
            (service::REQUEST, []) => {
                let mut r = call.ok(&[STATS]);
                for n in [SLOTS as u16, self.state.used] {
                    r.append(&n.to_le_bytes());
                }
                for n in [
                    self.state.changes.generation,
                    self.state.missed,
                    self.state.discoveries,
                ] {
                    r.append(&n.to_le_bytes());
                }
                r.append(&[HISTORY as u8]);
                r.append(&(self.store.pool().capacity() as u16).to_le_bytes());
                r.append(&self.store.payload_used().to_le_bytes());
                r.append(&[
                    self.routes.groups(),
                    u8::from(self.state.changes.subscribed),
                ]);
                r
            }
            (service::REQUEST, [ROW, a, b]) => {
                let start = usize::from(u16::from_le_bytes([*a, *b]));
                let i = self.store.next(start).unwrap_or(SLOTS);
                self.row(call.ok(call.body), i, self.state.changes.generation)
            }
            (service::REQUEST, [AUDIT, age]) if usize::from(*age) < HISTORY => {
                let mut r = call.ok(call.body);
                if u32::from(*age) < self.state.discoveries
                    && let Some(e) = self
                        .state
                        .history
                        .get((self.state.next + HISTORY - 1 - usize::from(*age)) % HISTORY)
                {
                    r.append(&(self.state.discoveries - u32::from(*age)).to_le_bytes());
                    r.append(&e.time.to_le_bytes());
                    r.append(&e.key.address());
                    r.append(&[e.key.instance, e.changed]);
                    r.append(&e.before);
                    r.append(&e.after);
                }
                r
            }
            (service::UPDATE, [on @ 0..=1]) => {
                self.state.changes.subscribe(*on != 0);
                call.ok(call.body)
            }
            _ => call.error(BridgeError::InvalidRequest),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use heapless::Vec;

    fn id(number: u32, j: u16) -> [u8; 9] {
        let [a, b, c, _] = number.to_le_bytes();
        let [x, y] = j.to_le_bytes();
        [0, 0, 0x3f, a, b, c, x, y, 1]
    }

    fn frame(method: u32, node: u8, payload: &[u8]) -> Vec<u8, { tn4::MAX_BYTES }> {
        let header = (method << tn4::MESSAGE_SHIFT)
            | (1 << tn4::SUBNET_SHIFT)
            | (u32::from(node) << tn4::NODE_SHIFT)
            | payload.len() as u32;
        let mut v = Vec::from_slice(&header.to_be_bytes()).unwrap();
        v.extend_from_slice(payload).unwrap();
        v
    }
    const READ: &[u8] = &[0x14, 0, 1, 2, 0, 0, 0];
    fn check(f: impl FnOnce(&mut Cache)) {
        let mut state = State::EMPTY;
        let mut layout = Layout::EMPTY;
        let mut routes = Routes::EMPTY;
        let mut inventory = crate::inventory::Inventory::new();
        f(&mut Cache {
            store: Store {
                layout: &mut layout,
                inventory: &mut inventory,
            },
            routes: &mut routes,
            state: &mut state,
            status: &mut StatusCache::new(),
        });
    }
    #[test]
    fn only_a_matching_read_finding_a_supported_change_is_evidence() {
        check(|c| {
            let r = |b: &[u8]| frame(message::BLOCK_REPORT, 2, b);
            let read = frame(message::BLOCK_REQUEST, 0, READ);
            let original = r(&[0x14, 0, 2, 0xfe, 0]);
            c.observe(0, &read, 5, true);
            c.observe(0, &original, 20, false).unwrap(); // first read: baseline
            c.observe(0, &read, 100, true);
            c.observe(0, &r(&[0x14, 0, 2, 0]), 200, false).unwrap(); // compact, same units
            assert_eq!(c.state.discoveries, 0);
            c.observe(0, &read, 300, false); // another observer's read on the same line
            let slot = c.observe(0, &r(&[0x14, 0, 2, 1]), 400, false).unwrap();
            assert_eq!(c.state.discoveries, 1);
            let e = c.state.history[0];
            assert_eq!((e.changed, e.before[1], e.after[1], e.time), (2, 0, 1, 400));
            let record = c.handle(&Call {
                method: method::NORMAL_BLOCK_CACHE,
                service: service::REQUEST,
                body: &[AUDIT, 0],
            });
            assert_eq!(&record.payload()[5..7], &[AUDIT, 0]);
            let bytes = &record.payload()[7..];
            assert_eq!(&bytes[..4], &[1, 0, 0, 0]);
            assert_eq!(&bytes[4..15], &[0x90, 1, 0, 0, 0, 1, 2, 0x14, 0, 0, 2]);
            assert_eq!(
                (&bytes[15..23], &bytes[23..31]),
                (&[0; 8][..], &[0, 1, 0, 0, 0, 0, 0, 0][..])
            );
            assert_eq!(&c.notify(slot).payload()[12..], &[0, 1, 2, 0x14, 0, 2, 1]);
            c.observe(0, &original, 450, false); // pending read was consumed
            c.observe(1, &read, 500, true);
            c.observe(0, &r(&[0x14, 0, 2, 1]), 600, false);
            assert_eq!(c.state.discoveries, 1);
            c.observe(0, &read, 700, true);
            c.expire(11000);
            c.observe(0, &original, 12000, false);
            assert_eq!(c.state.discoveries, 1);
        });
    }
    #[test]
    fn indexed_instances_and_unknown_extended_blocks_round_trip_without_aliasing() {
        check(|c| {
            let mut data = [0xa5; 63];
            data[..3].copy_from_slice(&[0xfe, 0xcd, 0xff]);
            let i = c
                .observe(2, &frame(message::BLOCK_REPORT, 6, &data), 0, false)
                .unwrap();
            assert_eq!(&c.notify(i).payload()[15..], &data);
            let reply = c.handle(&Call {
                method: method::NORMAL_BLOCK_CACHE,
                service: service::REQUEST,
                body: &[ROW, 0, 0],
            });
            assert_eq!(&reply.payload()[5..8], &[ROW, 0, 0]);
            assert_eq!(&reply.payload()[17..], &data);
            for (stamp, idx) in [0x81, 0, 0x81].into_iter().enumerate() {
                c.observe(
                    2,
                    &frame(message::BLOCK_REPORT, 6, &[0x44, 0, 7, idx, stamp as u8, 0]),
                    0,
                    false,
                );
            }
            c.observe(
                2,
                &frame(message::BLOCK_REPORT, 6, &[0x44, 0, 2, 5]),
                2,
                false,
            );
            assert_eq!(
                (c.state.used, c.state.missed, c.state.discoveries),
                (3, 1, 0)
            );
            c.reset();
            assert_eq!(c.state.used, 0);
        });
    }
    #[test]
    fn writes_loss_and_address_moves_do_not_become_silent_edits() {
        check(|c| {
            let read = frame(message::BLOCK_REQUEST, 0, READ);
            let before = frame(message::BLOCK_REPORT, 2, &[0x14, 0, 2, 0]);
            let after = frame(message::BLOCK_REPORT, 2, &[0x14, 0, 2, 1]);
            c.observe(0, &before, 0, false);
            c.observe(
                0,
                &frame(message::BLOCK_UPDATE, 0, &[1, 2, 0x14, 0, 1]),
                1,
                true,
            );
            c.observe(0, &read, 2, true);
            c.observe(0, &after, 3, false);
            c.gap(0, 3);
            c.observe(0, &read, 4, true);
            c.observe(0, &before, 5, false);
            c.observe(0, &frame(message::TAKING_ADDRESS, 3, &[1, 2]), 6, false);
            assert_eq!((c.state.used, c.state.discoveries), (0, 0));
            c.observe(0, &after, 7, true);
            assert_eq!(c.state.used, 0);
        });
    }
    #[test]
    fn full_table_admits_new_keys_and_reuses_retired_slots() {
        check(|c| {
            let put = |c: &mut Cache, id: u16, node| {
                let [a, b] = id.to_le_bytes();
                c.observe(
                    0,
                    &frame(message::BLOCK_REPORT, node, &[a, b, 1, 42]),
                    0,
                    false,
                )
            };
            assert!(c.heard(Endpoint::at(0, 1, 1), true));
            assert!(c.heard(Endpoint::at(0, 1, 2), true));
            let limit = c.store.pool().free() / (storage::HEADER + 1);
            for n in 0..limit {
                assert!(put(c, 0x100 + n as u16, 1).is_some());
            }
            c.state.changes.subscribe(true);
            c.state.changes.generation = u32::MAX;
            let slot = put(c, 0xf100, 2).unwrap();
            assert_eq!((usize::from(c.state.used), c.state.missed), (limit, 0));
            assert!(!c.state.changes.resync);
            let tombstone = c.block_report().unwrap();
            assert_eq!(tombstone.payload()[5], 4);
            assert_eq!(&tombstone.payload()[8..], &[0; 4]);
            let change = c.block_report().unwrap();
            let [lo, hi] = (slot as u16).to_le_bytes();
            assert_eq!(&change.payload()[5..12], &[1, lo, hi, 1, 0, 0, 0]);
            assert!(c.block_report().is_none());
            assert_eq!(&c.notify(slot).payload()[15..], &[0, 0xf1, 1, 42]);
            c.forget(0, Some((1, 1)));
            assert!(c.state.changes.resync);
            assert!(put(c, 0xf100, 2).is_none());
            assert_eq!(c.state.used, 1);
            assert!(put(c, 0x100, 1).is_some());
        });
    }

    mod packed;
    mod presence;
    mod pressure;
    mod status;
    mod warmup;
}
