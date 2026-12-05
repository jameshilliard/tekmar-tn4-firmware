# Normal operating status cache

The gateway listens from startup, independently of UART reporting, tracing and
host connections. These are **last observed operating values**, not device
settings, a history of transitions, or proof of a successful command. An
absent row means unknown. Raw mode does not run the sweep or maintain this
Normal directory; returning to Normal starts acquisition again.

| tN4 reports | Retention and initial acquisition |
| --- | --- |
| Snowmelt status `17E` | Merge by confirmed source route, zone/sensor role, configured number and key. Never overwrite another key when a peer splits its reply. A confirmed 654 with known application and group has a low-priority `17F` read of the missing application keys. |
| Humidity `323` | Retain a source's last complete report. A confirmed device reporting an enabled humidity sensor can receive an initial `322` read. |
| I/O `1F2/1F3` | A change and a read reply for the same source and embedded channel/type share a value. Read only previously observed channels. |
| Fault `3D7`, tank `173`, DHW `23F`, mixing `34F`, loop/master `3CE/3CF` | Listen only. Keep the complete payload, including an explicit fault clear. Do not fabricate a query or treat silence as a clear. |

The sweep yields to foreground transactions and block acquisition, skips
inactive peers, and does not scan unknown addresses or enumerate unknown
keys. A fresh report suppresses its read; a queryable row that has not
been heard for five minutes is eligible for refresh. The sweep revisits
candidates about once a minute on an idle bus; there is no delivery deadline.
An ACK, transmit echo, malformed report or timed-out query does not supply a
value. In particular, an unavailable snowmelt pump word is not pump-off.

The MCU has 64 snowmelt word slots and 24 other report slots sharing 320
payload bytes. Capacity misses are counted rather than truncating a report.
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
