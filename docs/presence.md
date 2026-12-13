# Device presence and cache pressure

In custom Normal mode, each valid peer frame with a nonzero source node
advances the source's last-heard time, even when its reported values did not
change. Gateway TX, echo, link ACK, invalid link frames, UART queries and
reads from cache do not establish presence. A confirmed forwarded route
updates the same logical device; equal addresses on unrelated lines do not.
The directory works without a host or tracing. A new address queues one
background identity read unless a usable identity was already reported.
An actual identity reply to a subnet bitmap satisfies that peer's pending
probe; transmitting the bitmap or seeing its link ACK does not. A
recognized identity drives the [block warmup](block-cache.md#startup-acquisition).

After more than 150 seconds without attributable RX, the next observation
is a **return**, not a new device. The interval is a reporting convention,
not evidence of a disconnect. Returning peers have their blocks marked
for internal read-only verification. Operating samples from before the
return are flagged separately from capture loss, and eligible reads
get priority. The returning frame can immediately reconfirm its own value,
but not unrelated values. Address moves, conflicting identities,
topology changes and actual mode changes invalidate obsolete entries
directly. A reset starts a new directory.

## Checking a quiet peer

Presence shares the arena. The 31 nonzero wire node IDs per subnet do
not limit the number of peers learned across different subnets.
After **24 hours** of silence, the gateway checks the oldest eligible peer.
Under [arena pressure](block-cache.md#shared-device-storage), it
also checks peers quiet for **more than 150 seconds**. These intervals are
cache policy, not tN4 deadlines. Reclaiming individual records does not
require a probe or erase presence. If space cannot otherwise be
reclaimed, the oldest other peer is retired to admit the new record. This is a
capacity eviction, not evidence that a device stopped communicating.
`cache_evictions` counts whole peers; `evicted_rows` counts block rows
reclaimed individually or with a peer.

Each line can verify one peer independently. The gateway sends a low-priority
addressed block-zero read, waits ten seconds for any valid RX from that
peer, then waits at least a minute before a second read and ten-second
window. A link ACK or no ACK means the request finished, not that the
peer answered. Incomplete transmissions do not count. A known capture gap
on a relevant route resets the evidence; peer RX on any confirmed route
cancels verification.

A missing response to one configuration read does not establish absence.
Keep the last observed bytes while verifying the peer. There is no
per-block expiration timer.

After two unanswered windows the gateway retires the logical device:
identity and other blocks, operating samples, presence, aliases and their
physical traffic counters. Port totals remain. Subscribers reconcile a
resync against fresh directories. A later observation admits a new peer.
This is a bounded retention policy, not proof of a physical disconnection.

## UART interface

Normal only, feature bit 18, tRPC method `544BF018`. All multibyte values
are little-endian. Seconds use the boot-relative 32-bit seconds clock, not
the shorter millisecond clock. Compute elapsed time modulo 2^32 within
one boot. A row is `port:u8 subnet:u8 node:u8 receive_ports:u8 last_seconds:u32`.
The mask includes the canonical port. Totals saturate at 32 bits; generation wraps.

| Operation | Body or response |
| --- | --- |
| Request, empty | `00 capacity:u16 used:u16 generation:u32 uptime_seconds:u32 untracked_rx:u32 cache_evictions:u32 evicted_rows:u32 reporting:u8` |
| Request, `01 index:u16` | Echo the request, then the row if occupied. Dense indices are not stable identifiers. |
| Update, `00` or `01` | Disable or enable shared lifecycle reporting; echoes the setting. |
| Report | `kind:u8 generation:u32 uptime_seconds:u32`, followed by a row for new (1) or returned (2); resync (3) has no row. |

Capacity is the theoretical row ceiling without other arena users. A live
route also needs at least one physical counter record.

Subscribe before reading the directory. Read stats, indices zero through
`used - 1`, then stats again; retry if the generation changed. Normal RX
refreshes last-heard times but not the membership generation. A gap,
coalesced changes, a route merge, or reconnect requires a new snapshot.
Do not disable shared reporting when one client disconnects. Reading the
directory never sends a request on a field bus.
