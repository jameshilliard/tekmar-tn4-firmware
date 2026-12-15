# Native tN4 frame reference

Use this reference to interpret native tN4 bus frames.
The [UART interface](interfaces.md#stream-decoded-frames) transports these
frames. The stock 482's TPCK/tRPC methods are a different protocol: for
example, native `0x31f` is a remote clock report, not a request to read the
482's clock.

The catalog below covers the 62 message IDs registered in the 483 SW 11
`message_types.rb` and `message_types_in.rb` registries. The [host
decoder](https://github.com/jameshilliard/tekmar-tn4/blob/master/src/tekmar_tn4/protocol/tn4/payloads/__init__.py) recognizes all 62. A registration is evidence
of a message layout, not evidence that a particular model sends it. The
bridge captures other IDs and preserves their payloads. This is not a vendor
specification or an assertion that no other tN4 IDs exist.

## From a bus edge to a frame

For timing, stuffing, header fields, arbitration, CRC, ACK and a worked
capture, see [field-bus framing](tn4-link.md). For the distinction between
the host and field links, start with the [protocol layers](protocol.md).

## Payload notation

For the distinction between an air-group operating target, the configured
heat/cool table, and an inhibited or inactive channel, see
[live room setpoints](normal-mode.md#bus-compatibility). Raw capture
retains both channel bytes regardless of eligibility.

Offsets below start at the first byte **after** the header. A word (`u16`)
or double word (`u32`) is little-endian unless stated otherwise. Within a
byte, bit 0 is the least significant bit; `b[5:2]` includes both endpoints.
Lengths describe known fields, not a reason to discard extensions.

- **E** is an 8-bit temperature: Fahrenheit = `32 + 0.9 * raw`; `ff` is
  unavailable. **H** is a 16-bit temperature: Fahrenheit = `(raw - 850)/10`.
  The host preserves `4000`, `8000`, `c000` and `ffff` as unavailable H
  codes, and leaves zero raw rather than declaring an inactive field measured.
- **Setback codes:** 0 Wake, 1 Unoccupied (four-event), 2 Occupied
  (four-event), 3 Sleep, 4 Occupied (two-event), 5 Unoccupied (two-event),
  6 Away, 7 unknown. These are not the two-bit state fields in `0x2f7`.
- A **water subnet** byte encodes bus in bits 2:0, control in bits 7:3.
  This bus field is not the physical UART capture port.
- A short known layout yields `truncated`; unconsumed bytes in a known
  layout yield `extension_hex`. Unrecognized IDs retain the whole body.

## Decoded message IDs

| ID | Name | Payload layout |
| --- | --- | --- |
| `0x17e` | SnowmeltZoneStatus | Byte 0: source type [2:0], source ID [7:3]. Byte 1: count N. Then N ordered triples: key, low byte, high byte. Repeated keys are not collapsed. See key table below. |
| `0x1f2` | IOChangeReport | Subnet, node, channel, type (one byte each), then value u16. Channel type determines interpretation. |
| `0x22f` | SetpointStatus | Byte 0: enabled [0], setback [3:1], optimum start [5:4], priority [7:6]. Byte 1: actuator [1:0], demand [2], heat/cool [3], operating mode [5:4], thermostat priority [7:6]. Offsets 2/4/6: little-endian target, temp1 and temp2 words. No units or application selector in the frame. Byte 8: auxiliary relay [1:0], requested enable [3:2], actual enable [5:4], reserved [7:6]. Bytes 9/10: status excuse codes. Optional byte 11 carries a variable output percentage; retain the raw value when it is outside the usual percentage range. Further bytes are extensions. |
| `0x23f` | DHWStatus | Byte 0 as in SetpointStatus. Byte 1: actuator [1:0], demand [2], heat/cool [4:3], operating mode [7:5]. Bytes 2/3: target and tank (E). |
| `0x24f` | PlantOutputStatus | Byte 0: device count [3:0], device ID [7:4]. Byte 1: subtype. Remaining bytes use the subtype layouts below. |
| `0x2d7` | BlockRequest | Block ID u16, destination subnet, target nodes u32 bitmap. The 483 optionally appends a u32 argument. An alternate request form appends one selector byte for blocks 8B..92 and 98, or one selector plus a reserved byte for 43/44. Unindexed requests may append a single zero. Do not zero-extend unidentified short tails into a u32. An empty bitmap selects no node. |
| `0x2df` | BlockUpdate | Destination subnet, node byte (node [4:0], flags [7:5]), block ID u16, then block data. Blocks 5 (heat) and 6 (cool) carry all five E values in order: Wake, Unoccupied, Occupied, Sleep, Away. No support mask here. |
| `0x2e7` | BlockReport | Block ID u16, support mask u8, then block data. Bit 0 means logical byte 1. See the alignment rules below; do not treat every body as compact. |
| `0x31f` | RealTimeClockReport | Minute; weekday [2:0] and hour [7:3]; zero-based month [3:0], DST [4], padding [7:5]; zero-based day; year since 2000. Optional sixth byte: DST mode. Full date byte FF means date unsupported. See [clock interpretation](gateway-traffic.md#clock-representation). |
| `0x32f` | OutdoorTemperatureReport | Outdoor H at offset 0. J1196J sends two copies (0x3dd8) and consumes the first (0x3e38). The host keeps the optional second word and reports whether they match. |
| `0x337` | MaximumBoilerPercent | One maximum-value byte. |
| `0x33f` | CycleLengthRequest | Air group ID, requested cycle length. |
| `0x367` | StageHeatDemand | Water subnet; stage [0], override [2:1], first [3], setpoint [4], DHW [5], priority [7:6]; pump delay [5:0], pump not required [6], output on [7]. Target H follows only if output on. |
| `0x36f` | AirGroupMemberStatus | Byte 0: group [4:0], cool vs heat [5], master-report request [6]. Byte 1: enabled [0], demand [1], schedule [4:2], optimum start [6:5], weather shutdown [7]. Offset 2: target E. Offset 3: local H. Byte 5: output 1 [1:0], output 2 [3:2]. Offset 6: remote H. |
| `0x3c7` | RelayStatusHeartbeat | One water subnet byte. |
| `0x3cf` | MasterStatus | Supply H, return H, then u16 with target [12:0] and heat/cool mode [15:13]. Bytes 6/7: loop and pump percentages. Byte 8: setback [2:0], weather shutdown [3], on max [4], on min [5], output limited [6]. Optional DHW supply H at offset 9. |
| `0x3d7` | NetworkError | Error code, then instance [5:0] and priority [7:6]. See [network faults](#network-faults). |
| `0x3df` | NetworkInitRequest | Empty discovery announcement. [No matched status reply](#discovery-and-delayed-status). |
| `0x3f7` | MasterQuery | Empty request for `3FF` presence/topology, not `3CF` measurements. |

### Output and demand codes

The 486 assigns two-bit outputs on 36F, 377 and fan outputs on 25F
as 0 off, 1 on, 2 disabled, 3 unavailable. A 532 with only stage 1
reported output 2 disabled; on a 553 with two stages, output 2 off/on
matched 0/100 in the second heat slot. The optimum field is 0 none,
1 stop, 2 start. These are operating states, not setup controls.
On 367 the override is 0 none, 1 off, 2 on, 3 purge and priority is
0 none, 1 low, 2 high, 3 maximum. Slab status 26F has 0 off, 1 minimum,
2 maximum and 3 overheated.

### Block reports

Thermostat mode is the supported first byte of block `0003`, not a
heat/cool bit in an air-group report. In 483 SW 11 the native codes are
0 Off, 1 Heat, 2 Auto, 3 Cool, 4 Vent, 5 Humidity, 6 Emergency and
7 Backup. This is a native vocabulary, not an extension of stock tHA's
ModeSetting command. The 483 names more modes than it offers in its remote
selector. It checks cooling stages (block `0004`) and enabled heat pumps
(`0097`) for Auto/Cool, offers Vent for 530/540, Emergency for 557 or a
heat-pump-enabled 553, and omits Off for 527/537. A 538 at revision G or
later has no remote mode adjustment. Do not offer an installation-dependent
choice just because its block appears in a model's catalog.

A `36f` member reports one operating channel; a `377` master reports
both independently. In each channel the enable bit and the demand bit
are distinct. Keep both, including simultaneous heat/cool indications;
neither confirms the user's mode selection. A changed operating channel
can prompt an addressed read of block `0003`. A `2df` setting update is
also only a request: the device's subsequent `2e7` report is the evidence.

In `36F`, byte 0 bit 6 lets a **member** ask for a **master** report
(`377`). It does not ask a thermostat to send `36F`. The 483 and 485
agree on the flag. On 532 J1234 and 553 J1222/J1336 with group zero,
member reports arrived about once a minute with this bit clear. For a
room temperature or output reading, use an [addressed block
read](tn4-blocks.md#comparing-blocks-with-air-group-status) instead.

**Thermostat targets and outputs.** Blocks `0005/0006/0007/0009/A4/A5`
have separate Wake, Unoccupied, Occupied, Sleep and Away bytes. Block 7
adds a floor maximum, not another setback. Only supported positions are
settings. Heat, cool and floor use degE. Block 9 is a ventilation
requirement, not fan speed: zero means Auto. The J1196J block handler
copies its bytes unchanged to FanPercent; [tekmar's FanPercent specification](https://www.watts.com/our-story/brands/tekmar/tha)
uses steps of 10% for models 544/545/546 and 1% otherwise. Block 8's fan
setup is separate: SW 11 accepts a stage assigned fan 1 or 2, or enabled
ventilation, except that ventilation on both fans is off for a two-speed
fan. An absent setup byte is not a disabled fan.

`25F` carries two two-bit output states and duct/coil words, not a percent.
In `26F`, J1196J at `0x6214` uses the full status octet: only 0 and 1
carry a primary floor target. Other values are alternate targets. The
measured floor word is independent. In `323`, the control RH, optional
current humidify/dehumidify targets and raw sensor bytes are distinct.
The sensor count determines the target offsets. Dew point is in degH:
Fahrenheit is `(raw - 850) / 10`.

| Payload offset | Field |
| --- | --- |
| 0 | Number of external-sensor bytes, N (not the number of targets). |
| 1 | Flags. Individual bit meanings are unresolved. |
| 2 | Control relative humidity. Values 0..100 are percent RH. |
| 3..4 | Dew point, little-endian degH. Preserve the raw word when no temperature is available. |
| 5 | Internal humidity sensor, raw byte; distinct from the control value. |
| `[6, 6+N)` | External-sensor bytes. Preserve their order. The older indexed reader overlaps the final sensor with the first target; zero alone does not establish an absent sensor. |
| 6+N, 7+N | Current humidify and dehumidify targets, respectively, if present; 0..100 are percentages. |

An incomplete prefix or declared sensor region is truncated. Missing targets
are not zero targets; any bytes following both targets are an unknown extension.
`A3` enables each actuator separately; `A4/A5` are its **stored**
setback tables. Neither a humidity measurement nor the current targets
establish that an actuator is configured or that a stored slot changed.

The [addressed block catalog](tn4-blocks.md) covers the 166 block IDs in
the 483 SW 11 registry, including plant, pump and heat-pump diagnostics.

Physical thermostat reports can retain the **positions** of unsupported
bytes through the last supported byte. For example, with mask `80` and
eight data bytes, the reported value is byte 8, not byte 1. This also
agrees with J1196J's fixed offsets in its block-report handler. An
unsupported byte is not a setting, even if its placeholder is nonzero.

The decoder uses positional offsets if the data reach the highest set
bit. It also accepts exact compact data (one byte per set bit, in
ascending order). Shorter than the supported count is truncated. A
length between that count and the positional span is ambiguous and
retained without assigning values. Extra bytes beyond a positional
layout are preserved. A zero mask conveys no supported value.

Block 0 identifies a product: bytes 1..3 form the little-endian product
number, bytes 4..5 the J number, byte 6 the Z number and byte 7 the
maximum tN4 version. Only complete, supported fields are interpreted.

| Block | Positional bytes (in wire order) |
| --- | --- |
| 0003 | Operating mode, heating cycles per hour, air-group ID. |
| 0005, 0006 | Heat or cool targets: Wake, Unoccupied, Occupied, Sleep, Away (degE). |
| 0007 | The same five floor targets, followed by the floor maximum (degE). |
| 0009 | Five ventilation targets in the same order; the wire scale depends on the thermostat model. |
| 000D | Onboard sensor configuration, then external sensor configurations 1 through 4. Zero is off; 2 is floor. |
| 0026 | Setpoint application mode, mode configuration, run mode configuration, relay 2 sampling/start/duration, setpoint-enable address, outdoor temperature enable. |
| 0028, 002A, 002C, 002E, 0030 | Setpoint, hot tub, DHW, floor and pool targets respectively. Four little-endian degH words: wake/occupied, unoccupied/sleep, away, maximum. Some floor controls omit the last word. Both bytes of a word must be supported to decode it. |
| 0029, 002B, 002D, 002F, 0031 | Secondary tables for the same applications: wake and sleep as two little-endian degH words. These are not the tables used by tHA SetpointDevice. |
| 00A3 | Humidification mode setup, dehumidification mode setup. |
| 00A4, 00A5 | Five humidification or dehumidification percentage targets in setback order. tHA exposes only the first; the native blocks contain all five. |

These layouts come from the 483 block types, the J1196J block-report and
block-update handlers, and the 485 J1237G reader where noted. Reports
include a support mask; updates do not.

### Addressed snowmelt blocks

These are native block IDs for `2D7` requests, `2E7` reports and `2DF`
updates, **not** keys for a `17F` zone query or group IDs for a `21F`
enable command. Identify the device from block 0: the 483 catalog maps
tektra product 105801 / J1226 to model 654. Its model-specific support
table lists all blocks below **except 00CD**, which is in the general
registry. Use each device's reported mask, not the catalog, as evidence
of a value. Addressed reads from a physical 654 returned **all 32** of
these blocks, including 00CD: selector zero returned a three-byte report
with support mask 07, relay ID and a little-endian cycle count. The model
table is not an upper bound on device capabilities. The test used
selector zero on indexed blocks and did not change settings.

| Block (hex) | Data bytes, in order |
| --- | --- |
| 0071, 0072, 0078 | Melt, idle, storm slab targets respectively: one degH u16. Idle and Storm encode Off as zero; Melt has no Off setting. |
| 0073 | Water sensitivity u8. |
| 0074, 0075, 0079 | Manual melt run time, additional melt time, storm run time, respectively: u16 minutes. |
| 0076, 0077 | Cold-weather cutoff and warm-weather shutdown target, respectively: raw u16. |
| 007A, 007B | Sensor ID u8 and configuration u8: snow/ice sensor type or slab sensor selection. |
| 007C, 007D | Slab protection u8; maximum melt time u16 in **hours**. |
| 00C0..00C4 | One u8 per block: zone ID, sensor ID, melt group, storm group, tracked zone. |
| 00C5 | Sensor ID u8, melt start type u8. |
| 00C6..00CB | Sensor ID u8 and raw u16: slab high/low, supply high/low, return high/low, respectively. |
| 00CC, 00CD | Relay ID u8 and u16 hours or cycles. |
| 00CE, 00CF | Sensor ID u8 and u16 wet or dry level. |
| 00D0 | Application mode u8, application type u8. The 483 names mode values 0..4 PWM, boiler, mixing, electric and sensor-only; the 485 adds boiler plus PWM (5) and boiler plus mixing (6), and labels 7 unsupported. |
| 00D1, 00D2 | Control ID u8 and raw u16 boiler minimum or maximum. |

The 483 sends the eleven-byte request layout with a little-endian u32
argument, zero for unindexed blocks. For 007A/B, 00C5..CF and 00D1/D2,
it selects the sensor, relay or control whose one-byte ID appears first in
the report. ID zero is valid. 00C1 reports the configured sensor ID; it
does not accept a sensor selector. The two bytes of a u16 must both be
supported to interpret it; a single supported byte is kept raw.

The 483's snowmelt adjustment editor writes the two-byte target for
Melt, Idle or Storm. Its UI uses 20 F as a display substitute for Off,
but its encoder sends **0000**, not the degH encoding of 20 F (1050).
Changing a target does not start or stop the system. Read the block
back for confirmation.

The 486 sends `74`, `75` and `79` as plain two-byte addressed updates.
On a **654** (product 105801, J1226), require report support exactly
`03` and exactly two little-endian minute bytes. Both baseline and
proposal must be in the setting's range. The
[654 Set Temp menu, p. 14](https://www.watts.com/dfsmedia/0533dbba17714b1ab581ab07a4cbb521/81803-source/638820695340000000/654-d-03.pdf#page=14)
documents these settings for PWM, boiler, mixing or electric applications:

| Block | Stored duration | Minutes (inclusive) | Additional menu condition |
| --- | --- | --- | --- |
| `74` | Manual melt run time | 30..1440 | None |
| `75` | Extra melting after drying | 0..360 | A 090/094 snow/ice sensor or Track Zone on |
| `79` | Storm run time | 30..1440 | Storm target set to a temperature, not Off |

For example, 360 minutes is `68 01`; 1440 is `A0 05`. Zero in `75`
means no extra minutes, not a command to stop. Neither `74` nor `79`
has a zero/Off value. Do not infer a minimum adjustment step or apply
these ranges to another snowmelt model. Clients check application and
setting eligibility; panel visibility is not a tN4 access-control rule.
A separate readback on a 654 has confirmed an operator's `75` change.
The layout and manual ranges alone are not proof of application of
`74` or `79`, or of writes to counters, sensors or other installer settings.

### System scenes

The 483 SW 11 `MessageQueue#push_scene_change` sends a priority-zero
`0x2FF SceneReport` on all ports. The address in the native header is the
sender, not a target thermostat. The three data bytes are the zero-based
scene ID and a little-endian duration in minutes. For example, at source
0/0 the entire native body for scene 8 is `2f f0 00 03 07 e0 01`.
A Raw host chooses physical ports explicitly and gets a separate link
result for each. There is no per-device scene confirmation in this exchange.

| Display | Wire ID | 483 duration (minutes) | Participating device's response |
| --- | --- | ---: | --- |
| 1 Normal | 0 | 0 | Configurable |
| 2 Away | 1 | 0 | Away |
| 3 Unoccupied | 2 | 0 | Unoccupied |
| 4 | 3 | 0 | Configurable |
| 5 | 4 | 0 | Configurable |
| 6 Temporary Occupied | 5 | 180 | Occupied |
| 7 | 6 | 240 | Configurable |
| 8 | 7 | 480 | Configurable |

The [User Switch 480 manual](https://www.watts.com/dfsmedia/0533dbba17714b1ab581ab07a4cbb521/81552-source/480-u-06.pdf)
describes device participation and the return to the previous permanent
scene on expiry. Listen for `2FF` and retain its source, port and actual
duration. A local transmit echo or link ACK is not a report from a
thermostat. No current-scene query is identified in the 483 registry.
A listener joining mid-scene cannot reconstruct it from a device's
[scene setup](tn4-blocks.md#scene-response-settings) or its current setback.

### Weekly schedules

The 483's `ScheduleEvent` model defines a time byte in ten-minute units
from local midnight: 0 = 00:00, 143 = 23:50, 144 = no event. Other
values have no established time interpretation. There is no timezone
or absolute date. A missing day in a report is not a disabled event.

| Block | Fields in logical slot order |
| --- | --- |
| 000F | Heating schedule ID, cooling schedule ID, cycling rate, daily event configuration, optimum start operation, RTC setback enable. Cycling rates 0..3 correspond to 24-hour, 5-2, 5-1-1 and 7-day. Event configuration 1 = two events (Wake/Sleep); 2 = four. |
| 0010..0013 | One event per block: Wake, Unoccupied, Occupied, Sleep. Seven time bytes; normally Monday through Sunday, with the revision exceptions below. |
| 0037 | Local permanent override: 0..3 Wake/Unoccupied/Occupied/Sleep for four events, 4/5 Occupied/Unoccupied for two events, 6 Away, 7/8 automatic for four/two events. |
| 0038..003B | The same four events for indexed schedules. First byte: schedule ID [2:0], master flag [3], cycling rate [5:4], event configuration [7:6]. Then seven day bytes. |

Block `0037` is separate from the schedule assignment and `2F7` current
and next events. It does not describe a temporary hold's remaining time.
SW 11 catalogs it for 528, 530, 538 and 540. A physical 553 returned a
zero support mask, so it is not a scan candidate for that model. Zero in
a supported field means Wake; an absent byte means unknown. Retain other
codes raw. The 483 references do not establish a writable override for
this block.

In the 483 request queue the optional little-endian u32 BlockRequest
argument selects the secondary schedule ID, including ID zero. A
BlockUpdate carries destination subnet/node, block ID, and the new block
data, **not** a report support mask. Editing one event time requires
preserving the other days and, for indexed schedules, the whole selector
byte. Read the same block back to verify changes; a link ACK is not a
schedule confirmation. Single-schedule setup and all four weekday tables
have been observed in addressed reads; indexed layouts are reference-derived.

**Configuring a table.** A 553 returned a full seven-day Wake row even
with its assignment set to Off. Read the prospective active rows before
changing the assignment or format. Preserve their unedited times; do not
pick a time when a coarser format would merge different values. The
[553](https://www.watts.com/dfsmedia/0533dbba17714b1ab581ab07a4cbb521/42966-source/553-dl-02.pdf#page=18)
and [654](https://www.watts.com/dfsmedia/0533dbba17714b1ab581ab07a4cbb521/81803-source/638820695340000000/654-d-03.pdf#page=17)
menus specify 24-hour and seven-day tables; the 654 schedule is not
available in the 090 sensor-only application.

The [033](https://www.watts.com/dfsmedia/0533dbba17714b1ab581ab07a4cbb521/42653-source/638820696080000000/033-d-06.pdf#page=6)
adds 5-2 and 5-1-1 cycles. For an indexed owner, SW 11 copies the format
to the other rows of that same selector. Preserve all other header bits;
the master bit is observed ownership, not an established remote On/Off
command. Do not take over a competing owner or write another slot. There
is no commit message for a set of blocks. Validate the whole proposal
before writing, check each row independently, and stop on a missing or
different readback. No link ACK establishes that the entire table changed.

**Owner and calendar.** In 483 SW 11 `Schedule::SCHEDULE_TYPES`, a setup
ID of 0 means no schedule, 1 a device's zone schedule, 2..5 master of
system schedule 1..4, 6..9 member of system schedule 1..4, and 10
Unoccupied. A member is not the owner of a second editable copy. On a
033 timer, query selectors 0..3 for system schedules 1..4; the master
bit in the indexed Wake block identifies slots the timer actually owns.
For thermostats with only a heating schedule ID the 483 also uses it for
cooling. Its per-model tables specify an independent cooling ID for 540,
545 and 546; a missing cooling byte on one of these is unknown, not heat.

**Live role changes.** `2F7 ScheduleStatus` identifies a change when the
previous and current two-bit IDs differ or the master bit changes. The
reported ID is zero-based, not a block 000F binding. In particular, losing
mastership does not tell the host whether the device selected a member
schedule, its zone schedule, or None. SW 11 re-reads 000F on an identified
non-timer and requests the event rows when mastership is acquired. Use
confirmed setup to decide which rows to display. For an 033, use the
indexed Wake header (0038) for each affected system instead of 000F.
Different timer slots can be reported by the same physical source.

For two-event status, state 0 or 2 means Occupied; 1 or 3 means
Unoccupied. Four-event status uses Wake, Unoccupied, Occupied, Sleep in
order. Neither zero events nor reserved event code 3 names an active
period. The reference uses the current event from a **master** to update
its schedule status. Ordinary event changes, duplicate-response bit and
time-to-next-edge changes are not evidence that weekly times changed.
Retain the edge byte without assuming a unit or calculating a wall time.

Daily event codes 0/1/2 mean zero/two/four timed events. In a two-event
schedule the **Wake** and **Sleep** wire rows are displayed as Occupied
and Unoccupied, not the separate Occ/UnOcc four-event rows. A 24-hour
edit applies the same time to all seven days; 5-2 groups Monday-Friday
and Saturday-Sunday; 5-1-1 separates the weekend days; 7-day changes one
day. Preserve the reported bytes on reads even if grouped days disagree.

**Revision exceptions.** Block zero's Z byte is zero-based (0 = A). The
483's `BlockFixups` puts Sunday first on the wire for 552 A-N and 557 A-C
in single-schedule blocks 10..13 only. Translate both the weekday and its
support bit when reading, editing, and verifying readback. Without the
affected device's revision, retain wire slots but do not assign weekdays.
The 483 also documents 545/546 through K losing mastership on a setup
rewrite. Do not rewrite 0F when it could demote an existing or proposed
heat or cool master; editing an event row does not rewrite 0F.

A 553 can return exactly five positional setup bytes with no sixth support
bit. In that form append zero for the six-byte update. The 483 writer
always emits a literal zero. With six positional bytes and bit `20` set,
Normal instead copies the sixth byte exactly, even when nonzero.
It is never editable. With bit `20` clear,
reject a nonzero sixth byte rather than interpreting it or clearing it.
Do not invent bytes from a shorter or compact report.

### Plant output subtypes

The subtype determines field widths, even for equipment with similar names.
Stage and pump masks below are packed low bits first. Temperature values
are raw; field width alone does not establish a temperature scale.

| Subtype | Fields after subtype |
| --- | --- |
| 0, 1 | Heat enable or cool enable, one byte. |
| 2, 3 | Modulating heat or cool: signal type u8, output level u16. |
| 4, 5 | Staged boiler or chiller: state [3:0] and pump [7:6]; four available stages [3:0] and four operating stages [7:4]; input and outlet u8. Only the boiler appends output [4:0] and return protection [7:5]. |
| 6 | Modulating boiler: same state and pump byte; current, minimum and maximum modulation; input and outlet u8; output and protection as for 4. |
| 7 | Modulating chiller: identified, but neither 483 layout defines the body. Returned unchanged as `extension_hex`. |
| 8..11 | Staged heat pumps (air-to-air, water-to-air, water-to-water, air-to-water): state [3:0], O/B [4], cooling [5]; stages on, stages available. Types 10/11 add a loop pump status byte [1:0]. Types 9..11 end with heat pump return and outlet u16. |
| 12..15 | Modulating versions of 8..11: same state byte; current, minimum and maximum modulation. Types 14/15 add loop pump status [1:0] and return/outlet temperature words. The 485 retains the 483 indexed offsets, which disagree with the declarative layout by one byte. A four-byte tail matches the packed layout; longer tails are returned as `temperature_tail_hex` without choosing offsets. |
| 16 | Staged electric: state, stages on, stages available, sensor u16. |
| 17, 18 | On/off injection pump or variable-speed pump: state, sensor u16. |

**Equipment identity.** The 483 SW 11 plant logger indexes staged boilers and
heat pumps by subtype and device ID. Retain that pair *within* the reporting
port, header subnet and node. Neither the device ID nor the low count nibble
is a tN4 address, loop number or an addressed runtime register selector. A
modulating boiler can report ID zero and total zero. Keep the report; do not
infer that a zero or reduced total removes other equipment. An observed
output list is not a confirmed inventory.

In the mask interpretation for staged boilers and chillers, stage 1 is
bit zero in each nibble. Other references treat these fields as counts.
The staged heat-pump fields also differ between interpretations for types
10/11. Without model-specific evidence, do not infer which numbered stages
are running. For a count-based report, a ratio can only be derived when the available
count is nonzero and the on count does not exceed it. It is not a modulation
percentage. Neither a pump's two-bit status nor a six-bit mixing actuator
field is a measured boiler firing percentage.

**Demand and commands.** StageHeatDemand identifies a water subnet in the
payload and one of two stages. Keep both alongside the source; do not use
the header subnet as the target loop. When output-on clears the target word
is absent, not the previous target. GeneralDemand and RelayStatusHeartbeat
also identify a water subnet. A heartbeat is not a relay position.
MaximumBoilerPercent is a limit, not a measured output. WaterCycleStart
announces a cycle, not a valve or pump operation.

MixingModulePresent declares capabilities and motor speed. MixingModuleReport
is the measured status, including two separate sensor fault flags and three
packed ten-bit words. MixingModuleUpdate is a command; its target and pump
level must not replace those reported values. Neither 483 layout establishes
the predicate for interpreting a fourth command byte as motor speed. Preserve
the whole tail. There is no matching host query in the 483 for an immediate
plant output or mixing status snapshot; MasterQuery requests topology.

### Stage demand refresh

The observed status refresh is specifically `35F` with subnet zero, stage
and level zero, and a single set node bit. For example, `00 00 02 00 00`
selects node 2. It is not an empty request. On a shared line even devices
outside that selection returned `367`. A 532 reported one stage; a 553
reported both stages in separate frames. The water subnet in a reply can
differ from the source subnet. Neither the bitmap nor the first-report bit
identifies a unique reply. A normal water cycle can also elicit these reports.

A 654 acknowledged the refresh without a stage report. No distinct 402
response was established. Master status and snowmelt telemetry have their
own reporting schedules. The [status sweep](status-cache.md) never uses
purge, override, nonzero levels or cycle-start messages to obtain readings.

### Snowmelt status keys

The 483 SW 11 `snowmelt_request_for` uses application block D0 to choose
an address. In control modes 0..3 it reads the configured **zone number**
from C0 (1..12); in sensor-only mode 4 it reads the **sensor number** from
C1 (1..24). The 17F destination byte is `((number - 1) << 3) | role`,
with role 1 for a zone and 2 for a sensor. The 17E report source byte is
`(number << 3) | role`. Neither number is the native node in the header
or a melt/storm enable group. On a physical 654, a read using the SW 11
gateway priority (0) returned all three requested telemetry keys from the
expected native source, **not in request order**. Match actual keys in
complete triples; never count an extension byte as a fourth key.

The 483 requests water detection and slab temperature for every application.
For a controller it also requests operating state and slab target, then
application-specific outputs: PWM/boiler/mixing use supply temperature
and system pump; boiler/mixing also use supply target. Electric uses PWM
output. The [query catalog](https://github.com/jameshilliard/tekmar-tn4/blob/master/src/tekmar_tn4/protocol/tn4/queries.py) supplies those
sets. They are useful requests, not a promise that every key is reported.
The six-bit frame length fits at most 61 request keys or 20 report pairs.
Multiple reports can contribute; a missing key is unknown, not zero.

The 486 sends a second, zone-only form of 17F: `((zone - 1) << 3) | 7`,
count `01`, key `FF`. This is a request to scan the configured zone's
status keys, not a report role or a request for literal key `FF`. The
reply remains ordinary 17E with source `(zone << 3) | 1` and up to 20
key/value pairs per frame. An observed 654 returned 45 distinct keys
across 12 valid frames over about 12 seconds; keys without defined
meanings remain raw. There was no separate terminal frame or advertised
total. A host must accept multiple reports from the same native peer and
use a bounded idle window; a link ACK or the first report is not the end
of the scan. In the physical test, Raw mode produced the full burst only
with link ACK enabled on the receiving port. Normal mode handles that
link ACK itself.

The 486 also broadcasts a distinct 17F request with destination `FF`,
count `12` (18 keys), and keys `19 1A 1B 1C 1D 21 22 23 24 27 28 29
2A 2B 2C 2D 2E 30` on all ports. This is not zone 31's targeted scan.
Reports retain their ordinary 17E source address and may come from more
than one peer. The client exposes the frame builder for Raw mode but does
not feed these responses to its single-peer status collector or claim a
complete broadcast from a single reply.

For applications 5 and 6, the 485 J1237G host addresses the zone and
requests only the shared water detection and slab temperature keys by
default. Preserve additional keys if actually reported. The new mode
names do not establish a mode-specific write path or group control.

A single native source can emit **both** a zone report and a sensor
report, even using the same configured number. SW 11 uses the zone's slab
and water measurements for a control application and the sensor's for a
sensor-only application. Keep each `(physical port, subnet, node, report
role, report number)` separate. Match the currently configured endpoint
before presenting a primary measurement. Within a report the triples are
ordered, including duplicate keys; the last occurrence updates the value.
An unknown role/number or a short final triple must not update device
state. Trailing bytes after the declared count are extensions, not keys.

For remote start/stop the [654 manual, Melt and Storm Groups](https://www.watts.com/dfsmedia/0533dbba17714b1ab581ab07a4cbb521/81803-source/638820695340000000/654-d-03.pdf)
specifies **group enable**, not a write to status key 1b. In control
applications, a physical 654 confirmed both group assignments in a single
`17E` zone report when queried for keys 25 and 26 together. Match the
configured zone and native sender as for other status keys. C2 and C3 are
the corresponding addressed group registers. If the status exchange ends
incomplete, read both registers; never infer the missing assignment from
the other group or from a factory default. Confirm distinct groups in the
documented range before sending `21F [group, enable]` on the selected line.
It is a group broadcast;
another device with the same assignment can respond. Do not send this to
sensor-only applications or use a zone number as the group. After the
link result, `17F` for key 1b at the original zone reads its operating
state. A `20F` group report, echo, or link ACK is not a zone-state report.

Each value occupies two bytes even when it carries a small enum or a flag.
The decoder does not convert a raw word to a percentage or temperature
unless its encoding is known.

| Hex key | Value |
| --- | --- |
| 01..18 | Command status; retain the individual key |
| 19 | Water detection: 0 unavailable, 1 absent, 2 dry, 3 wet, 4 open, 5 short, 6 overheated. A fault is not a dry sensor. |
| 1a | Heat sequence: 0 unavailable, 1 off, 2 calling, 3 preheating, 4 running, 5 shed. |
| 1b | State in high byte (0 unavailable, 1 off, 2 idle, 3 storm, 4 melting); substate in low byte (0 unavailable, 1 warming, 2 running, 3 additional time). Interpret the substate in context: 0102 hex has been observed while off. |
| 1c, 1d | Warm-weather shutdown and cold-weather cutoff, respectively. See switches below. |
| 1e, 1f | Zone type (0 unavailable, 1 independent, 2 hydronic, 3 electric); electric off-time (15-second ticks). Zone type is not block D0. |
| 20, 21 | Zone ID; sensor flags (see below). |
| 22, 23, 24 | Slab temperature, slab setpoint, edge temperature (H) |
| 25, 26 | Melt and storm group IDs |
| 27, 28, 29 | Boiler and mixing outputs (raw); PWM switch, not a percentage. |
| 2a, 2b | System pump and alert-relay contacts. Do not infer pump state from output level or group demand. |
| 2c, 2d, 2e | Return, supply and supply target temperatures (H); the 483 maps these keys to its degH temperature model. |
| 2f, 30 | Keep-alive, melting time (minutes) |
| Others | Preserve key and raw u16 |

The 486 defines the switches in keys 1c, 1d, 29, 2a and 2b as
`0000` unavailable, `0001` on, `FFFF` off. The 483 instead labels zero
off for 2a. Treat zero as indeterminate for the pump; preserve the raw
word. A 654 reported `FFFF` for both contacts with heat off.

For key 21, the 486 assigns bits 0..3 to select, overheated, not heating
and sensor drift. Bits 4/5, 6/7 and 8/9 are open/short pairs for the
center, edge and water sensor respectively. Bits 15:10 remain unknown.
Bit 3 was observed together with fault C6. This is a device status, not
an invalid frame or a substitute for the separate 3D7 fault stream.

### Network faults

Native `3D7` is a device announcement, not a failed serial operation.
Both 483 SW 11 message layouts agree on its first two bytes:

| Offset | Meaning |
| --- | --- |
| 0 | Code; zero explicitly clears the fault for this reporting source. |
| 1 | Bits 0..5: code-specific descriptor (instance). Bits 6..7: fault priority, independent of the tN4 header priority. |

For example, payload `8f e1` is a slab sensor error with instance 33 and
priority 3. The instance's bit 5 indicates an open circuit here. Payload
`00 80` clears this source even though the packed word is nonzero. Keep
the physical receive port, full header subnet, node, timestamp and any
trailing bytes. Two sources can report the same word. Silence, address
reuse and a capture discontinuity are not clear reports.

The [fault decoder](https://github.com/jameshilliard/tekmar-tn4/blob/master/src/tekmar_tn4/protocol/tn4/payloads/faults.py) combines the tHA code
names with descriptor interpretations from the 483 SW 11
`network_error_descriptions.yml`. EEPROM, internal, mixing and device
configuration errors have code-specific descriptor tables. Lost devices,
schedule masters and cool groups use the low five bits; for the latter
two, bit 5 distinguishes duplicate from missing masters. Sensor faults
can distinguish open from short; plant sensor instance numbers are
one-based after decoding the low nibble. This doesn't extend to every
code: a snow/ice sensor drift warning, for example, does not establish an
open circuit. Unknown codes, descriptors and priority values remain raw.

J1196J copies the two bytes into the little-endian tHA NetworkError word
(`0x5a5c`). That interface carries neither source nor extensions.

### Other read-only queries

The [status request table](status-cache.md#status-request-coverage)
pairs each query with its report. Zone synchronization, clock, warm-weather
shutdown, outdoor temperature and master presence take empty requests.
The clock belongs to the reporting peer, not the gateway. Neither a
positive link result nor silence establishes the presence, value or
absence of the requested service.

### Discovery and delayed status

**MasterQuery (`3F7`) identifies a route.** Use the source in the
MasterPresent (`3FF`) header even if its payload is empty. Optional slots
list loop subnets, not temperatures. On a 402 J1206, four direct queries
returned `3FF` in about 0.2 to 0.35 seconds. MasterStatus (`3CF`) continued
on its own roughly 16-second cadence. No expedited read of `3CF`, plant
loop (`3CE`) or plant output (`24F`) was established.

**NetworkInitRequest (`3DF`) has no single reply.** The empty class-1
discovery frame can precede a series of announcements. On a 553 J1336,
outdoor temperature, clock, humidity and a block `09` report followed
within 6 to 12 seconds, but no air-group member report arrived in 21
seconds. Do not treat that sequence as a list of required replies.

On a 654 J1226, a clock report followed at about 6 seconds and a multipart
`17E` zone burst began about 31 seconds after discovery. In recorded
windows with **no** `17F` request, a zone batch starting with key `19`
appeared 30 to 37 seconds after `3DF` in 88 of 91 windows without another
initialization, versus 1 of 8 with another `3DF` in the first 30.5 seconds.
Repeated initialization may postpone the batch. These are observations,
not a protocol timer: one batch began nearly 38 seconds after the last
initialization.

Listen across the entire burst and measure from the most recent `3DF`
on that line. Do not poll with `3DF`. A directed [`17F` read](#snowmelt-status-keys)
for keys `1B` and `27` and a separate zone scan both received link ACKs
but no matched report in their ten-second windows in one trial. Retain
later valid samples by source, role, number and key without retroactively
marking a timed-out transaction successful.

#### When to request 654 status

On a 654 J1226 the timing of a directed `17F` relative to the controller's
own `3DF` strongly predicted a prompt `17E`. The following counts are
**requests**, not distinct devices. Each request was acknowledged on
the line. The comparison excludes wildcard scans and windows with
another `17F`, a new `3DF` or an invalid frame in the first 1.5 seconds.

| Time since the last controller `3DF` | First matching part within 1.5 seconds |
| --- | ---: |
| Under 30 seconds | 0 of 281 |
| 30 to 40 seconds | 3 of 9 |
| Over 40 seconds | 36 of 37 |

For this comparison the first part had to match the controller, role
and number and contain four requested keys (or all keys if fewer than
four were requested), in any order. All 36 prompt exchanges in the last
row delivered every requested key within two seconds. The difference
held for identical requests: the zone key list
`19 22 1B 23 29` produced no prompt replies in 56 early attempts and
complete replies in all three late attempts. Sensor reads showed the
same pattern. A delayed startup batch can cover the requested keys by
coincidence.

For example, a two-key request for `1B` and `27` about 26 seconds after
initialization saw those keys in two different four-key reports about
six and eight seconds later. The reports followed the ordinary startup
sequence, including six unrequested keys. The same request on a quiet
line returned just the two requested keys together in about 0.34 seconds.
Both observations cover the request, but only the latter distinguishes
the reply from that startup sequence.

For independent verification, prefer a quiet interval after the startup
batch. Observe the most recent initialization from that controller, not
just elapsed gateway uptime. These windows describe one revision, not
required delays or shorter transaction timeouts.

### Retaining line announcements

The 483 message registry and receive models distinguish eight useful line
announcements: zone synchronization (010), gateway access (200), setpoint
group status (20F), network lock (2EF), scene (2FF), warm-weather shutdown
(30F), clock (31F) and outdoor temperature (32F). Store each by physical
port and native source, including node zero. Also key 20F by its payload
group: two groups from one sender, or two senders reporting the same
group, are independent observations.

In the optional 483 comparison described in [the block reference](tn4-blocks.md),
zero and every individual bit of these eight base layouts are checked against
the SW 11 indexed message readers. Keep the reserved bits separate from the
named flags in gateway access, network lock, group enable and warm-weather
shutdown. The indexed NetworkLock reader always returns zero for its padding;
the declarative layout and the captured byte leave bits 7:2 reserved.

The single payload byte of `200` has request in bit 0 and access-open
in bit 1. The 483 and 485 readers identify bits 7:2 as padding. Zero
padding is expected; preserve and flag unexpected nonzero bits or trailing
bytes. A request is not a status, even if the access-open bit is also set.
A 21F setpoint-group command is not a 20F report. A 010,
2FF or 31F broadcast can be the host's own announcement; it does not
prove a thermostat applied it. Do not derive a current device scene from
a timer or extrapolate a reporting peer's local clock. A capture gap or
address reassignment makes the old observation unknown, not zero or off.

The canonical decoder covers all 62 message IDs in the 483 SW 07 and
SW 11 registries and recognizes all 166 registered block IDs. This is
coverage of identifiers and their known layouts, not a claim that every
field has known semantics or can be written.

An offline comparison exercised the SW 11 layout or envelope for each
registered ID, including all 19 plant subtype selectors, all known
snowmelt pair keys, provisional or empty layouts, and maximum-length
sensor and pair arrays. The ambiguous plant temperature tails stay raw.
Block report masks and update headers were checked separately from the
inner block catalog and its actual indexed writers. These are wire checks,
not evidence that a given device implements a message or replies to it.

I/O discovery 1F6/1F5 and channel reads 1F4/1F3 use the full payload
subnet and node bytes, distinct from the six-bit native header node.
Discovery also carries a channel count; count distinct channel IDs per
reporting source, without assuming numbering starts at zero. For a
channel read match the payload channel too. An unsolicited 1F2 change
report remains telemetry, not the 1F3 service. A 1F5 discovery reply
contains a current sample as well as metadata; a 1F3 or 1F2 omits the
count and label rather than clearing them. Keep all six label bytes,
including embedded zero and non-ASCII bytes, and any trailing extension.
The SW 11 indexed reader removes NUL bytes for display; expose that view
as `label_text` only when the result is nonempty printable ASCII. The
original bytes remain available as `label_hex`, independent of any
model's terminal name.
A positive consistent count must be met by distinct IDs from the same
sender and payload endpoint in one discovery exchange. A partial reply,
a count change, and a link ACK do not prove a channel disappeared.

The 483 SW 11 `IoChannel` model names these channel types (the value is
always a little-endian u16):

| Type | Interpretation |
| --- | --- |
| 0, 255 | Unused, disabled. Neither means an active output of zero. |
| 1, 7 | Relay, demand: 0 off/inactive, 1 on/active. Keep other words raw. |
| 2, 3, 4 | 0-10 V output, 0-10 V input, 4-20 mA output. The raw-to-engineering scale is not established by the wire layout. |
| 5, 10 | The 486 labels type 5 DegH: use the H temperature conversion and unavailable codes. Type 10 is labeled DegF; keep its word raw until the numeric conversion is confirmed. |
| 6, 9, 11 | Humidity, variable-speed pump, PWM cycle. Values 0..100 can be displayed as percent; preserve other words without assigning a percentage. |
| 8, other | Integer, or unknown type: preserve the type ID and value. |

The 483 terminal-reference tables cover models 553 (channels 0..5), 557
(0..9), and 654 (0..10). These are board labels, not discovery results or
proof a relay is active. For example, 654 channels 1, 2 and 3 are all
marked `Mod`; they remain three distinct IDs. The wire label is separate.
These services provide reads and observations, not a generic I/O write.

On 532 J1234 and 553 J1222/J1336, `1F6` returned IDs 0..5 labeled
`w1`, `acc`, `y`, `go`, `s1`, `s2`. The 532 reported all six labels
even when only first heat was supported in block `1B`. This is not
evidence for six connected terminals.
Direct `1F4` reads of channel 0 on 532s returned relay values 0 and 1
corresponding to first heat output 0 and 100 in [block `1B`](tn4-blocks.md#comparing-blocks-with-air-group-status).
Neither reading establishes demand. A 402 J1206 did not return a directory
on either tested loop; an ACK alone does not establish I/O support.

One 553 reported four relays and both sensor channels unused, in
agreement with both external inputs being off in the sensor blocks.
On a 553 J1336 with external input 2 configured as outdoor, `s2` was
type 5. Its `1F3` value matched the current word of block `18` read both
before and after the channel query. A separate `327` got no `32F` in
ten seconds, although the thermostat advertised outdoor temperature
periodically. Subsequent changing type 5 readings tracked the H words
of both block 18 and 32F within two counts (0.2 F) for samples no more
than three minutes apart. These are separate samples. Use the assignment,
not the type alone, to identify the sensor's physical role.

**Humidity selectors.** Both 553 J1222 and J1336 answered `322` with
the short selector (subnet and little-endian u32 with bit `24 - n`
set, where `n` is the thermostat node) and the dual-selector form
below. Substituting the second mask (bit `n`) as
the only selector received a link ACK but no `323` in ten seconds on
either revision. Only one node number was tested. Match the reporting
source; do not assume the second mask is redundant for other receivers.

## Other IDs in the 483 registry

These are additional decoded layouts, not a claim that every model
supports them. Fields are listed in transmitted order.

| ID | Name | Fields or interpretation in the reference |
| --- | --- | --- |
| `0x010` | ZoneSynchAdjustment | Synchronization, purging and target mode, one byte each. |
| `0x011` | ZoneSynchQuery | No payload defined. |
| `0x173` | TankStatus | Tank ID, pump output percentage, tank reading, target, each one byte. The reference's tank validity test compares a byte with a word sentinel; do not infer a scale from it. |
| `0x17f` | SnowmeltZoneStatusRequest | Destination type [2:0], ID [7:3], or `FF` broadcast; count; that many one-byte keys. Unlike the report, no values follow the keys. |
| `0x1f3` | IORequestResponse | Same subnet/node/channel/type/u16 value layout as IOChangeReport. |
| `0x1f4` | IORequest | Subnet, node, channel. |
| `0x1f5` | IODiscoverReport | Subnet, node, channel, channel count, six label bytes, type, u16 value. |
| `0x1f6` | IODiscoverRequest | Subnet, node. |
| `0x200` | SecureGatewayAccess | Access-status/control message, not thermostat telemetry. |
| `0x20f` | SetpointEnableReport | Group ID, status byte: requested [0], actual [4], padding [3:1] and [7:5]. See [setpoint groups](gateway-traffic.md#setpoint-groups). Neither enable bit establishes slab temperature. |
| `0x21f` | SetpointRemoteEnable | Group ID and enable byte. |
| `0x25f` | FanDuctStatus | Fan 1 [1:0], fan 2 [3:2], optimum start [5:4], freeze protect [6]; duct and coil u16 readings. |
| `0x26f` | SlabStatus | Slab status [2:0], target byte, current u16. |
| `0x287` | CalibrationMode | One mode byte. |
| `0x2ef` | NetworkLock | Access/address lock flags. |
| `0x2f7` | ScheduleStatus | Byte 0: schedule ID [1:0], master [2], previous ID [4:3], previous master [5], event configuration [7:6]. Byte 1: current/next states [1:0]/[3:2], duplicate response [4]. Byte 2: time to next edge. This is status, not a weekly transition table. |
| `0x2ff` | SceneReport | [System scene announcement](#system-scenes), not addressed device state. |
| `0x307` | WWSDRequest | No payload defined. |
| `0x30f` | WWSDStatus | Warm-weather shutdown flags [0..4]: Wake, Unoccupied, Occupied, Sleep, Away. |
| `0x317` | RealTimeClockRequest | No payload defined. |
| `0x322` | RHQuery | Subnet and one little-endian u32 selector (483), or two (486). For thermostat node n=1..24, the 486 sends bit (24-n) in the first word and bit n in the second. These are different numberings of the same destination, not a 64-bit mask. |
| `0x323` | RHReport | Control RH, degH dew point, raw sensors and optional current targets; see the payload offsets above. J1196J caches byte 2 as relative humidity. |
| `0x327` | OutdoorTemperatureRequest | No payload defined. [Normal mode](normal-mode.md) answers with the selected outdoor word in a 32F broadcast on all five lines. |
| `0x347` | MixingModulePresent | Actuator type [3:0], adjustable speed [6], controllable system pump [7]; motor speed byte. |
| `0x34f` | MixingModuleReport | Mode/logic/demand/latch/limit/fault flags; pump output; actuator percentage and direction flags. Byte 3 packs the high two bits of target, supply and return in [1:0], [3:2], [5:4] plus return/supply sensor fault bits. Bytes 4..6 carry the respective low bytes. |
| `0x357` | MixingModuleUpdate | Output-mode/control flags and target high bits; target low byte; target pump output. An optional motor speed is declared, but the reference does not resolve its latch predicate. |
| `0x35f` | StageHeatDemandRequest | Target subnet, output level [6:0] and stage [7], target node bitmap (three bytes little-endian, unlike a BlockRequest). |
| `0x363` | GeneralDemand | Water subnet; cooling [6] and demand [7]. |
| `0x36a` | AirGroupMasterConfig | Group [4:0], no-response [6], group master [7]. Second byte: previous group [4:0] and previous master [7]. |
| `0x377` | AirGroupMasterStatus | Group and inhibit flags, cycle length/start, heat and cool status/targets/readings, output states, remote reading. Not interchangeable with a member report. |
| `0x37f` | WaterCycleStart | Cycle length [6:0], hold override [7]. These are plant fields, not a serial response deadline; see [Normal-mode read scheduling](normal-mode.md#bus-compatibility). |
| `0x387` | NetworkTestTime | Additional time u16. |
| `0x38f` | NetworkTestMode | Test mode byte (0 normal, 1 field, 2 exercising, 3 max heat, 4 flushing, 5 full-on) and expected duration u16. |
| `0x397` | EndPurge | Target subnet, output level [6:0] and stage [7], target node bitmap. |
| `0x39f` | StartPurge | Same target layout as EndPurge. |
| `0x3a7` | StartOverrideOn | Same target layout as EndPurge. |
| `0x3af` | EndOverrideOff | Same target layout as EndPurge. |
| `0x3b7` | EndOverrideOn | Same target layout as EndPurge. |
| `0x3bf` | StartOverrideOff | Same target layout as EndPurge. |
| `0x3ce` | PlantLoopStatus | Supply, return, packed mode/target, loop/pump percentages and status flags as in the nine-byte base MasterStatus layout. |
| `0x3e7` | TakingAddress | Previous subnet and node; the frame header identifies the sender. |
| `0x3ef` | AddressTaken | No payload defined. |
| `0x3ff` | MasterPresent | Empty: presence only. Otherwise a boiler subnet followed by zero to seven mixing subnets. |

**Air-group targets.** A `377` master report carries separate heat and cool
schedule fields at bits 4:2 of payload bytes 2 and 6, respectively (zero-based).
The SW 11 status handler uses the field for the selected channel. Native
clients do likewise; the [stock tHA cache](normal-mode.md#bus-compatibility)
uses the heat-side selector for both channels for compatibility with J1196J.
For groups 0 through 16, the last master report supplies the inhibit code
even to members on other ports. The bridge associates that code with the
reporting master: a replacement, move or role change retires its old gate.
Neither a former master nor an unrelated group can clear its successor's gate.

## Snow sequence, mode synchronization and related messages

These native header names are known. The name alone does not establish
payload fields, units, destinations or whether a write is supported.

| ID | Header name | ID | Header name |
| --- | --- | --- | --- |
| 174 | SnowRelayStatus | 17B | SnowSensorStatus |
| 175 | SnowMasterStatus | 17C | SnowSensorReq |
| 176 | SnowHeatDemand | 17D | SnowZoneLog |
| 177 | SnowCycleStart | 301 | ModeSyncRequest |
| 178 | SnowMasterPres | 303 | ModeSyncReport |
| 179 | SnowSeqType | 305 | ModeSyncEnable |
| 17A | SnowPriority | | |

IDs above are hexadecimal. Ten are still name-only: 174..178, 17A..17D,
and 301. Three others have the following known payloads:

| ID | Payload in wire order |
| --- | --- |
| 179 | Hydronic sequence byte: 1 None, 2 Slab, 3 Supply, 4 Full. Electric sequence byte: 1 None, 2 Cond, 3 Full. `Cond` is the actual string; zero and other unlisted values are not None. |
| 303 | Group, previous mode, current mode (one byte each). This enum is 0 Off, 1 Heat, 2 Cool, 3 Auto, **not** the thermostat setup enum. |
| 305 | Byte 0 bit 0: enable; other bits retained. Byte 1: group. |

The following messages have no confirmed public names. The descriptions
reflect their apparent roles, not a particular equipment type:

| ID | Evidence and interpretation |
| --- | --- |
| 390 | Appears to request member status. Targeted form: subnet, zero, then a little-endian 24-node bitmap (bit 0 = node 1). Broadcast form: `00 ff ff ff ff`. The standalone meaning of byte 1 is unknown. |
| 393 | Appears to report a member's state: subnet; flags (bits 0/1/2: user/control/remote disable, bits 3..4: override None/Off/On/Purge, bits 5..6: master state, bit 7 reserved); actuator delay byte. |
| 394 | Appears to report the master's state: subnet, state. Both reports use 1 Disabled, 2 Idle, 3 Active. |
| 1F7 | Empty frame associated with factory self-test. No receiver action or general-purpose use is established. |

It is not known which equipment uses the member/master reports or what
units the delay byte represents. Preserve unknown values and extensions.

## Reference differences and interpretation

**Indexed reference differences.** The SW 11 indexed `PlantLoopStatus`
reader accidentally includes the mode bits in its target and always reads
the minimum flag as zero. Its declarative layout separates a 13-bit
target and tests the minimum flag in bit 5. The indexed `SetpointStatus`
leaves three two-bit output fields shifted in place; the declarative
layout right-aligns them. Its indexed `ScheduleStatus` never assigns the
edge byte, which is present in the declarative layout. The local decoder
uses the declarative interpretations. An offline reference comparison
checked these differences and every bit of 17 selected status and
announcement layouts.

**Stage selection.** StageHeatDemandRequest and all six purge/override
commands share a five-byte payload. The 483 SW 11 `NodeMaskIn` maps the
three little-endian bitmap bytes to nodes 1..8, 9..16 and 17..24. For
example, `ab f5 01 80 80` selects nodes 1, 16 and 24 on subnet AB,
stage bit 1, output level 117. The level is a seven-bit wire value,
not necessarily a percentage. Zero selects no node. A command is not
a `367` StageHeatDemand report, and a link ACK cannot say which of
several selected nodes received or acted on it.
Use [NormalStageCommand](tpck-bridge.md#normal-stage-commands) to send
one of these commands without leaving Normal mode. The 483 registries
establish the bytes and target mask; they do not establish every
receiver's behavior or which models accept each operation.

**Air group configuration.** The 483 readers decode `36A` as the
sender's current and previous group and master flag. The 483 thermostat
model still reads the configured group from HeatingSetup (block 03).
A `36A` is not a block report or evidence of a configured HVAC mode.
For a known matching thermostat path, a new group or master role
invalidates the firmware's mode cache and queues one addressed setup
read. Repeated roles, including changes to padding or the
no-response-required bit alone, do not queue another read. No
configuration message is transmitted in response.

**Calibration, mixing and network-test commands.** Both 483 decoders
establish the base byte widths for 287, 357, 387 and 38F. They do not
associate the mode codes or time words with particular device menus.
These messages carry no explicit destination selector. The
[NormalServiceFrame](tpck-bridge.md#normal-service-frames) operation
uses a caller-supplied native source and priority, does not add a
motor-speed byte, and does not assume any device implemented the
command. Monitor subsequent peer traffic separately for actual state.

**Air-group cycle request.** The SW 07 and SW 11 layouts both define 33F
as two full octets: group ID and requested length. The indexed SW 11
reader agrees. Send it through NormalServiceFrame with an explicit
sender and priority. The length's units and the responding model or
role are not established. Keep it separate from the observed cycle in
377 AirGroupMasterStatus; 377 is not a matched reply to 33F.
An offline 483 comparison checked every bit in the five base service
layouts against the SW 11 indexed readers, excluding the unresolved
mixing tail.

**Associating water temperatures.** A MasterPresent slot is a subnet byte
(control in bits 7:3, bus in 2:0), not a physical gateway port. Slot 0
advertises the boiler; slots 1 through 7 advertise those numbered mixes.
A zero byte is unassigned. No bytes means no topology report; keep any
previously reported slots. SW 11 compares the bus bits of the sender and
slot before associating the arrival port. A master can advertise remote
subnets, and the same MasterStatus can be heard on multiple ports. Keep the
physical port, full header subnet and sender node. Prefer an exact subnet
match; a bus-only match must be unique. Never assign the status to every
slot or count an unlabelled copy as a second boiler.

The 483 prefers explicit BusLoopSetup blocks over positional names.
Block `0033` describes slots 1-4, `0034` slots 5-7. Each slot is a pair
of independently supported bytes: subnet and heat-source ID. Only interpret
a pair present in the same report. A zero support mask supplies no map; a
supported subnet with no corresponding ID is an unresolved assignment,
not permission to use the positional name. In the ID, 7:6 are operating-mode bits,
5:4 are the type (0 mixing, 1 tank, 2 unknown, 3 boiler), and 3:0 are the
loop number; a completely zero ID explicitly unlinks the loop. Use the
on-wire mixing number, not that number plus one. A setup slot number is not
a mixing number. Do not equate the low nibble with the ID in TankStatus.

MasterQuery solicits the topology, not a fresh measurement. Keep the
independent MasterStatus and PlantLoopStatus samples separate. Only a
MasterStatus of at least eleven bytes carries a complete DHW supply word;
a tenth byte alone is an opaque tail, not an invalid base status.
DHWStatus (`023f`) carries degE temperatures and demand flags, whose
application depends on its sender (setpoint control or reset control).
TankStatus (`0173`) uses separate raw temperature bytes; keep each tank
ID and do not borrow the DHWStatus scale.

For unresolved fields and conflicting references see [known protocol unknowns](protocol-unknowns.md).
For regression vectors use [the client decoder tests](https://github.com/jameshilliard/tekmar-tn4/blob/master/tests/test_native_payloads.py).
For electrical activity, CRC failures, trailer faults and dropped UART
records, see [receiver diagnostics](interfaces.md#receiver-diagnostics).
