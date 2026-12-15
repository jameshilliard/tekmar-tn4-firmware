# TPCK gateway protocol

Both 482 firmware images start in Normal mode. At 9600 baud, 8N1, a host
can send a complete ordinary TPCK frame without a training command.
Normal mode implements gateway identification, device inventory, device
identity and thermostat telemetry. See [Normal method coverage](normal-mode.md) for supported services
and remaining gaps. Select Raw mode to exchange native frames. The NXP ROM
ISP uses its own handshake after an explicit handoff.

## Baud acquisition

A cold gateway accepts an ordinary first request at 9600 baud. There is no
training command or wake pattern. At any rate, in Normal or Raw, send an
ordinary frame. As long as frames decode correctly, the rate stays fixed,
regardless of silence between requests. A pause inside an otherwise valid
partial frame is not, on its own, a decode failure.

After undecodable input (including RX pin activity that produces no UART
character), the receiver waits for 16 ms of RX quiet and drains the current
outbound TPCK record. UART0 then times the first low pulse of the next frame's
ordinary start byte (`CA`, two bit periods). Any complete checksum-valid
TPCK frame confirms the candidate divider and is dispatched normally.
A partial or damaged frame is never executed. There is no deadline for
the next frame, or for confirmation. When there is outbound traffic,
the UART takes turns receiving and transmitting: it suspends measurement,
sends complete records at the last confirmed rate, then resumes measurement
or listens at the saved candidate. No transmitted byte uses a new rate until
a valid inbound frame confirms it. An invalid subsequent frame at a candidate
rate can trigger a fresh measurement. tN4 capture, mode, counters and
subscriptions remain active throughout.

To reconnect, the client repeats only the read-only BridgeCapabilities
request, 200 ms apart. The first request may be unreadable and the frame
used for measurement may not survive intact. Never replay an unacknowledged
write to acquire a rate. Set a TCP serial bridge's UART to the desired rate.
ROM ISP uses its separate ASCII `?` handshake and part ID check.

## Envelope

The unescaped interior is one length byte (payload only), one packet type,
that many payload bytes, and the low eight bits of their sum including
length and type. Wrap the result in CA and 35. In Normal mode, prefix every
interior CA, 35 or 2F with 2F, including length, type and checksum. In Raw,
length and type are literal bytes, as in the 485 serial transport; only
payload and checksum are escaped. An unescaped CA outside those two literal
positions restarts the decoder. Dispatch only on a valid checksum followed
immediately by an unescaped 35. An invalid frame never executes a command or
receives a reply.

Frames may follow each other with no inter-frame delay. In particular, a host
can submit one Send on each of several different ports without waiting for the
first port's TxResult. The receiver drains available UART FIFO bytes before
returning to line timing, dispatching at most one complete command per pass.
The transmit queue retains unescaped records and checksums/escapes them as
it fills the UART FIFO, at most 16 wire bytes per pass. Once the start byte
has been queued to the UART, that record cannot be displaced or interleaved.

Type 06 is tRPC: service u8, method u32 little endian, remaining body.
Request (01) and Update (00) receive ResponseRequest (04) and ResponseUpdate
(03), respectively. An unknown method receives method zero on the matching
response service. Do not respond to a report or response.

The two numeric version methods are standard tHA and available in Normal
mode only. The 544BFxxx methods are **custom** allocations. Unless indicated,
the request body is empty. All integers are little endian.

