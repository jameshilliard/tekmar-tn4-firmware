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

## Fields and operations

| Message or block | Established | Still open |
| --- | --- | --- |
| Configuration change announcements | Devices can emit unsolicited BlockReports after a local edit. Reads may discover changed sensor and run-time values. | Do all editable configuration fields announce changes on each model? Compare the specific supported slots using the [Normal cache evidence](block-cache.md#testing-announcements) and a loss-free trace; a changed live measurement is not a counterexample. |
| Operating status announcements | Snowmelt slab-temperature changes can be reported without a query. Other reports cover wet/dry, operating state and outputs. | Which transitions are always announced, at what resolution and delay? Compare independent sweep reads against the preceding [continuous passive capture](status-cache.md#testing-announcements). Listen-only values still require an independent observation; unchanged values and unavailable outputs do not answer this. |
| Member/master messages `390/393/394` | A targeted or broadcast request appears to select members. A targeted `390` on a 553 line produced a link ACK but neither report in a 12-second observation. | Equipment using these roles, meaning of request byte 1 and units of the delay. Keep listen-only until a response is verified. |
| `1F7` | The 486 emits an empty frame during factory self-test. | Official name, receiver behavior or use outside self-test. An adjacent ID is not evidence. |
| `179/303/305` | Sequence and mode-sync layouts and named enum values are known. | No expansion for the literal electric sequence `Cond`; unlisted values and enable bits other than bit 0 have no assigned meaning. A sync report is not a thermostat setup readback. |
| SetpointStatus `22F` | Two measured temperature words, two status bytes and an optional variable-percentage byte are distinguishable. | Application meaning of the second temperature, model-specific interpretation of status bytes, and when the percentage is supplied or unavailable. |
| RHQuery / RHReport `322/323` | Both 5- and 9-byte queries exist. Report sensor-count, control RH, dew point and target offsets are known. | Which receivers require both selectors; individual report flag bits; sensor status/sentinel meanings and later extension bytes. A zero sensor byte alone does not establish absence. |
| PlantOutput `24F` | Subtype determines the layout. | 483 masks vs 486 counts for staged boilers/chillers (4/5); direct counts vs bit counts for heat pumps (10/11); packed vs indexed temperature offsets (14/15); body of modulating chiller (7). Preserve the raw stage octets and ambiguous tails. |
| Snow status `17E/17F` | A scan returns multiple reports keyed by zone/sensor and key ID. | No end marker or advertised key total; unlisted keys, model-specific capabilities and write support for combined applications 5/6. The reported system-pump value zero may mean off or unavailable; another convention uses `FFFF` for off and one for on. A labeled model/revision observation would resolve applicability. |
| NetworkError `3D7` | Code, descriptor and source are separate. | Sources reverse cooling-device inlet/outlet labels for fault codes `89/8A`; not every priority, descriptor or fault-specific flag is defined. Confirm with a labeled device diagnostic before assigning a channel. |
| Native I/O `1F2..1F6` | Discovery and reports distinguish channel type, direction and raw value. | Engineering scales for voltage/current channels and model-specific channel use. A payload endpoint is not necessarily the header source. |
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
