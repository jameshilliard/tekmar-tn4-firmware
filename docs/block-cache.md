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

On identified 532 and 553 thermostats, a changed air member reading or
local channel-zero relay sample can disagree with the room sensor in
`16` or first output in `1B`. The gateway schedules a paced recheck of
the affected supported block and withdraws the suspect value. It never
constructs a block reply from telemetry. Repeated identical operating
samples do not start a new repair.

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
| Report (unsolicited) | `01` followed by the same row starting at `slot` (no request cursor), `04 slot:u16 generation:u32` to remove one occupant, or `03` to discard the old snapshot and enumerate again. |

Start at cursor 0, then use returned slot + 1. Slot numbers are storage
positions, not stable device IDs. Decode selectors from the block payload.
Match the echoed cursor or age before accepting a response on a shared UART.
On a shared connection, listen for Reports **before** enabling reporting, then
walk the rows while retaining concurrent deltas. A queried row carries the
directory generation at serialization. A delta carries the generation of its
change. Remove the old key from all indexes before reusing its slot; the
replacement is an ordinary row with a new generation. Apply newer
deltas in order modulo 2^32; a generation gap, reset notice, reconnect or gateway reboot
requires a new walk. Check the gateway's generation during idle periods:
a lost final report has no following delta to reveal the gap. Do not turn
reporting off when one of several clients
disconnects. Unchanged repeated reports produce no delta. Under UART pressure
a resync notice replaces lost changes; the gateway never waits for a client.

## Shared device storage

One foreground-owned SRAM arena serves all five kinds of records. It is
22,532 bytes on either 482 and 22,816 bytes on the 485. From low addresses
to high addresses:

| Region | Cost |
| --- | --- |
| Configuration blocks | 7-byte header (key, mask, length and flags) plus the exact reported body |
| Free | One contiguous range, usable by any region |
| [Operating samples](status-cache.md) | 9 bytes plus any non-inline data |
| [Device presence](presence.md) | 7 bytes per logical source |
| [Physical traffic](tpck-bridge.md#traffic-counters) | 20 bytes per route |
| Stock-compatible inventory | 64 bytes per occupied port/node, not per possible node |

A resize moves packed bytes, not host-visible indices. Removing a record
closes the gap immediately. Offsets are relative to the containing region;
inventory and counter removal can move the last row into the vacated row.
The arena needs no free list, alignment holes or heap. Same-size updates
do not compact. The interrupt handlers never access this storage.

Blocks and operating samples are packed separately in stable slot order.
A four-byte index per 16 possible IDs records occupancy and the cumulative
byte boundary. At most 15 variable lengths precede any record within a page.
Block lookups start at a hash page; a spill bit preserves collision chains
when a deletion opens an earlier hole. Compacting bytes does not change
surviving slot IDs. The inventory index, these small lookup tables and
per-line state are outside the arena.

Directory capacity describes the ID space, not a reservation. The 4,096
block IDs exceed the number of minimum-sized records that could fit even
if nothing else used SRAM. Block and status directories report
`payload_capacity` as occupied record bytes plus the **same** free range.
Subtract `payload_used` in that sample for remaining space. Do not add the
two capacities. The status directory also reports total arena bytes.

A new valid record does not wait for a quiet-device probe. For byte pressure
the gateway reclaims unowned counters, suspect values, optional snowmelt
keys and I/O channels, ordinary configuration, current telemetry, faults,
then identity. If only protected routes and their presence records remain,
retire the oldest other owner and release its counters together. A growing
block keeps its slot. Pressure removal normally emits a single-slot delta.
Bulk topology changes, an overwritten pending update or queue overflow
require resynchronization.

Reclamation marks the owner incomplete. Once there is space for a maximum block, maintenance revisits one peer at a time to
repair missing catalog entries or reacquire identity. The verification
cursor also retains one displaced key per line, including its selector,
for a directed read even outside the catalog. A quiet peer, preempted
read or incomplete transmission does not consume that hint. Completed
reads without an observed value back off for 1, 2, 4, 8 and then 15 minutes
between attempts while the normal rotation continues. A matching cached
row, route retirement or a newer displacement supersedes the hint.
Additional noncatalog keys can require a new report or an explicit read.
No eviction waits for a reply.
A missing row is unknown, not a zero or proof the device has gone away.
See [presence](presence.md#checking-a-quiet-peer) for peer retirement.

Ambiguous layouts, missing selectors and rejected reports increment
`missed_reports`. A reported address move or detected identity or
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