| Method | Service | Response body |
| --- | --- | --- |
| 00000187 FirmwareRevision | Request, zero or two placeholder bytes | u16 numeric revision, 0 for this unnumbered custom image |
| 0000018F ProtocolVersion | Request, zero or two placeholder bytes | u16 tHA protocol version, currently 3 |
| 544BF001 BridgeCapabilities | Request | Three u8 values: version (8), mode (0 Normal, 1 Raw), field port count. Remaining bytes are one little-endian feature bitmap: bit 0 Raw, 1 ROM update, 2 Normal trace, 3 error reporting, 4 Normal identity read, 5 traffic counters, 7 Normal status read, 9 Normal announcements, 10 Normal bitmap block reads and guarded edits, 11 ordered Normal trace loss notices, 12 Normal subnet discovery, 13 trace-ordered native operation results, 14 link timing, 15 Normal stage commands, 16 Normal service frames, 17 Normal block cache, 18 Normal presence, 19 Normal operating status cache, 20 client presence, 21 coordinated update handoff, 22 additive diagnostic subscriptions, 23 Normal stream state, 24 Normal operation occupancy. Bits 6 and 8 are retired. |
| 544BF002 SetBridgeMode | Update, mode u8, options u8 | Echo both bytes. `00 00`: Normal. `01 00`: 485 base Raw. `01 01`: Raw with 482 extension records. Busy while a bus operation, inventory walk or local ACK is outstanding. Every accepted selection clears the ACK mask, including reselecting extended Raw. |
| 544BF003 PortDrops | Request, port u8 | Port u8, valid records dropped u32, invalid records dropped u32. |
| 544BF004 FirmwareBuild | Request | The complete 52-byte [firmware identity](#firmware-identity), identical to flash. |
| 544BF005 EnterFirmwareUpdate | Update | Empty positive reply. Finish transmitting it, drain the last UART stop bit, release peripherals and enter ROM ISP. No erase or application programming is performed by this call. |
| 544BF006 BridgeError | Response only | Rejected method u32, reason u8 (1 busy, 2 invalid service/body, 3 unavailable in this mode), then the request key for port operations as described below |
| 544BF007 Panel | Request | Boot and current inputs (two u32); Test presses and DIP transitions (two u32); LED mask, pin readback mask and lamp test active (three u32). |
| 544BF008 LedTest | Update | Empty. Starts the panel lamp sweep. |
| 544BF009 LinkAckMask | Update, mask u8 in Raw mode | Echo mask (bit N for port N). Zero disables local ACK. |
| 544BF00A CaptureCounters | Request | Two timer readings in microseconds (u32), five edge counts (u32), five last capture ticks (u32); both port arrays in physical port order. |
| 544BF00B NormalTrace | Request, empty; Update, port mask u8 | Normal only. Request returns the mask and five cumulative u32 trace-drop counts in port order. Update echoes the request; zero stops tracing. See the shared subscription rules below. |
| 544BF00C ErrorReporting | Request, Update, Report | Both modes. Read or update the source mask, read one error counter, or receive changed counters (below). Unsolicited reports are paused in base Raw. |
| 544BF00D NormalIdentity | Request, port/subnet/node | Queues a read of identity block 00 in Normal mode. The native reply, not the gateway acknowledgement, identifies the device. |
| 544BF00E TrafficCounts | Request | Read gateway-owned traffic totals or enumerate native paths, in either mode. See below. |
| 544BF00F NormalBlockRead | Request, Report | Read a block on one physical port and receive each selected peer's native frame via the control channel. Normal only. |
| 544BF010 NormalStatusRead | Request, Report | Solicit native status, including multipart replies, without changing mode or trace configuration. |
| 544BF011 NormalBlockEdit | Update, Report | Compare an addressed block with the host's baseline and send at most one native block update. Does not select Raw mode. |
| 544BF012 NormalAnnounce | Update, Report | Send one known native announcement on one physical port; report the transmit outcome. |
| 544BF013 NormalDiscover | Request, Report | Send one read-only identity probe on one subnet; report the link outcome, not an inventory. |
| 544BF014 LinkTiming | Request, empty or port u8 | Read service loop timing or a physical port's transmit timing, in either mode. No bus transmission. |
| 544BF015 NormalStageCommand | Update, Report | Attempt an explicitly targeted native staged demand, purge or output override on one physical port. Normal only. |
| 544BF016 NormalServiceFrame | Update, Report | Attempt one known calibration, mixing or network-test frame with an explicit native header. Normal only. |
| 544BF017 NormalBlockCache | Request, Update, Report | [Read cached blocks, subscribe to changes and inspect read-discovered differences](block-cache.md). No field-bus operation. |
| 544BF018 NormalPresence | Request, Update, Report | [Read last-heard addresses, confirmed routes, and cache pressure](presence.md). No field-bus operation. |
| 544BF019 NormalStatusCache | Request, Update, Report | [Last observed operating status, change stream and background reads](status-cache.md). Reading the directory does not transmit on the bus. |
| 544BF01A ClientPresence | Update, Report | Normal only. Relay a host announcement to all listeners, including the sender. No tN4 operation. |
| 544BF01B UpdateSession | Update | Phase u8, nonzero updater ID u64 LE. The response carries both fields. See below. |
| 544BF01C NormalSubscriptions | Request, empty | Normal only. Atomic snapshot of enabled streams (3 bytes). No field-bus operation. |
| 544BF01D NormalOperations | Request, empty | Normal only. One byte: bit n is set while a host operation occupies port n. Unused bits are zero. |

### Shared UART clients

NormalIdentity, NormalBlockRead, NormalStatusRead, NormalBlockEdit,
NormalAnnounce, NormalDiscover, NormalStageCommand and NormalServiceFrame
echo the complete request body (port first) on both admission and
rejection. In BridgeError the key follows the reason. A malformed request
too long to echo gets no key, never a truncated key. Other methods have
no rejection key. Match response service, method and exact key before
accepting either outcome. Identical concurrent requests remain
indistinguishable: coordinate writers and never retry an uncertain write.

Feature bits 20 and 23 are for applications sharing the gateway, not devices on
the field buses. An Update produces one Report with the same body, **not**
an additional response. Clients send:

* Kind u8: 1 Join, 2 Present, 3 Leave.
* Application u8: 1 Python library, 2 tekmarshark, 3 CLI. Zero is reserved.
  Retain unknown nonzero roles.
* A nonzero random u64 LE generated on opening this Normal session. This
  distinguishes simultaneous instances, not machines or authenticated users.
* Requested streams (3 bytes as below); all zero on Leave.
* Client library version, 1..19 ASCII bytes in the range 0x21..0x7E.
  Do not include hostnames, addresses or credentials.

Send Join at connection or to ask for a fresh roster. Existing clients answer another session's
Join with Present; concurrent joins can share a reply. Never answer your
own report, Present or Leave. Send Present every 30 seconds to repair missed
reports and expire clients after 90 seconds without an announcement. Leave
is best effort. Only participating clients are visible. Presence grants no
exclusive access, does not identify ordinary requests, and stops in Raw or
ROM ISP. Use the coordinated handoff below when sharing the UART.

Each stream set has three independent bytes:

1. Bits 0..4: ReportingState, NormalBlockCache, NormalStatusCache,
   NormalPresence (device directory), SetbackEnable.
2. NormalTrace physical port mask.
3. ErrorReporting physical port mask plus bit 5 for gateway errors.

Reserved and absent-port bits must be zero. NormalSubscriptions reads the
current settings, not client requests. The gateway relays announcements
without retaining client IDs, timers or requests. They do not alter any
streams. There is no MCU-side roster size limit or lease expiry.

Send Present with the complete desired set before enabling streams. Add
trace and error sources atomically. Enable individual report flags as needed.
On departure or release, withdraw the request but leave the selection
intact. Before an explicit stop, replacement or switch to Raw, ask peers
with Join and check their recent requests again just before sending.
Abandon the change on a conflict or if the query cannot be confirmed.

This is host coordination, not MCU enforcement. A delayed announcement,
concurrent change, stock client or disconnected host can invalidate a
decision. Check the enabled state and re-establish missing streams on
reconnection. The ROM handoff below is independent.

### Coordinated updates

Feature bit 21. Only the update handshake carries an owner ID. Use a fresh
random ID for the installer connection, which starts before a Normal session.

* Phase 1 acquires the UART and enters ROM in one operation. The gateway
  stops dispatching further requests, drains the phase 1 response containing
  the winning ID and enters ISP. Only the matching caller may proceed.
  Phase 3 with the caller's ID means busy, no handoff; only that caller
  may retry. Silence or a missing grant is not permission to program.
* After checking the booted target, ports and revision, the updater sends
  phase 2 with the same ID. The new application echoes it to all listeners.
  It does not retain or authenticate an owner across reset.
* On another owner's grant, suspend all writes. Renew the quiet deadline
  on every received ISP byte, including incomplete or corrupt lines.
  A matching completion permits fresh application negotiation. After five
  minutes of uninterrupted silence, a listener may probe again, but must
  positively identify the running application before resuming. Never replay
  pending commands or infer permission to program from this timeout.

The original EnterFirmwareUpdate operation remains for exclusive manual
handoff. The ROM itself cannot arbitrate clients. A host joining midway
can miss the grant, and quiet ROM sessions require a single programmer.

### Firmware identity

At flash address `0x1100`: eight ASCII bytes `TEKMARFW`, model u16 LE,
hardware profile u16 LE, and 40 ASCII lowercase Git hex digits.
An unstamped build uses `unversioned` followed by 29 zero bytes.
With the ROM synchronized, `R 4352 52` reads the same bytes without unlocking.
The [recovery sector](recovery.md) separately identifies the board at
`0x100` so an interrupted application update cannot remove its identity.
For model 482, profile 1 (`e2 01 01 00`, `482-early`)
is for lots 6662 through 11474; reporting starts off and P0.7 is unused.
Profile 2 (`e2 01 02 00`, `482-late`) reads the reporting DIP on lots
11663 and later. The vendor does not classify the intervening lots.
The [four-bus 485 bridge](485-uart.md) is model 485, profile 1
(`e5 01 01 00`). A host must use the advertised port count for operations;
fixed-size counter replies zero-fill unused slots and gateway errors stay at source 5. The
record identifies the installed image's intended hardware, not a silicon
board identifier. A Git revision alone cannot select a target.

Wire version 8 uses saturating u32 event counts. A reading of 4,294,967,295
is a lower bound; subsequent events cannot increase it. Compare totals
within the same boot and, for physical routes, the same residency. Uptime,
hardware timer readings and directory generations wrap modulo 2^32.
The host requires the
current custom wire version and does not decode previous diagnostic
layouts. This check does not apply to commands supported by stock firmware.

An ordinary capability probe must never change operating mode. Stock
NullMethod means the extension isn't available; a timeout is not evidence
of stock firmware. A client should issue the update only after positive
discovery, then synchronize with the ROM and verify the LPC2146 part ID
before programming. Never retry an ambiguous handoff or flash write.

Byte-exact frames (spaces separate fields, not transmitted bytes):

```text
ProtocolVersion request:   CA 07 06 01 8F010000 0000 9E 35
ProtocolVersion response:  CA 07 06 04 8F010000 0300 A4 35
BridgeCapabilities:        CA 05 06 01 01F04B54 9C 35
Normal capabilities:       CA 0B 06 04 01F04B54 080005BFFE3F AE 35
EnterFirmwareUpdate:       CA 05 06 00 05F04B54 9F 35
Drained before handoff:    CA 05 06 03 05F04B54 A2 35
```

## Addressed Normal reads

With capability bit 10, send Request `544BF00F` with `port:u8 subnet:u8
node_mask:u32 block:u16 selector_mask:u8 selector:u8`. Select nodes 1..31
with bits 0..30. An empty bitmap or set padding bit 31 is invalid. For a plain block both
selector bytes are zero. For an indexed block the selector must fit its
mask: for example, `07 03` selects schedule 3 ignoring the other flags in
its first data byte. The gateway sends only a class-1, source-zero
`2D7`, with the entire bitmap and a little-endian u32 selector argument.
The request cannot send an update or change trace, mode or reporting.

An immediate Response:Request repeats the ten request bytes if admitted.
One read fits on each port; an overlap gets BridgeError Busy and no terminal
event of its own. A busy port or silent peer does not block the host's other
tRPC commands. Queued settings take priority over reads; admission does not
guarantee the line becomes available before the ten-second gateway deadline.

Each distinct matching node produces one Report on the same method, via the
control FIFO independently of trace and report subscriptions. Its body is
`port:u8 status:u8 tx:u8 gateway_ms:u32 native_header_and_payload`.
Status 4 means more nodes remain; 0 includes the last frame and completes
the read. All parts carry the same actual transmit outcome. The gateway waits
up to ten seconds to acquire the line, then ten seconds for each next distinct
peer. Duplicates, including a change to the header's node flag, do not extend it.
A failed terminal has exactly three bytes, `port:u8 status:u8 tx:u8`:
1 expired (earlier parts still valid), 2 TX pin unavailable, 3 link fault,
5 control FIFO full (evidence lost, not a silent peer). Every admitted
request has exactly one terminal. No per-node completion packet is needed.
No response packet or temperature is synthesized. An ACK or
missing ACK by itself is not decisive: after transmission the receiver waits
for a valid on-time `2E7` from that subnet/node, with the requested block,
an intelligible support mask and, if indexed, the supported selector.
Header flags, partial supported data and extension bytes are returned intact.
This is fresh peer evidence, not proof the read caused the announcement.

No host token is needed. A port's terminal report is enqueued before a
new read on that port can be accepted. Arm the waiter at its own admission
in UART order, not when a host coroutine resumes. After a lost or cancelled
admission, an inline capabilities request fences earlier acceptance replies;
it does not cancel an accepted read. Raw mode and ROM handoff cannot abandon
an outstanding read. Timeouts never cause a retry after a completed frame.

## Guarded block edits

When feature bit 10 is present, send **Update** `544BF011` with
`port:u8 subnet:u8 node:u8 block:u16 selector_mask:u8 selector:u8`,
always exactly one node (1..31), followed by `support:u8 old_len:u8
old_fields[old_len] new_fields[remaining]`. Fields are positional. Use the
support mask and all old bytes from the addressed peer, and a documented
[block writer](tn4-blocks.md). The gateway rejects read-only blocks, wrong
lengths or selectors, changes to unsupported bytes, and no-op proposals.
Block 0F can extend five old bytes with its prescribed zero. A supported
sixth byte must be copied exactly; an unsupported nonzero sixth byte
rejects the edit. Block 2E can have three or four words. Block 5A permits
only a runtime reset to zero.

Response:Update echoes the request on admission. The port shares its slot
and deadline with Normal reads. For [display units](tn4-blocks.md#display-units)
(`14`) and the [654 timers](tn4-frames.md#addressed-snowmelt-blocks)
(`74/75/79`), the gateway first sends an addressed block-zero read.
The peer on that port/subnet/node must report all three product bytes
and both J bytes (mask includes `1F`); no Z byte or cached identity is
needed. A disallowed model or reported access level, an incomplete model
reply, or a later conflicting product/J before the write cancels the
edit. These checks do not change the host request or restart the deadline.

For the setting itself the gateway sends an addressed `2D7`,
waits for a fresh matching `2E7`, and compares the support mask and **every
baseline byte**, including siblings the user did not edit. A mismatch, even
one observed while waiting to acquire the line for the update, retires the
transaction without writing. A competing block update to the same destination,
block and indexed instance after the guard request and before the first write
bit also ends the edit as baseline changed. This includes another local send,
such as a 485 host submission, as soon as its transmission starts. Local
traffic can invalidate a baseline but cannot supply one. A valid TakingAddress on that port cancels
an unsent edit if either address matches its target, regardless of which
devices are in the stock inventory. An exact match permits one class-1, source-zero
`2DF` addressed to that node. Unlike a read, a write that loses arbitration
is **not** retried. Once the write is driving the line, its actual completion
is reported even if the admission deadline elapses. This is not a lock on the
remote device: a physical edit can still race the final transmission.

The one terminal Report is `port:u8 end:u8 guard_tx:u8 update_tx:u8`.
End 0 means update attempted (not applied), 1 baseline changed or model guard
not satisfied, 2 expired before the update, 3 guard transmission failed,
4 update TX pin unavailable, 5 target address changed.
For an edit requiring identification, `guard_tx` describes the most recent
guard transmission (identity or setting read). TX: 00 ACK, 01 no ACK,
02 arbitration lost, 03 echo mismatch, 04 bad end, 05 missed timing,
FE pin unavailable, FF no completed attempt. For ends 1,
2, 3 and 5, update_tx is FF. End 5 can precede the guard transmission.
Admission, a link ACK, and the guard's matching
report **are not write confirmation**. After a possibly delivered update,
start a separate NormalBlockRead and compare the edited fields. Do not
automatically resubmit an edit after a host timeout.

## Normal subnet discovery

With feature bit 12, Request `544BF013` takes `port:u8 subnet:u8`. An
accepted request echoes the pair and shares the per-port Normal operation
slot. It attempts one native block 00 request from the gateway with a
31-node bitmap (`FF FF FF 7F`) and a four-byte zero argument. Its terminal
Report is `port:u8 outcome:u8` using the same link outcomes as NormalAnnounce,
including arbitration loss, unavailable pin and expired without transmission.
It does not wait for absent nodes, retry or change link ACK, reporting, or
bridge mode. Busy rejects a second operation on the occupied port.

Subscribe to Normal trace before requesting discovery. Learn devices from
peer RX, not the link outcome: a link ACK identifies no individual responder,
and responses can arrive before or after the terminal Report. For a control
channel copy of individual peer replies use NormalBlockRead instead.

## Normal announcements

With feature bit 9, **Update** `544BF012` takes `port:u8 id:u16le data...`.
There is no all-port selector. The gateway builds the header, source 0/0:

| Native ID | Data | Priority |
| --- | --- | --- |
| 010 ZoneSynchAdjustment | Cycle 0/1, purge 0/1, target 0..2. | 0 |
| 21F SetpointRemoteEnable | Group 1..12, enable 0/1. This is not addressed to a single appliance. | 0 |
| 2FF SceneReport | Scene 0..7 and a little-endian duration in minutes. | 0 |
| 31F RealTimeClockReport | Five [standard-time fields](gateway-traffic.md#clock-representation), optionally followed by the DST-mode byte. | 0 |
| 3DF NetworkInitRequest | Empty. No inventory or other application reply implied. | 1 |

Response:Update echoes the complete admitted request. A competing extension
operation on that port is rejected as Busy; it cannot replace the announcement.
Other ports continue independently. No receive observation completes the send.
Exactly one terminal Report `port:u8 tx:u8` follows admission: 00 link ACK,
01 no ACK, 02 arbitration lost, 03 echo mismatch, 04 bad end, 05 missed
timing, FE no TX pin, FF expired **before** starting. A send can wait ten
seconds for the line. An attempt that has started finishes; even arbitration
loss is not retried. A host timeout has unknown outcome and is not equivalent
to FF.

These sends use the Normal link driver, counters and optional broadcast TX
trace. They do not change modes or reporting and never manufacture a group,
zone or thermostat state report. The stock tHA group and DateTime methods
retain their distinct all-port behavior.

## Normal stage commands

With feature bit 15, **Update** `544BF015` takes
`port:u8 id:u16le subnet:u8 stage_level:u8 nodes:u24le`, exactly eight
bytes. The seven IDs are `35F` (staged heat demand request), `397/39F`
(end/start purge), `3A7/3B7` (start/end override on), and `3BF/3AF`
(start/end override off). The subnet is native, not the physical port
or a decimal tHA address. Bit 7 selects the stage and bits 6:0 carry
the raw output level. Bits 0 through 23 of the nonzero node mask select
nodes 1 through 24. Zero selection, extra bytes, and other message IDs
are rejected.

The admitted Update echoes the exact request. The gateway uses source
0/0 and class 0, and shares the one-operation-per-port slot with reads,
edits, discovery and announcements. Its terminal Report and ten-second
send window use the [announcement outcome rules](#normal-announcements),
including one attempt without an arbitration retry. The stage command
does not change modes, reporting, or the gateway's cached plant state.
A link ACK cannot identify which selected nodes received the message or
confirm that any output changed; a subsequent `367` is independent
equipment telemetry, not the terminal for this operation.

## Normal service frames

With feature bit 16, **Update** `544BF016` takes `port:u8 body...`. The
body is the complete four-byte native header followed by exactly one of
these payloads, using the header's declared payload length:

| Native ID | Exact base payload |
| --- | --- |
| 287 CalibrationMode | Mode u8. |
| 33F CycleLengthRequest | Air-group ID u8, requested cycle length u8. |
| 357 MixingModuleUpdate | Packed flags and target high bits u8, target low bits u8, pump output u8. |
| 387 NetworkTestTime | Additional time u16le. |
| 38F NetworkTestMode | Mode u8, expected duration u16le. |

The gateway preserves the supplied source address and priority. They
describe the sender, not a destination. For 33F the group ID is not a node
address, and the requested length stays in wire units. The method does not
discover eligible receivers, interpret timer units, or send on connection.
It rejects unknown IDs, wrong lengths and extensions. In
particular the optional mixing tail is not a known Normal-mode layout;
use explicitly selected Raw mode to transport an exact captured body
with that tail unchanged.

Response:Update echoes the admitted request. The operation owns the
same per-port slot as [Normal stage commands](#normal-stage-commands)
and has the same expiry, single-attempt and terminal Report rules. The
trace origin is 5. A result is link evidence only; neither a link ACK
nor the transmit trace confirms an appliance changed its behavior.

## Normal status reads

Request `544BF010` takes `port:u8 filter:u8 subnet:u8 node:u8 id:u16 args...`.
Filter 0 requires zero subnet/node and follows the first matching peer; filter
1 selects the specified native subnet and five-bit node, including node zero.
The filter selects the **reporter**, not the I/O payload address or snowmelt
zone number. Admission echoes the complete request. Block and status reads
share one slot per physical port. Background probes on that port wait;
normal settings, other ports and host requests keep running. No trace
subscription is required.

The gateway sends a class-zero, source-zero read once it wins arbitration.
It has ten seconds from admission to acquire the line. A completed
transmission starts a fresh ten-second reply window. For multipart replies,
a newly covered requested key or discovered channel extends that window
by ten seconds. Duplicate parts, conflicting counts and unrelated frames
do not extend it. A 553 can spread all six distinct channel replies across
roughly ten seconds even on a line where the request sent promptly.
Only the following request IDs and argument shapes are admitted (IDs in hex):

| Request / report | Arguments | Matching evidence |
| --- | --- | --- |
| 011 / 010, 307 / 30F, 317 / 31F, 327 / 32F, 3F7 / 3FF | empty | Zone sync, warm weather shutdown, clock, outdoor, or master report, respectively. A header-only MasterPresent establishes presence but not topology. |
| 200 / 200 | 01 | Access status with the request bit clear; never echoes or changes access. |
| 322 / 323 | subnet, one (483) or two (486) little-endian u32 RH selectors | Exact reporter on the selected subnet; all declared sensor bytes present. |
| 1F4 / 1F3 | I/O subnet, I/O node, channel | All three payload bytes echoed. |
| 1F6 / 1F5 | I/O subnet, I/O node | Distinct channel IDs from one source; changing counts do not establish completion. |
| 17F / 17E | role/number byte, key count, 1..61 ordered keys | Matching role and one-based reporting number; all distinct requested keys, potentially over several reports. |
| 17F / 17E zone scan | `((zone - 1) << 3) \| 7`, `01`, `FF` | Zone-role reports from the configured number; preserve every reported key, including unknown values. |

The zone scan has no advertised total or native terminal frame. New keys
extend the reply window; after ten seconds without a new key, the gateway
returns end 1 if any matching report arrived, or end 2 if none arrived.
End 1 means the bounded observation settled, not that every possible key
was reported. Repeated keys can update a value but cannot keep the read
open indefinitely. The observed 654 sent a 12-frame burst over about
12 seconds. The scan accepts zones 1..12, not sensor-only addresses.

Every accepted query ends with exactly one terminal Report. Before that, each
matching peer frame is a Report with `port 00 gateway_ms:u32 native_frame...`.
The header, lock bit, optional bytes and extensions are unchanged. The terminal
body is `port end tx`: end 1 complete, 2 deadline (retain partial data), 3
control FIFO full (result is unreliable), 4 transmit fault. TX is 00 link ACK,
01 no ACK, 03 echo mismatch, 04 bad end, 05 missed timing, FE no TX pin or FF
no completed attempt. A link ACK alone never completes a query. On FIFO loss
the gateway increments the port's 32-bit native-read-drop counter and reserves
the terminal until the FIFO can accept it; it never silently declares success.

## Traffic counters

Port counters run from boot without a host, a subscription, or a trace mask. They
survive reconnects and mode switches, but not a reset. All counts are
saturating little-endian u32. `counts` below is four such values in order:
valid peer RX, gateway TX with link ACK, gateway TX completed without ACK,
and other failed TX attempts. An arbitration retry counts as another attempt.
TX ACK does not mean the device applied a command.

| Request body | Response body (little endian) |
| --- | --- |
| Empty | Maximum route count and used entries (two u16), membership generation (u32). |
| Port (u8) | Same port, counts, invalid peer RX, valid RX without a directory slot, TX without an attributed slot (three more u32). |
| Index (u16) | Same index, path (port/subnet/node, three u8), counts. Echo only if absent. Indices can move on removal. |
| Path (three u8) | Same path, present (u8, 0 or 1), counts. An unknown path returns zeros without creating an entry. |

An RX path is the valid native header's source with the low five node bits.
Locally transmitted echoes are not received peer frames. Invalid frames are
counted only per bus. A TX path is the destination of a block update or the
sole selected node in a block request, stage heat demand request, purge or
stage override. The stage operations use a 24-node mask, block requests a
31-node mask with one padding bit. Broadcasts, multi-target requests and
messages without a verified native node destination remain in the port totals.
Unsent requests do not count. Walk indices from zero through used minus one;
check membership generation again afterward and restart on a change. Updates
to existing totals do not change generation. A walk is not an atomic sample
of all counters.

Each physical route costs 20 bytes in the [shared pool](block-cache.md).
Maximum count assumes no other arena occupants. Confirmed aliases keep independent
counts. Retiring a [Normal device](presence.md) removes all of its routes.
Raw, TX-only and other unowned rows may be reclaimed for a peer or payload;
a mode change releases Normal ownership without clearing port totals.
A new route can reclaim arena space. Membership generation changes on
removal and insertion; port totals are independent of route eviction.

## Link timing

Capability bit 14 exposes elapsed time measured on the running gateway,
not UART latency or a measure of how long a device takes to reply.
Request `544BF014` with one of these bodies:

| Request body | Response body (little endian) |
| --- | --- |
| Empty | Four u32 microsecond maxima: complete service pass, receive dispatch and housekeeping, foreground line service, UART and host processing including executor yield. |
| Port u8 (0..4) | Same port, then four u32: maximum active half-bit service interval (us), interval at last missed deadline (us), lateness at that deadline (us), uptime at the miss (ms, wraps). |

Maxima are independent high-water marks since boot; they need not be from
the same pass. Intervals exclude waiting for the line before SOF. During
a send, each timer match alternates between sampling the bus and driving
the next bit. The nominal interval is 1,250 us; the interval itself is
not lateness. The sender stops if it reaches a half-bit deadline 625 us
or more late. A delay in the foreground service pass alone need not
cause a missed deadline.
Zero lateness means no missed deadline; the corresponding gap and
timestamp are also zero. Compare the timestamp with the port's
`TX_MISSED_TIMING` error counter. The measurements do not change the
physical timing tolerance, clear error counters, or affect reporting.

## Raw records

Select Raw with `SetBridgeMode` while using the current framing. The
gateway sends queued records and the positive reply in the old framing.
That reply is the boundary: the next frame uses the new framing. Wait for
the reply before sending in the new framing. Busy and invalid replies
leave the existing mode unchanged. Switching between Normal and Raw clears
the Normal inventory. `BridgeCapabilities` is usable on reconnect in either
framing because its request and reply headers contain no escaped bytes.

TPCK type 01 carries native records. Service and port occupy one byte each;
port values 0 through 4 are 482 physical port indices. Multibyte metadata
is little endian. The native body is the four-byte big-endian tN4 header
followed by the payload length specified in its low six bits.

| Service | Direction | Fields after port |
| --- | --- | --- |
| 00 Native (RX) | Gateway to host | Gateway uptime in ms (u32, wraps), then native body. With extensions, one RX flags byte follows the body. Acknowledged and unacknowledged link-valid frames, including a valid local echo, are forwarded. |
| 00 Native (Send) | Host to gateway | Zero timestamp (u32), then native body including source. Gateway supplies the wire CRC, stuffing and trailer. |

For example, port 3 plus native body `12 30 00 00` encodes as
`CA 0A 01 00 03 00 00 00 00 12 30 00 00 50 35` on UART. Normal
mode does not accept native sends.

**485 base Raw (`01 00`).** The 485 J1237G host software uses the literal
TPCK header and the service-00 layout above. Its ordinary all-ports send
uses selector `3F`; on the 482 this stages a single attempt on each of the
five ports. If any port already has a pending operation or cannot accept
the frame, none are queued. Invalid or busy sends are ignored without a
reply. There are no unsolicited 482 extension records in this profile.
The 485 host also recognizes a service-01 NAK, but its MCU's NAK behavior,
receive port numbering and timestamp units have not been confirmed. The
482 retains its own port numbering and millisecond uptime and does not
implement private 485 tRPC calls.

**Raw with extensions (`01 01`).** The host selects a single physical
port per Send; selector `3F` is not accepted in this profile. The native
body and TPCK framing stay the same. RX appends flags: bit 0 indicates a
link ACK, bit 1 an early start, and bit 2 the gateway receiving its own
transmission. A local echo is trace evidence only, never a peer observation
or application readback. A peer that wins arbitration is not an echo.
Normal trace excludes local echoes; base Raw has no flags. The native
header's length identifies the end of the body, so it never includes the
flags. This reports what the receiver observed without enabling link ACK.
These additional records are gateway-to-host only:

| Service | Name | Fields after port |
| --- | --- | --- |
| 02 | TxResult | Status 0: sent and link-acknowledged, no extra byte. Status 1: rejected before send, one reason byte (1 invalid body or nonzero timestamp, 2 pin unavailable, 4 local ACK active). Status 2: attempted, one reason byte (1 no ACK, 2 arbitration lost, 3 echo mismatch, 4 bad end, 5 missed timing). |
| 03 | PortError | Reason u8: 1 send in progress on this port, 2 invalid port. This is not the terminal result of an outstanding send. |
| 04 | RxInvalid | Gateway uptime in ms u32, reason u8 (1 stuffing, 2 CRC, 3 CRC delimiter, 4 bad end without a position, 0x40..0x4F trailer fault), bit count u16, captured destuffed bits starting with SOF, MSB first, zero pad in last byte. Not a device update. |
| 05 Gap | Affected port mask u8 and total dropped records u32 little endian, as in Normal trace. Emitted only with extensions. |

Raw loss notices follow retained captures and precede later captures, transmit results and the mode-exit acknowledgement. A full UART queue drops incoming observations, never an older retained frame. The port counters distinguish valid from invalid drops. An early-start frame is useful diagnostic evidence, not a device-state or readback confirmation.

There is at most one outstanding send per port. Wait for its terminal
TxResult before submitting another on the same port. Other ports can
progress independently. There are no implicit retries, replacements,
flushes or send deadlines. A host read timeout does not establish whether
a frame was sent. Even a link ACK needs an application-level report or
readback to confirm that a setting changed.

On the same port, a peer frame received while the send is still waiting
for the bus appears before TxResult. It remains valid capture data, but
cannot answer that request. For a completed transmission the gateway
queues TxResult before a subsequent peer reply. Arm the application
collector at that wire record (ACK or no ACK), not when the sending
coroutine gets CPU time. A single serial read may contain both records.
This orders observations; the native bus does not tag a solicited reply.

## Shared diagnostic subscriptions

NormalTrace and ErrorReporting have one mask each per gateway. A one-byte
Update replaces the mask unless bit 7 is set. With bit 7 set, the gateway
atomically adds the nonempty selection to the current mask. For example,
adding port 1 (`82`) while port 0 is active leaves both active (`03`).
Both operations echo the exact request byte as an ordering boundary.
Request returns the effective mask without bit 7. Unsupported selections
are rejected without changing the mask, including port 4 on a 485.

On a shared UART, add only the required sources, filter records locally,
and leave the selection intact on disconnect. Replacing or clearing a
mask is gateway-wide. [Coordinate with peers](#shared-uart-clients) first.

## Normal-mode trace

This is a tap on Normal traffic, not a third operating mode. The gateway
continues discovery, ACKs, reads, writes, retries and tRPC reporting.
Enabling trace does not change reporting, reset inventory or permit raw
Send. It is off at boot and on entry to Raw. A serial disconnect is not
detectable; an independent host can always clear the trace mask in Normal.

TPCK type D0 is gateway-to-host only. For 00, 01 and 04 the prefix is
event u8, port u8, gateway uptime in ms u32 (little endian, wraps). RX
and invalid capture have the same payload layout as extended Raw. Valid
native bodies start immediately after the timestamp in both modes.
Event 05 has no timestamp.

| Event | Data | Meaning |
| --- | --- | --- |
| 00 Rx | Complete native body, flags u8 | Peer frame; bit 0 means link ACK observed, bit 1 early start (not passed to the Normal inventory). Gateway TX echo is excluded. |
| 01 Tx | Intended native body, origin u8, outcome u8 | One gateway attempt at completion, including an arbitration loss before a retry. Origins: 0 setting transaction, 1 broadcast, 2 line discovery, 3 explicit read or block acquisition/repair, 4 explicit stage command, 5 explicit service frame, 6 stock 485 host, 7 autonomous status/block verification sweep, 255 origin unavailable. Outcome 0 link ACK, 1 no ACK, 2 arbitration lost, 3 echo mismatch, 4 bad end, 5 missed timing. A failed attempt need not have put the complete body on the bus. |
| 04 RxInvalid | reason u8, bit count u16, captured bits | Same reason and bit packing as Raw RxInvalid. Not a valid peer update. |
| 05 Gap | affected port mask u8, dropped record count u32 little endian | One or more earlier trace records were dropped. The count is a total across the indicated ports; directions and individual counts are unknown. |

For RxInvalid in either mode, reasons `40..4F` hex identify an unexpected
dominant sample after a valid CRC and CRC delimiter. Bit 3 records the
sampled ACK slot (one means dominant, possibly driven by this gateway).
Bits 2:0 give the first failing position: 0 for the ACK delimiter, 1..7
for the corresponding EOF bit. The captured bits still end at the CRC.
These faults increment the same bad-end counter. Neither the ACK sample
nor the captured header establishes a valid peer message.

Trace records preserve observation order with respect to each other.
Host replies and reports may overtake unstarted trace records; use the
gateway timestamps for native timing, not UART arrival time. Trace mask
replies delimit the capture: queued older records precede the reply.
With feature bit 13, the terminal Report of each Normal native operation
(block read, status read, guarded edit, announcement, discovery, stage
command or service frame) follows all earlier subscribed trace records
or their gap notices. Multipart progress and ordinary tHA replies need
not wait. A host can consume trace
through completion before reconciling a read with moves, writes and gaps.
This is a UART ordering guarantee, not a promise that a peer will answer
or that a future report belongs to the operation.

NormalOperations (feature bit 24) reads the same slots used for admission.
A bit stays set from acceptance until the terminal report is queued. An
idle reply cannot overtake that terminal. Background discovery, ordinary
gateway traffic and the separate NormalIdentity queue do not own these
slots. After a missing terminal, an idle sample lets an observer resume
other work. It never proves success, reserves the port, or authorizes
repeating a write. The query itself sends nothing on tN4.

Normal trace has ten slots shared by the five ports, separate from control
and Raw send-result capacity. An empty queue can absorb two records on
every port without any UART progress. A full queue drops new trace records,
increments the affected port's lifetime drop counter and leaves Normal
operations running. A gap notice follows the last retained native record
and precedes the next retained native record or trace-mask reply, including
when traffic stops. For example, `05 05 03 00 00 00 00 00 00 00` means
three lost records across ports 0 and 2. The notice itself is not a drop.
Do not infer continued device identity across a gap. The mask and counter
reply still supplies independent lifetime totals per port. Counters do
not include Raw-mode drops. Restrict the
port mask or use a higher negotiated baud on busy installations.

## Error reporting

Independent of stock reporting, Normal trace, Raw capture and the ACK mask.
Off at boot; switching between Normal and Raw leaves the selection intact.
There is no subscription in ROM ISP. A disconnected host cannot clear its
selection; a subsequent host can read or replace it without switching modes.

- Request with no body: returns the one-byte source mask. Update with one
  byte: replace or add as described in [shared diagnostic subscriptions](#shared-diagnostic-subscriptions). Bits 0..4 select physical ports; bit 5
  selects the gateway itself. Zero stops reports; reserved bits are rejected.
- Request with two bytes, source and reason: returns that counter, even
  when disabled. An invalid source/reason combination is rejected.
- Response to a counter read and unsolicited Report (service 02) use
  identical bodies: source u8, reason u8, last observation uptime in ms u32,
  lifetime count u32. A zero count means never observed. The timestamp wraps.

| Source | Reason codes (hex) |
| --- | --- |
| Port 0..4: receive | 01 stuffing, 02 CRC, 03 CRC delimiter, 04 bad end, 05 valid frame without link ACK (can include own echo), 06 early start, 07 onset of stuck dominant, 08 local link response drive fault |
| Port 0..4: transmit | 09 no ACK, 0A arbitration lost, 0B echo mismatch, 0C bad end, 0D missed timing, 0E pin unavailable |
| Port 0..4: output loss | 0F Raw valid record dropped, 10 Raw invalid record dropped, 11 Normal trace dropped, 12 Normal block or status part dropped. The first three match PortDrops and NormalTrace. |
| Port 0..4: capture loss | 13 receive buffer overrun. The interrupt handler retained the previous frame or invalid capture. Counts overrun incidents, not the number of lost frames. |
| Gateway (5) | 80 UART overrun, 81 parity, 82 framing, 83 break, 84 TPCK checksum, 85 TPCK framing, 86 new SOF interrupting a partial packet, 87 pending address-change notice evicted, 88 UART output record could not be queued |

Counters start at boot, not at subscription. Enabling does not replay old
events. While enabled, repeats of a source/reason can share a single report
with the latest timestamp and total. Change the mask to zero to stop the
stream; already queued reports precede the acknowledgement. This is not a
frame log: diagnostics yield to normal traffic. Use trace or Raw capture
for frame bytes. Neither no ACK nor arbitration loss alone proves a fault.
TX totals count physical attempts, not host commands. UART counters count
hardware flag assertions, not the number of missing bytes (see the UART0
line status register in [NXP UM10139](https://www.nxp.com/docs/en/user-guide/UM10139.pdf)).
