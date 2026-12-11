# Normal operating status cache

The gateway listens from startup, independently of UART reporting, tracing and
host connections. These are **last observed operating values**, not device
settings, a history of transitions, or proof of a successful command. An
absent row means unknown. Raw mode does not run the sweep or maintain this
Normal directory; returning to Normal starts acquisition again.

| tN4 reports | Retention and initial acquisition |
| --- | --- |
| Zone synchronization, WWSD, clock, outdoor temperature, gateway access, master presence | On each active line, read `011/307/317/327/200/3F7` respectively. The access query requests status only. Empty master presence and a topology map are independent observations. |
| Snowmelt status `17E` | Read the configured 654 application keys with `17F`, including fresh values. Also verify previously reported keys by their own zone/sensor address in bounded batches. Merge split replies per source, role, configured number and key. |
| Humidity `323` | Read `322` for a confirmed enabled onboard sensor or an observed reporter with an addressable thermostat node. |
| I/O `1F2/1F3/1F5` | Read discovery metadata with `1F6` on active identified routes. Read `1F4` for each evidenced endpoint/channel, including those found by discovery. Change and read replies for the same source, channel and type share a value. |
| Stage heat demand `367` | One [zero-level refresh](tn4-frames.md#stage-demand-refresh) per eligible line per pass. Cache each actual report by source, water subnet and stage. |
| Tank, DHW, plant output, mixing, loop/master, faults, setpoint, slab, fan, schedule, general demand `363`, air-group, mode-sync and FC status | Listen to complete identifiable reports, including explicit fault clears. There is no verified general read for these values. Requests, commands and timing events are not device readbacks. |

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
