# Normal operating status cache

The gateway listens from startup, independently of UART reporting, tracing and
host connections. These are **last observed operating values**, not device
settings, a history of transitions, or proof of a successful command. An
absent row means unknown. Raw mode does not run the sweep or maintain this
Normal directory; returning to Normal starts acquisition again.

## Status request coverage

The directory accepts 33 tN4 report IDs. Ten request/reply pairs support
both host reads and the MCU sweep. Two more IDs have a different path:
`1F2` shares its value with a channel read and `367` can be refreshed
by a line-wide burst. IDs below are hexadecimal, not block numbers.

| tN4 request / report | Retention and acquisition |
| --- | --- |
| `011` / `010`, `307` / `30F`, `317` / `31F`, `327` / `32F` | Zone synchronization, warm-weather shutdown, clock and outdoor temperature respectively, on each active line. |
| `200` / `200` | Gateway access on each active line. Send the status query byte `01` only. A frame with the query bit set is not a report. |
| `3F7` / `3FF` | Master presence on each active line. Empty presence and a topology map are independent observations, [not plant readings](tn4-frames.md#discovery-and-delayed-status). |
| `17F` / `17E` | Read configured 654 application keys, including fresh values. Also verify previously reported keys by their own zone/sensor address in bounded batches. Merge [split replies](tn4-frames.md#snowmelt-status-keys) per source, role, configured number and key. |
| `322` / `323` | Humidity for a confirmed enabled onboard sensor or an observed reporter with an addressable thermostat node. |
| `1F6` / `1F5` | I/O discovery metadata on active identified routes. |
| `1F4` / `1F3` | Read each evidenced I/O endpoint/channel, including those found by discovery. Unsolicited changes (`1F2`) update the same value for that source, endpoint, channel and type. |
| `35F` / `367` (sweep only) | One [zero-level stage heat demand refresh](tn4-frames.md#stage-demand-refresh) per eligible line per pass. Cache each actual report by source, water subnet and stage. |

### Reports without a verified read

The remaining 21 IDs are listen-only for the MCU. Some individual fields
have other sources, but none establishes the entire report.

| tN4 report IDs | What to listen for |
| --- | --- |
| `173`, `23F`, `24F` | Tank, domestic hot water and plant output status. |
| `347`, `34F`, `3CE`, `3CF` | Mixing module presence and readings, plant loop and master operating status. |
| `20F`, `22F`, `25F`, `26F` | Setpoint group enable, setpoint, fan/duct and slab status. A group command is not a read. |
| `2F7`, `303` | Schedule status and mode synchronization. Stored event times and configured mode do not establish the current phase or synchronized state. |
| `363`, `3C7` | General demand and relay heartbeat. A stage report is not general demand; a heartbeat is not a relay position. |
| `36A`, `36F`, `377` | Air-group master configuration, member and master status. [Addressed thermostat readings](tn4-blocks.md#comparing-blocks-with-air-group-status) cover only part of a member report. |
| `393`, `394` | Apparent member and master status. The responding equipment is unconfirmed. |
| `3D7` | Network faults, including explicit clears. Silence does not clear a fault. |

See [unverified requests](protocol-unknowns.md#unverified-status-requests)
for outstanding tests. Neither the spacing of message IDs nor an empty
payload establishes a read. In particular, do not substitute a command,
a fabricated peer report or repeated network initialization for a query.

## Sweep and retention

The sweep yields to foreground transactions and block acquisition, skips
inactive peers, and does not scan unknown addresses or enumerate unknown
keys. The first sweep leaves one minute for initial line discovery; passive
acquisition starts immediately. Each line waits at least two seconds between
status reads and five minutes after finishing its pass. Fresh broadcasts do
not suppress independent verification. Busy lines and missing replies have
no delivery deadline. The separate [block walk](block-cache.md) verifies
retained configuration, including indexed instances.

For stage demand, select one recently heard thermostat at node 1..24 with
a trusted identity: 532 J1234 or 553 J1222/J1336. Skip indirect paths when
the line's own subnet is known. One selection can prompt replies from many
devices. Leave 15 seconds after transmission for that burst before other
background cache reads on the same line. This does not block foreground
work or other lines. There is no required reply count: a missing stage
stays unknown or suspect until its own report arrives.

An ACK, transmit echo, malformed report or timed-out query does not supply a
value. In particular, an unavailable snowmelt pump word is not pump-off.

The MCU has 88 shared status slots and 640 pooled payload bytes.
Capacity misses are counted rather than truncating a report.
Each snowmelt key occupies a slot, including keys first seen in a
wildcard scan. A single 654 zone scan returned 45 distinct keys.
In a populated directory the client can receive the full burst while
the MCU retains only some new keys. Compare the missed counter before
and after a scan. Use directed reads for the values of interest.
Quiet entries can be reclaimed under pressure after one hour. A known bus
capture gap marks affected rows suspect until heard again. Confirmed address
changes retire the affected rows; changing a snowmelt group or application
does not clear unrelated faults. Repeated identical observations refresh
the MCU timestamp without generating a UART delta.

## UART directory

tRPC `544BF019`, Normal feature bit 19. Multibyte integers are little-endian.
No directory operation transmits on tN4.

| Request or update body (hex tags) | OK/Report body |
| --- | --- |
| Request empty | `00 capacity:u8 used:u8 generation:u64 uptime_seconds:u32 missed:u64 transmitted_reads:u64 reporting:u8` |
| Request `01 cursor:u8` | Echo of request, then the first occupied row at or after cursor. Echo alone ends the walk. Resume at slot + 1. |
| Update `00` or `01` | Echo; disable/enable shared change reports. Do not disable on disconnect when other clients may share the link. |
| Unsolicited Report | `01 row` for a changed value; `03` to discard the host directory and resnapshot. |

A row is `slot:u8 generation:u64 observed_seconds:u32 suspect:u8
port:u8 subnet:u8 node:u8 message_id:u16 payload...`. A snowmelt row is
normalized to one address, count 1 and one key/word; other rows carry the
peer's payload. The path can be a verified canonical route. A row is **not**
a trace record: it has no capture direction, wire header priority, CRC or ACK.
The timestamp is gateway uptime, not wall time.

Subscribe before enumerating; reconcile deltas by generation. A queue loss,
retirement or superseded queued change can require a fresh snapshot. Check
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
