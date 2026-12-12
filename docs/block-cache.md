# Normal block cache

The custom gateway keeps the latest identifiable tN4 BlockReport by endpoint
(port, full subnet and normalized node), 16-bit block ID and indexed instance. It stores
the support mask and exact payload bytes, including unknown blocks and trailing
extensions. A report is evidence of what a peer reported, not an acknowledgement
that a host write was applied. The cache runs even with no UART client, no
trace, and stock reporting disabled. It is volatile and does not operate in Raw.

## Startup acquisition

Normal listens first. On a live line it requests identity (block 0000) with a
node bitmap on the master's subnet and its advertised loops. Standalone
subnet zero and the first addressed block report on a masterless line can
also start discovery. An identity with a recognized product/J combination
starts an initial pass through that model's read catalog, including indexed
instances. Availability blocks come first; a reported zero availability
value suppresses dependent reads. Only a peer report establishes a value,
including a legitimate empty support mask. Unknown identities are still
cached, but do not trigger a speculative address-space scan.

Each line has an independent cursor. Already cached instances, including
reports heard through a confirmed alternate path, are skipped. Reads use
class-zero arbitration and yield to stock discovery, targeted reads and
operator work before transmission. Peer traffic has first use of the line.
A completed request gets a response window, even if it had no link ACK.
A read that missed a bit deadline or lost its driver can retry after one
and two seconds. An unanswered read yields to the rest of the pass; it does
not mean the device lacks the block. Background reads do not start while
another line is transmitting.

Each line coalesces outstanding repairs, backing off from one minute to
15 minutes, subject to higher-priority traffic. A retry walk checks the
cache in RAM first. Only missing model candidates, unresolved identities
and previously observed rows made suspect are read on the wire. A capture
gap schedules verification on the affected routes; an observed block write
schedules verification of that block, never another write. A returning peer
can revalidate its own rows. A valid empty support mask is data, not a timeout.
A separate low-priority verification cursor rereads trusted blocks of active
peers without marking them suspect. It starts after three minutes and spaces
block verification reads by at least 12 seconds per line. A silent change can
thus be discovered on a later reply; no read reconstructs intermediate changes
that returned to the original value.
New identities, invalidated routes and newly advertised instance bits can
start another pass for the affected endpoint. UART clients
need neither start a scan nor remain connected. The read plan is generated
from the Python client's model catalog; it is not a capability declaration.

An endpoint starts out port-specific. To associate a forwarded path, the
gateway must see the same nonzero subnet and node, matching complete product,
J and revision fields on both paths, and compatible MasterPresent loop maps.
Exactly one port must claim the source subnet directly; the other must advertise
it from a different connected subnet in the same map. A header-only
MasterPresent cannot establish a map. At most 48 endpoint groups can have
confirmed alternate paths; other paths remain separate. Zero or ambiguous
addresses, matching models alone, and different loop subnets do not merge.

If a master map arrives after identity or settings reports, Normal rechecks
the stored identities during idle capture passes. Peers need not repeat their
identity for their routes to merge, even if the table has already filled.
An unchanged map does not restart the check. See [line discovery](normal-mode.md#bus-compatibility)
for how a missed or unanswered master query is retried.

After confirmation, the first copy from either port updates the same row
under its direct port. An identical repeat generates no delta. The tN4 trace
and traffic counters still use the actual physical port. A merge retains
unique blocks and drops conflicting pre-merge values with unknown ordering;
the next report establishes their value. Address moves, identity conflicts
and invalidated topology retire affected rows and notify subscribers to resync.

## Host access

Feature bit 17, method `544BF017`, Normal only. All multi-byte fields below
are little-endian. None of these operations transmits on a tN4 line.

| Service and body | Reply body |
| --- | --- |
| Request, empty | `00 capacity:u16 used:u16 generation:u32 missed_reports:u32 read_discoveries:u32 history_capacity:u8 payload_capacity:u16 payload_used:u16 alias_groups:u8 reporting:u8` |
| Request, `01 cursor:u16` | Echo the request body, then `slot:u16 generation:u32 port:u8 subnet:u8 node:u8 block:u16 support:u8 data...`; echo only ends the walk |
| Request, `02 age:u8` | Echo the request body, then `sequence:u32 gateway_ms:u32 port:u8 subnet:u8 node:u8 block:u16 instance:u8 changed_mask:u8 before[8] after[8]`; echo only if empty |
| Update, one byte 0 or 1 | Echo the setting. Enable (1) or disable (0) shared UART change reporting, initially off. |
| Report (unsolicited) | `01` followed by the same row starting at `slot` (no request cursor), or `03` to discard the old snapshot and enumerate again. |

Start at cursor 0, then use returned slot + 1. Slot numbers are storage
positions, not stable device IDs. Decode selectors from the block payload.
Match the echoed cursor or age before accepting a response on a shared UART.
On a shared connection, listen for Reports **before** enabling reporting, then
walk the rows while retaining concurrent deltas. A row's generation is the
whole-cache generation at serialization, not the row's age. Apply newer
deltas in order modulo 2^32; a generation gap, reset notice, reconnect or gateway reboot
requires a new walk. Check the gateway's generation during idle periods:
a lost final report has no following delta to reveal the gap. Do not turn
reporting off when one of several clients
disconnects. Unchanged repeated reports produce no delta. Under UART pressure
a resync notice replaces lost changes; the gateway never waits for a client.

There are 512 block slots. Their packed payloads grow up from the start of
a shared SRAM pool (11,008 bytes on the 482, 13,824 on the 485). Each
[physical traffic row](tpck-bridge.md#traffic-counters) takes 20 bytes from
the other end. `payload_capacity` is the current payload ceiling, not a
fixed reservation. Masks and keys do not consume pool bytes. An empty-mask
report can use a slot with no payload. Long and short reports share space.

An allocation may reclaim counter rows without a Normal owner, then request
[whole-device verification](presence.md#checking-a-quiet-peer) under pressure.
When all devices are recent, no unrelated row is evicted. An unstoreable replacement is removed rather
than served stale. Ambiguous layouts, missing selectors and capacity misses
increment `missed_reports`. A reported address move or detected identity or
master-subnet change retires affected slots. A real bridge-mode change clears
the table and subscription. Boot-lifetime counters and the bounded evidence
history survive mode changes, but not loss of power.

## Testing announcements

Treat changes to user settings as normally announced, **not** as guaranteed.
A validated BlockRequest (including another peer's) matches only a subsequent
report on the same line, for a selected address, block and instance, within
the operation window. Only the first matching response per address qualifies.
The gateway retains the newest eight cases where that read exposed different
**supported logical slots** relative to a prior trustworthy baseline with
the same mask. Age zero is newest; inspect `changed_mask` before interpreting
the positional before/after arrays. Sequence counts from one; time is wrapping
MCU uptime in milliseconds. A new baseline, recognized write, known capture
loss or representation-only padding change is not evidence of a silent edit.

A read of a sensor, runtime counter or mixed-purpose block can legitimately
find new data. Correlate the specific changed slots, model, and preceding
trace before attributing a difference to an unannounced configuration edit.
Overlapping reads, traffic on other lines and unobserved electrical losses
also limit what one gateway can establish; zero findings is not proof.
