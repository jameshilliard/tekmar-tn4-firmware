//! Evidence for a secondary receive path, never an instruction to transmit on it.
use crate::tn4::{NODE_MASK, PORT_COUNT, message::MASTER_LOOP_SLOTS as LOOP_SLOTS};

pub(super) const ALIAS_GROUPS: usize = 48;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub(super) route: u8,
    pub(super) subnet: u8,
}

impl Endpoint {
    pub(super) fn at(port: u8, subnet: u8, node: u8) -> Self {
        Self {
            route: ((port + 1) << 5) | node,
            subnet,
        }
    }
    pub(super) fn port(self) -> u8 {
        (self.route >> 5).saturating_sub(1)
    }
    pub(super) fn node(self) -> u8 {
        self.route & NODE_MASK
    }
    pub(super) fn on(self, port: u8) -> Self {
        Self::at(port, self.subnet, self.node())
    }
}

#[derive(Clone, Copy, Default)]
struct Master {
    source: Option<u8>,
    loops: [u8; LOOP_SLOTS],
}

#[derive(Clone, Copy)]
struct Alias {
    home: Endpoint,
    ports: u8,
}

impl Alias {
    fn includes(self, path: Endpoint) -> bool {
        self.home.subnet == path.subnet
            && self.home.node() == path.node()
            && self.ports & (1 << path.port()) != 0
    }
}

pub struct Routes {
    masters: [Master; PORT_COUNT],
    aliases: heapless::Vec<Alias, ALIAS_GROUPS>,
}

impl Routes {
    pub(super) fn direct(&self, port: usize) -> Option<u8> {
        self.masters.get(port)?.source
    }

    pub(super) fn loops(&self, port: usize) -> Option<&[u8; LOOP_SLOTS]> {
        Some(&self.masters.get(port)?.loops)
    }

    pub(super) fn loop_mask(&self, path: Endpoint) -> u8 {
        let bit = |subnet: u8| (subnet & 7).checked_sub(1).map_or(0, |n| 1u8 << n);
        let mut mask = bit(path.subnet);
        if let Some(m) = self.masters.get(usize::from(path.port()))
            && m.source == Some(path.subnet)
        {
            for &subnet in &m.loops {
                mask |= bit(subnet);
            }
        }
        mask
    }

    pub(super) fn groups(&self) -> u8 {
        self.aliases.len() as u8
    }
    pub const EMPTY: Self = Self {
        masters: [Master {
            source: None,
            loops: [0; LOOP_SLOTS],
        }; PORT_COUNT],
        aliases: heapless::Vec::new(),
    };

    /// Header-only presence does not erase the last advertised loop list.
    pub(super) fn master(&mut self, port: usize, subnet: u8, data: &[u8]) -> bool {
        let Some(m) = self.masters.get_mut(port) else {
            return false;
        };
        let changed = m.source.is_some_and(|old| old != subnet);
        if changed {
            m.loops.fill(0);
        }
        m.source = Some(subnet);
        if data.is_empty() || data.len() > LOOP_SLOTS {
            return changed;
        }
        let mut loops = [0; LOOP_SLOTS];
        if let Some(dest) = loops.get_mut(..data.len()) {
            dest.copy_from_slice(data);
        }
        let remapped = m.loops != [0; LOOP_SLOTS] && m.loops != loops;
        m.loops = loops;
        changed || remapped
    }

    /// Require a unique directly attached subnet and matching loop maps on two
    /// distinct lines. Equal addresses or equal product numbers alone prove nothing.
    pub(super) fn home(&self, path: Endpoint) -> Option<Endpoint> {
        if path.node() == 0 || path.subnet == 0 {
            return None;
        }
        let via = self.masters.get(usize::from(path.port()))?;
        let via_source = via.source?;
        if via_source == 0 || !via.loops.contains(&via_source) || !via.loops.contains(&path.subnet)
        {
            return None;
        }
        let mut direct = self
            .masters
            .iter()
            .enumerate()
            .filter(|(_, m)| m.source == Some(path.subnet));
        let (port, local) = direct.next()?;
        (direct.next().is_none() && local.loops == via.loops).then(|| path.on(port as u8))
    }

    pub(super) fn resolve(&self, path: Endpoint) -> Endpoint {
        self.aliases
            .iter()
            .find(|a| a.includes(path))
            .map_or(path, |a| a.home)
    }
    #[inline(never)]
    pub(super) fn includes_port(&self, home: Endpoint, port: u8) -> bool {
        self.ports(home) & (1 << port) != 0
    }
    pub(super) fn ports(&self, home: Endpoint) -> u8 {
        self.aliases
            .iter()
            .find(|a| a.home == home)
            .map_or(1 << home.port(), |a| a.ports)
    }
    pub(super) fn confirm(&mut self, home: Endpoint, via: Endpoint) -> bool {
        if let Some(a) = self.aliases.iter_mut().find(|a| a.home == home) {
            a.ports |= 1 << via.port();
            return true;
        }
        self.aliases
            .push(Alias {
                home,
                ports: (1 << home.port()) | (1 << via.port()),
            })
            .is_ok()
    }
    pub(super) fn forget(&mut self, port: u8, address: Option<(u8, u8)>) {
        self.aliases.retain(|a| {
            a.ports & (1 << port) == 0
                || address.is_some_and(|v| v != (a.home.subnet, a.home.node()))
        });
    }
    pub(super) fn invalid_home(&self) -> Option<Endpoint> {
        self.aliases
            .iter()
            .find(|a| {
                (0..PORT_COUNT as u8)
                    .any(|p| a.ports & (1 << p) != 0 && self.home(a.home.on(p)) != Some(a.home))
            })
            .map(|a| a.home)
    }
    pub(super) fn clear(&mut self) {
        self.masters.fill(Master::default());
        self.aliases.clear();
    }
}
