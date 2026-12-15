# Known protocol unknowns

This is the index of open questions in the [protocol reference](protocol.md).
IDs below are hexadecimal; a native message ID, a block ID and a fault code
are separate namespaces. A name in a registry is evidence for the name, not
for a payload layout. A decompiler symbol by itself establishes neither.

## Native messages without a layout

Names are known for these messages. No verified payload layout
has been identified in the compared references. Preserve the entire payload,
including zero-length bodies; do not assume a matching request or reply.

| Native IDs | Header names in ID order |
| --- | --- |
| `174..178` | SnowRelayStatus, SnowMasterStatus, SnowHeatDemand, SnowCycleStart, SnowMasterPres |
| `17A..17D` | SnowPriority, SnowSensorStatus, SnowSensorReq, SnowZoneLog |
| `301` | ModeSyncRequest |

A sender or receiver using specific offsets, ideally corroborated by frames
from an identified model and firmware revision, would establish a layout.
The [message catalog](tn4-frames.md) distinguishes these from partially decoded messages.

## Unverified status requests

See [listen-only reports](status-cache.md#reports-without-a-verified-read)
for the complete MCU list. The following leads do not establish new reads.
In each trial with an ACK, the ACK confirms only link reception.

| Candidate | Observation | Evidence still needed |
| --- | --- | --- |
| `301` to `303` | An empty priority-zero `301` on a 553 J1336 line received an ACK but no `303` within 16 seconds. A `36F` was on its ordinary cadence. | Request layout and a responding mode-sync role. The name does not establish an empty payload; `305` is an enable operation. |
| `390` to `393` or `394` | Targeted and broadcast forms received ACKs on 532 J1234 and 553 J1222/J1336 lines. Neither report appeared within 13 seconds for targeted or 14 seconds for broadcast. | Identify the equipment and match a peer reply, not another copy of `390`. Forwarding, request byte 1 and the delay units remain unresolved. |
| `36F` flag to `377` | Group-zero members had byte 0 bit 6 clear. No master reply was observed. | Capture an actual member setting the flag and a master in the same nonzero group. Neither a cycle-length request (`33F`) nor a simulated member is a status read. |
| `17C` to `17B` | An empty `17C` received an ACK on a 654 J1226 line but no valid `17B` was identified. Overlapping discovery, a capture-mode change and invalid frames limit the result. | Verify the payload and the sensor role. Further `17E` frames continued an existing zone batch, not evidence of a sensor reply. |

For known queries, separate discovery traffic from the requested state.
[654 J1226 timing comparisons](tn4-frames.md#when-to-request-654-status)
show a strong dependence on the time since the controller's own `3DF`.
Is the end of its startup batch a better readiness signal than elapsed
time? Compare identical directed reads around that boundary on other
revisions, keeping zone and sensor traffic separate.
For the 402, a read of operating values would need to elicit `3CF`
independently of its usual cadence, not just `3FF` presence.

## Fields and operations

| Message or block | Established | Still open |
| --- | --- | --- |
| Configuration change announcements | Devices can emit unsolicited BlockReports after a local edit. Reads may discover changed sensor and run-time values. | Do all editable configuration fields announce changes on each model? Compare the specific supported slots using the [Normal cache evidence](block-cache.md#testing-announcements) and a loss-free trace; a changed live measurement is not a counterexample. |
| Operating status announcements | Snowmelt slab-temperature changes can be reported without a query. Other reports cover wet/dry, operating state and outputs. | Which transitions are always announced, at what resolution and delay? Compare independent sweep reads against the preceding [continuous passive capture](status-cache.md#testing-announcements). Listen-only values still require an independent observation; unchanged values and unavailable outputs do not answer this. |
| [Message counts, block `62`](tn4-blocks.md#device-link-counters) | Slots 0..3 count received messages. On 532 and 553 the optional second word tracks transmissions, sometimes exceeding the observed count. | Compare with an independent capture of physical attempts and retries on the direct bus. Reset and rollover behavior are unknown. |
| `1F7` | The 486 emits an empty frame during factory self-test. | Official name, receiver behavior or use outside self-test. An adjacent ID is not evidence. |
| `179/303/305` | Sequence and mode-sync layouts and named enum values are known. | No expansion for the literal electric sequence `Cond`; unlisted values and enable bits other than bit 0 have no assigned meaning. A sync report is not a thermostat setup readback. |
| SetpointStatus `22F` | Two measured temperature words, two status bytes and an optional variable-percentage byte are distinguishable. | Application meaning of the second temperature, model-specific interpretation of status bytes, and when the percentage is supplied or unavailable. |
| RHQuery / RHReport `322/323` | Two 553 revisions answered both the short first mask and the dual mask at the tested node number. Report sensor-count, control RH, dew point and target offsets are known. | Which other node numbers or receivers require both selectors; individual report flag bits; sensor status/sentinel meanings and later extension bytes. A zero sensor byte alone does not establish absence. |
| PlantOutput `24F` | Subtype determines the layout. | 483 masks vs 486 counts for staged boilers/chillers (4/5); direct counts vs bit counts for heat pumps (10/11); packed vs indexed temperature offsets (14/15); body of modulating chiller (7). Preserve the raw stage octets and ambiguous tails. |
| Snow status `17E/17F` | A scan returns multiple reports keyed by zone/sensor and key ID. | No end marker or advertised key total; unlisted keys, model-specific capabilities and write support for combined applications 5/6. The reported system-pump value zero may mean off or unavailable; another convention uses `FFFF` for off and one for on. A labeled model/revision observation would resolve applicability. |
| NetworkError `3D7` | Code, descriptor and source are separate. | Sources reverse cooling-device inlet/outlet labels for fault codes `89/8A`; not every priority, descriptor or fault-specific flag is defined. Confirm with a labeled device diagnostic before assigning a channel. |
| I/O `1F2..1F6` | A 532 and two 553 revisions reported matching labels. A 553 J1336 type 5 channel matched the assigned sensor's block word at one observed value. | Compare changing samples with independent measurements before generalizing the sensor scale. Voltage/current scales and model-specific channel use remain open. A payload endpoint is not necessarily the header source. |
| `010/287/33F/357/387/38F` | Field widths are known. | Zone-sync cycle-selector polarity differs between older models; commanded calibration modes, cycle length units and responding roles, mixing motor-speed tail predicate, and network-test time/menu interpretations are not established by the layouts. |
| Stage demand/purge/override | A [zero-subnet, zero-level refresh](tn4-frames.md#stage-demand-refresh) elicited stage reports from 532 and 553 thermostats, including nodes outside the selection. | Does subnet zero override selection on all receivers? Is a nonzero subnet selective? Which receivers act on other operations, and how do they scale the level? It is not necessarily percent. |

## Addressed configuration and identity

| Area | Open question / consequence |
| --- | --- |
| BlockRequest `2D7` | Compact selectors are confirmed for specific blocks only; reserved selector bytes do not establish a new index. Do not generalize them to every indexed block. |
| BlockReport `2E7` | Sparse masks can yield indistinguishable positional and compact encodings at intermediate lengths. Keep the ambiguous bytes rather than synthesizing settings or enabling edits. Missing responses do not prove a block is unsupported. |
| Product-dependent blocks | Catalog membership does not prove a device supports every field, sensor, floor-limit slot or write. Some sensor assignments change with software revision. Block `84` (tN2 link) has no verified bit-by-bit interpretation; older W2 vs newer W1 labels for block `AC` need model-specific evidence. |
| Model-specific writers | The 486 update layouts and front-panel manuals establish [display units](tn4-blocks.md#display-units) and the [654 timer encodings](tn4-frames.md#addressed-snowmelt-blocks), not physical acceptance on every software revision. To extend the allowlists, identify the product/J, verify a software-selectable setting and its exact report/update layout, and distinguish a fresh readback after an operator edit from a link ACK. |
| Plant topology | BusLoopSetup heat-source type 2 is unassigned in the known map. Partial subnet/ID pairs cannot identify a loop. TankStatus raw temperatures and plant subtype sensor fields do not acquire units from similarly named reports. |
| Identity across ports | A receive path, a tHA address and a snow zone/sensor number identify different things. Repeated product and software IDs are not unique device IDs. Copies heard on multiple ports do not alone prove a second controller or establish which physical path forwarded them. |

See [addressed block layouts](tn4-blocks.md) and [gateway-originated operations](gateway-traffic.md)
for the supported forms and the read/write evidence.

## Link and host observation limits

- An absent UART report does not tell the host whether a device was silent,
  a gateway filtered the message, or capture had a gap. A synchronized bus
  and host trace is needed to attribute delay to either link. See
  [field-bus framing](tn4-link.md) and [Normal reporting](normal-mode.md).
- A link ACK is **known not to be** application confirmation. A device's
  own status/readback is the evidence for a changed setting. Neither a
  queue acceptance nor a 485 host-side copy establishes the outcome.
- Preserve unassigned values and trailing bytes. Close an entry when the
  evidence establishes the meaning for a named model/revision; update the
  relevant layer reference, decoder and an independent regression vector
  together. A more descriptive analyst-assigned name is not a resolution.
