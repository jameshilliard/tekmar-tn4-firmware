//! Guard a single addressed block update with a fresh, exact peer baseline.
use super::{Query, TX_NOT_SENT, TX_PIN_UNAVAILABLE, WINDOW_MS, outcome_byte};
use crate::tn4::{
    self, HEADER_BYTES, NODE_MASK, message,
    tx::{Outcome, Request},
};
use crate::trpc::{Reply, method};

mod model;
use model::Model;
#[cfg(test)]
mod tests;

const MAX_FIELDS: usize = u8::BITS as usize; // one support bit per positional byte
const TARGET_PREFIX: usize = 4; // subnet, node, block u16
const QUERY_BYTES: usize = 6;
const SCHEDULE_SETUP: u16 = 0x0f;
const RTC_SETBACK: usize = 5;

fn preserves_rtc(support: u8, before: &[u8], proposed: &[u8]) -> bool {
    let rtc = before.get(RTC_SETBACK).copied().unwrap_or(0);
    (support & (1 << RTC_SETBACK) != 0 || rtc == 0) && proposed.get(RTC_SETBACK) == Some(&rtc)
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum End {
    Attempted = 0,
    Changed = 1,
    Expired = 2,
    BaselineFailed = 3,
    UpdateUnavailable = 4,
    TargetMoved = 5,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Guard {
    Model,
    Baseline,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Read(Guard),
    Listening(Guard),
    Write,
    Writing,
    Done(End),
    Idle,
}

// Positional sizes and selector masks of documented updates. A reader alone is not a writer.
pub(super) fn layout(block: u16) -> Option<(usize, u8)> {
    Some(match block {
        0x03 => (3, 0),
        0x05 | 0x06 | 0x09 | 0xa4 | 0xa5 => (5, 0),
        0x07 | SCHEDULE_SETUP | model::PREFERENCES | 0x25 => (6, 0),
        0x0e | 0x24 | 0x26 | 0x27 | 0x28 | 0x2a | 0x2c | 0x2e | 0x30 => (8, 0),
        0x10..=0x13 => (7, 0),
        0x1c..=0x21 | 0x4c | 0x71 | 0x72 | 0x78 | 0x99..=0xa2 => (2, 0),
        b if model::timer_range(b).is_some() => (size_of::<u16>(), 0),
        0x29 | 0x2b | 0x2d | 0x2f | 0x31 => (4, 0),
        0x38..=0x3b => (8, 7),
        0x43 | 0x44 | 0x5a | 0x98 => (3, 0xff),
        _ => return None,
    })
}

pub struct BlockEdit {
    query: Query,
    node: u8,
    support: u8,
    before: heapless::Vec<u8, MAX_FIELDS>,
    proposed: heapless::Vec<u8, MAX_FIELDS>,
    bound: Option<Model>,
    phase: Phase,
    start: u32,
    baseline_tx: u8,
    update_tx: u8,
}

impl BlockEdit {
    pub(super) fn parse(key: &[u8], start: u32) -> Option<Self> {
        let (q, rest) = key.split_at_checked(QUERY_BYTES)?;
        let &[subnet, node @ 1..=NODE_MASK, lo, hi, mask, selector] = q else {
            return None;
        };
        let query = Query::new(subnet, 1 << (node - 1), [lo, hi], mask, selector)?;
        let &[support, len, ref fields @ ..] = rest else {
            return None;
        };
        let block = u16::from_le_bytes(query.block);
        let (mut size, mask) = layout(block)?;
        let (before, proposed) = fields.split_at_checked(usize::from(len))?;
        if block == 0x2e && before.len() == 6 {
            size = 6;
        }
        let pad = block == SCHEDULE_SETUP && before.len() == RTC_SETBACK;
        if before.len() + usize::from(pad) != size
            || proposed.len() != size
            || support == 0
            || support.ilog2() as usize >= before.len()
            || query.selector_mask != mask
            || (mask != 0
                && (support & 1 == 0
                    || before
                        .first()
                        .is_none_or(|value| value & mask != query.selector)
                    || proposed
                        .first()
                        .is_none_or(|value| value & mask != query.selector)))
            || (block == SCHEDULE_SETUP && !preserves_rtc(support, before, proposed))
            || (block == 0x5a && proposed.get(1..).is_none_or(|rest| rest != [0, 0]))
            || before
                .iter()
                .zip(proposed)
                .enumerate()
                .any(|(i, (a, b))| a != b && support & (1 << i) == 0)
            || proposed.get(..before.len()) == Some(before)
        {
            return None;
        }
        let guard = model::guard(block, support, before, proposed)?;
        Some(Self {
            query,
            node,
            support,
            before: heapless::Vec::from_slice(before).ok()?,
            proposed: heapless::Vec::from_slice(proposed).ok()?,
            bound: None,
            phase: Phase::Read(guard),
            start,
            baseline_tx: TX_NOT_SENT,
            update_tx: TX_NOT_SENT,
        })
    }
    pub(super) fn writing(&self) -> bool {
        matches!(self.phase, Phase::Write | Phase::Writing)
    }
    pub(super) fn started(&mut self) {
        if self.phase == Phase::Write {
            self.phase = Phase::Writing;
        }
    }
    pub(super) fn heating_target(&self) -> Option<(u8, u8)> {
        (self.query.block == [crate::tn4::block::HEATING_SETUP, 0])
            .then_some((self.query.subnet, self.node))
    }
    pub(super) fn queued(&self) -> bool {
        matches!(self.phase, Phase::Read(_) | Phase::Write)
    }
    fn identity_query(&self) -> Query {
        Query {
            block: [tn4::block::DEVICE_INFO, 0],
            ..self.query
        }
    }
    pub(super) fn frame(&self, port: u8) -> Option<Request> {
        match self.phase {
            Phase::Read(Guard::Model) => self.identity_query().frame(port),
            Phase::Read(Guard::Baseline) => self.query.frame(port),
            Phase::Write => {
                let mut payload = [0; TARGET_PREFIX + MAX_FIELDS];
                payload[0] = self.query.subnet;
                payload[1] = self.node;
                payload[2..TARGET_PREFIX].copy_from_slice(&self.query.block);
                let end = TARGET_PREFIX + self.proposed.len();
                let payload = payload.get_mut(..end)?;
                payload
                    .get_mut(TARGET_PREFIX..)?
                    .copy_from_slice(&self.proposed);
                Request::gateway(port, message::BLOCK_UPDATE, payload)
            }
            _ => None,
        }
    }
    pub(super) fn sent(&mut self, outcome: Outcome) {
        match self.phase {
            Phase::Read(guard) if outcome != Outcome::ArbitrationLost => {
                self.baseline_tx = outcome_byte(outcome);
                self.phase = if matches!(outcome, Outcome::Ack | Outcome::NoAck) {
                    Phase::Listening(guard)
                } else {
                    Phase::Done(End::BaselineFailed)
                };
            }
            Phase::Write | Phase::Writing => {
                self.update_tx = outcome_byte(outcome);
                self.phase = Phase::Done(End::Attempted);
            }
            _ => {}
        }
    }
    pub(super) fn invalidate_on_change(&mut self, body: &[u8]) {
        if matches!(
            self.phase,
            Phase::Read(_) | Phase::Listening(_) | Phase::Write
        ) && self.address_changed(body)
        {
            self.phase = Phase::Done(End::TargetMoved);
        } else if (matches!(self.phase, Phase::Listening(_) | Phase::Write)
            || self.bound.is_some() && self.phase == Phase::Read(Guard::Baseline))
            && self.competing_update(body)
        {
            self.phase = Phase::Done(End::Changed);
        }
    }
    pub(super) fn observe(&mut self, body: &[u8]) {
        self.invalidate_on_change(body);
        // Only a peer reply after the identity request can bind the model. A later
        // conflicting identification on this route revokes the binding until SOF.
        if (self.bound.is_some() || self.phase == Phase::Listening(Guard::Model))
            && matches!(
                self.phase,
                Phase::Listening(_) | Phase::Read(Guard::Baseline) | Phase::Write
            )
            && let Some((_, fields)) = self.identity_query().report(body)
        {
            let reported = Model::reported(fields);
            if let Some(bound) = self.bound {
                if reported != Some(bound) {
                    self.phase = Phase::Done(End::Changed);
                }
            } else if reported.is_some_and(|m| {
                m.permits(
                    u16::from_le_bytes(self.query.block),
                    self.support,
                    &self.before,
                )
            }) {
                self.bound = reported;
                self.phase = Phase::Read(Guard::Baseline);
            } else {
                self.phase = Phase::Done(End::Changed);
            }
            return;
        }
        if matches!(self.phase, Phase::Listening(Guard::Baseline) | Phase::Write)
            && let Some((_, fields)) = self.query.report(body)
            && (self.query.selector_mask == 0 || self.query.valid_instance(fields))
        {
            self.phase = if fields.split_first() == Some((&self.support, &self.before[..])) {
                Phase::Write
            } else {
                Phase::Done(End::Changed)
            };
        }
    }
    fn competing_update(&self, body: &[u8]) -> bool {
        let Some((header, payload)) = body.split_first_chunk::<HEADER_BYTES>() else {
            return false;
        };
        let header = u32::from_be_bytes(*header);
        (header >> tn4::MESSAGE_SHIFT) & tn4::MESSAGE_MASK == message::BLOCK_UPDATE
            && tn4::frame_len(header as u8) == body.len()
            && tn4::block::Update::parse(payload).is_some_and(|update| {
                (update.subnet, update.node & NODE_MASK, update.block)
                    == (self.query.subnet, self.node, self.query.block)
                    && update
                        .fields
                        .first()
                        .is_some_and(|v| v & self.query.selector_mask == self.query.selector)
            })
    }
    fn address_changed(&self, body: &[u8]) -> bool {
        let [a, b, c, d, old_subnet, old_node, ..] = body else {
            return false;
        };
        let header = u32::from_be_bytes([*a, *b, *c, *d]);
        let subnet = (header >> tn4::SUBNET_SHIFT) as u8;
        let node = (header >> tn4::NODE_SHIFT) as u8 & NODE_MASK;
        (header >> tn4::MESSAGE_SHIFT) & tn4::MESSAGE_MASK == message::TAKING_ADDRESS
            && node != 0
            && ((self.query.subnet, self.node) == (*old_subnet, *old_node & NODE_MASK)
                || (self.query.subnet, self.node) == (subnet, node))
    }
    pub(super) fn unavailable(&mut self) {
        match self.phase {
            Phase::Read(_) => {
                self.baseline_tx = TX_PIN_UNAVAILABLE;
                self.phase = Phase::Done(End::BaselineFailed);
            }
            Phase::Write => {
                self.update_tx = TX_PIN_UNAVAILABLE;
                self.phase = Phase::Done(End::UpdateUnavailable);
            }
            _ => {}
        }
    }
    pub(super) fn expire(&mut self, now: u32) {
        if matches!(
            self.phase,
            Phase::Read(_) | Phase::Listening(_) | Phase::Write
        ) && now.wrapping_sub(self.start) >= WINDOW_MS
        {
            self.phase = Phase::Done(End::Expired);
        }
    }
    pub(super) fn take_result(&mut self, port: u8) -> Option<Reply> {
        let Phase::Done(end) = self.phase else {
            return None;
        };
        self.phase = Phase::Idle;
        Some(Reply::report(
            method::NORMAL_BLOCK_EDIT,
            &[port, end as u8, self.baseline_tx, self.update_tx],
        ))
    }
}
