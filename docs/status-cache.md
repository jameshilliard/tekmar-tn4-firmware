# Normal operating status cache

The gateway listens from startup, independently of UART reporting, tracing and
host connections. These are **last observed operating values**, not device
settings, a history of transitions, or proof of a successful command. An
absent row means unknown. Raw mode does not run the sweep or maintain this
Normal directory; returning to Normal starts acquisition again.

## Status request coverage

The directory accepts 37 tN4 report IDs. Ten request/reply pairs support
both host reads and the MCU sweep. Two more IDs have a different path:
`1F2` shares its value with a channel read and `367` can be refreshed
by a line-wide burst. IDs below are hexadecimal, not block numbers.

| tN4 request / report | Retention and acquisition |
| --- | --- |
| `011` / `010`, `307` / `30F`, `317` / `31F`, `327` / `32F` | Zone synchronization, warm-weather shutdown, clock and outdoor temperature respectively, on each active line. |
| `200` / `200` | Gateway access on each active line. Send the status query byte `01` only. A frame with the query bit set is not a report. |
| `3F7` / `3FF` | Master presence on each active line. Empty presence and a topology map are independent observations, [not plant readings](tn4-frames.md#discovery-and-delayed-status). |
| `17F` / `17E` | Read configured 654 application keys, including fresh values. Verify additional observed keys in the range `19..30` by zone/sensor address in batches of up to eight. Merge [split replies](tn4-frames.md#snowmelt-status-keys) per source, role, configured number and key. |
| `322` / `323` | Humidity for a confirmed enabled onboard sensor or an observed reporter with an addressable thermostat node. |
| `1F6` / `1F5` | I/O discovery metadata on active identified routes. |
| `1F4` / `1F3` | Read observed I/O channels except unused or disabled types (0 and 255). Discovery, changes (`1F2`) and replies share a slot per source, payload endpoint and channel. Discovery still checks for channel reassignment. |
| `35F` / `367` (sweep only) | One [zero-level stage heat demand refresh](tn4-frames.md#stage-demand-refresh) per eligible line per pass. Cache each actual report by source, water subnet and stage. |

### Reports without a verified read

The remaining 25 IDs are listen-only for the MCU. Some individual fields
have other sources, but none establishes the entire report.

| tN4 report IDs | What to listen for |
| --- | --- |
| `173`, `23F`, `24F` | Tank, domestic hot water and plant output status. |
| `337`, `37F` | Maximum boiler percentage and most recent water cycle start. Neither is a measurement of the current firing rate. |
| `347`, `34F`, `3CE`, `3CF` | Mixing module presence and readings, plant loop and master operating status. |
| `20F`, `22F`, `25F`, `26F` | Setpoint group enable, setpoint, fan/duct and slab status. A group command is not a read. |
| `2F7`, `303` | Schedule status and mode synchronization. Stored event times and configured mode do not establish the current phase or synchronized state. |
| `2EF`, `2FF` | Last network lock and scene announcements by source. A scene announcement does not establish the current state of every participant. |
| `363`, `3C7` | General demand and relay heartbeat. A stage report is not general demand; a heartbeat is not a relay position. |
| `36A`, `36F`, `377` | Air-group configuration, member and master status. Heat and cool member samples are independent. A change in group or role retires the old channels. [Addressed thermostat readings](tn4-blocks.md#comparing-blocks-with-air-group-status) cover only part of a member report. |
| `393`, `394` | Apparent member and master status. The responding equipment is unconfirmed. |
| `3D7` | Network faults, including explicit clears. Silence does not clear a fault. |

See [unverified requests](protocol-unknowns.md#unverified-status-requests)
for outstanding tests. Neither the spacing of message IDs nor an empty
payload establishes a read. In particular, do not substitute a command,
a fabricated peer report or repeated network initialization for a query.

## Sweep and retention

Foreground transactions and discovery take priority. A due status read
gets a turn between block reads even when the block walk has more work.
Skip inactive peers; never scan unknown addresses or enumerate unknown
keys. The first sweep leaves one minute for initial line discovery; passive
acquisition starts immediately. Each line waits at least two seconds between
status reads and five minutes after finishing its pass. Fresh broadcasts do
not suppress independent verification. Busy lines and missing replies have
no delivery deadline. The separate [block walk](block-cache.md) verifies
retained configuration, including indexed instances.

A capture gap or a [return after silence](presence.md) prioritizes a
bounded pass over affected samples before continuing the regular sweep.
A return affects that peer only, including its confirmed alternate paths.
I/O discovery is coalesced by endpoint. Cancelled repairs are requalified
on a later turn; a completed request consumes the discovery turn, but
only a received report clears that sample's flags. Unqueryable values
still need a broadcast. Changes on unrelated routes do not cancel queued
reads. A topology change or loss on a confirmed alternate path invalidates
affected requests before arbitration.

After a peer's empty `3DF` network initialization, defer directed
snowmelt reads for that peer for 40 seconds. The gateway tracks one
settling controller per line and revisits skipped keys once at the end of
the pass. Other reads continue. This avoids competing with the
[654 startup burst](tn4-frames.md#when-to-request-654-status); the sweep
does not send `3DF` to request status.

For stage demand, select one recently heard thermostat at node 1..24 with
a trusted identity: 532 J1234 or 553 J1222/J1336. Skip indirect paths when
the line's own subnet is known. One selection can prompt replies from many
devices. Leave 15 seconds after transmission for that burst before other
background cache reads on the same line. If cancelled before transmission,
the next eligible node can take the turn. This does not block foreground
work or other lines. There is no required reply count: a missing stage
stays unknown or suspect until its own report arrives.

An ACK, transmit echo, malformed report or timed-out query does not supply a
value. In particular, an unavailable snowmelt pump word is not pump-off.

The [shared arena](block-cache.md#shared-device-storage) charges 9 bytes for
a sample header (length, observation time, tag and path) plus the retained
data. Up to eight snowmelt endpoint/address groups share path metadata,
so each key's exact word replaces the path in the header. Further groups use regular
records. Every key has its own observation time and capture-gap state.

Under pressure, reclaim suspect samples, then optional snowmelt keys outside `19..30`,
then unused or disabled I/O, active I/O, other operating values and finally
network faults. Within each class, prefer repeated
unchanged values, then older observations. Priority selects a victim, not
an admission threshold: even a newly observed low-priority key can displace
an existing sample. A removal precedes reuse of the same slot. `evictions` counts
reclaimed samples; `missed` counts rejected samples. Neither measures bus
errors.

[Whole-device retirement](presence.md#checking-a-quiet-peer) clears all of
that peer's samples. A known bus capture gap marks affected rows suspect until heard again. Confirmed address
changes retire the affected rows; changing a snowmelt group or application
does not clear unrelated faults. Repeated identical observations refresh
the MCU timestamp without generating a UART delta.

When [forwarding is confirmed](block-cache.md), the gateway keeps unique
samples on the direct path and combines identical ones. If the same key
disagrees across paths, the direct copy is marked suspect and prioritized
for repair. Incompatible air-group roles retire just the air reports.
An invalidation prompts clients to reread the directory, not the bus.

## UART directory

tRPC `544BF019`, Normal feature bit 19. Multibyte integers are little-endian.
No directory operation transmits on tN4.

| Request or update body (hex tags) | OK/Report body |
| --- | --- |
| Request empty | `00 capacity:u16 used:u16 generation:u32 uptime_seconds:u32 missed:u32 transmitted_reads:u32 reporting:u8 payload_capacity:u16 payload_used:u16 evictions:u32 arena_capacity:u16 families:7*u16` |
| Request `01 cursor:u16` | Echo of request, then the first occupied row at or after cursor. Echo alone ends the walk. Resume at slot + 1. |
| Update `00` or `01` | Echo; disable/enable shared change reports. Do not disable on disconnect when other clients may share the link. |
| Unsolicited Report | `01 row` for a changed value; `04 slot:u16 generation:u32` for one removal (same format as the block directory); `03` to discard the host directory and resnapshot. |

Byte usage includes headers. Subtract `payload_used` from `payload_capacity`
to obtain free bytes out of `arena_capacity`. The slot ID space is sized to
exceed the number of minimum-sized records the arena can hold. The seven
little-endian 16-bit family counts sum to `used`, in order: snowmelt, I/O, air groups
and humidity, demand and heartbeats, plant, line services and faults,
other.

A row is `slot:u16 generation:u32 observed_seconds:u32 flags:u8
port:u8 subnet:u8 node:u8 message_id:u16 payload...`. A snowmelt row is
normalized to one address, count 1 and one key/word; other rows carry the
peer's payload. Bit 0 marks a capture gap or uncertain continuity across
a route merge. Bit 1 means the last
seven bytes are **not** part of the peer payload: they contain a retained
channel count and six label bytes from `1F5`, only for `1F2` or `1F3`.
Keep the latest report ID and any extension. Do not carry metadata
across a type change, capture gap or return, or if the combined size
would exceed 63 bytes. Bit 2 marks an observation predating a peer's
return after silence. It can coexist with bit 0; neither means that a
device was proven disconnected. Other flag bits are reserved.

The path can be a verified canonical route. A row is **not**
a trace record: it has no capture direction, wire header priority, CRC or ACK.
The timestamp is gateway uptime, not wall time.

Subscribe before enumerating; reconcile deltas by generation modulo 2^32. A queue loss,
bulk retirement or superseded queued change can require a fresh snapshot. Check
the directory generation for a lost final notification. Getting the snapshot
does not reboot discovery, read the devices or require enabling frame trace.

## Testing announcements

Normal TX trace origin 7 identifies autonomous verification, not operator reads.
An observed value changing in a matching read window without a preceding
matching broadcast is a candidate to investigate. Normal clock progression
is separate from a change in equipment state. A family without a verified
read cannot be independently checked by this method.

Bracket passive capture with two identical, explicit, read-only status
requests. Compare the same physical port, source, role, configured number
and key, allowing split replies. Track intermediate values, not just the two
endpoints: a value can change and return. Compare the **last unprompted
report before the second request** to that read's reply. A difference is a
candidate missed announcement, not proof: the device could have changed
during the read. A matching changed value is evidence that the peer reported
it without being asked, not that every transition is announced immediately.
Exclude capture gaps, invalid traffic, session changes and overlapping
queries. No change observed is not a positive test. Use an independently
observed physical transition when testing latency or a listen-only status.
