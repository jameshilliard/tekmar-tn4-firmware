# tekmar tN4 gateway firmware

Rust/Embassy firmware for LPC2146-based tekmar tN4 gateways. The two 482
targets support tRPC management, passive tN4 capture and single-attempt
sends over [binary TPCK](docs/tpck-bridge.md). The [485 target](docs/485-uart.md)
supports the same bridge on its four field buses and the original 485
host UART dialect in Normal mode.
Installing an image replaces the factory firmware; select the target for
the physical board.

See the [protocol guide](docs/protocol.md) for the relationship between
device operations, the gateway host interface and field-bus frames.

## Build and test on Linux

Install rustup, GNU Make, Python 3, uv and GNU Arm binutils (Debian package
`binutils-arm-none-eabi`). From this directory:

```sh
make check
```

Rustup selects stable Rust 1.100.0 and supplies matching rust-src. The
[ARMv4T bare-metal target](https://doc.rust-lang.org/rustc/platform-support/armv4t-none-eabi.html)
needs Cargo to build core from source. For
[`-Zbuild-std=core`](https://doc.rust-lang.org/cargo/reference/unstable.html#build-std),
the Makefile scopes `RUSTC_BOOTSTRAP=1` to ARM builds and cross-Clippy;
host unit tests do not need it. Overriding
Cargo's channel alone does not work on the pinned toolchain: Cargo passes
`-Z unstable-options` to stable rustc when building target dependencies.
The firmware uses the Embassy revision pinned in Cargo.lock and Thumb-1 for
compact code in flash. Reset vectors, interrupt masking and the ROM handoff
use ARM instructions.
The release profile uses `opt-level = "s"`, full LTO and a single codegen
unit. Compare **revision-stamped binaries** when tuning:
`"s"` currently produces a smaller image than `"z"` on the pinned toolchain.
Debug information stays in the ELF, not in the binary loaded on the device.
`make image` builds `482-early`, `482-late` and `485` under
`target/images/` (ELF, `.bin` and `.hex` each). To build only one,
use its Make target, for example `make image-485`. The linker
and image checker allow the full 256 KiB of LPC2146 application flash
([UM10139, section 21.5](https://www.nxp.com/docs/en/user-guide/UM10139.pdf#page=301)). The client checks each additional 32 KiB
sector before erasing anything: it must be blank or covered by a verified
custom image with an erased tail. The build checks the LPC vector checksum,
ARM entry addresses, code read protection word, size and HEX round trip.
`make check` exercises the parser and runs each flash image at both 9600
and 187500 baud in the emulator. It tests capture, UART backpressure, panel
deadlines, stack headroom and the handoff to ROM. On each 482 it also
holds the foreground still for four successive half bits while all five
transmitters have pending timer matches, then checks the complete frames.
Neither compilation nor emulation writes a physical device.

For the **485 MCU**, `make image-485` builds the [four-port bridge](docs/485-uart.md)
as `target/images/485.hex` and `485.bin`. It runs the same Normal and Raw bridge
as the two 482 variants, with a different pin map and an additional stock
485 UART interface. `make check-485` exercises both protocols at both UART rates.

**No target executable may contain a reachable Rust panic.** The board
linker requires the shared bare-metal panic handler, which calls an
intentionally undefined symbol. This applies to every profile and both flash
and SRAM, including direct Cargo builds. If the compiler cannot eliminate a
panic path, the link fails; switching to a reset, halt or immediate abort is
not a fallback. Host-only tools and unit tests retain their normal panic
behavior.

`make check` also links small dev and release test programs with each memory
layout. It verifies that a panic-free program links, and that a reachable
panic or a substitute handler does not. These are link checks, not a claim
that the whole unoptimized application fits in SRAM or that hardware cannot
fault.

The firmware keeps [tRPC method IDs](src/trpc/method.rs),
[native message IDs](src/tn4/message.rs), [block IDs](src/tn4/block.rs)
and [Raw bridge record codes](src/tpck/raw.rs) in separate namespaces.
[Peripheral fields](src/board/lpc2146.rs) follow the
[NXP LPC214x user manual](https://www.nxp.com/docs/en/user-guide/UM10139.pdf).
The synthetic wire vectors in the tests use literal bytes independently
of these definitions.

Use flash for routine hardware tests as well. Build the Python client's
sdist with this firmware revision pinned, then use its
[`tekmar-tn4 update` procedure](https://github.com/jameshilliard/tekmar-tn4#installation-and-updates).
This skips an already-current build and verifies the revision after an update.

### Execution model

The ARM7TDMI port uses two Embassy executors. Reset provides each with a
permanent task slot. The foreground bridge owns UART framing, mode changes,
device decoding, TX admission, ROM handoff and the front panel. It yields after
each bounded service pass. A non-nested IRQ executor can preempt that work
on its own stack. Its software wake is cleared before polling so a wake
during a poll schedules another pass.

Timer0 and Timer1 run the interrupt-level link task. Each physical port
has a capture channel (CAPn) and a match channel (MRn) on the same free-
running 1 MHz timer. A captured transition recenters the bit clock. The
next match samples a bit or changes the output. A stable idle or stuck
line needs no periodic interrupt; its next edge wakes the receiver.

The interrupt task removes stuffing and checks CRC and framing. After a
valid CRC delimiter it drives an eligible ACK for one bit. Normal-mode
faults can drive a six-bit recovery flag. Raw mode does not send recovery
flags and only ACKs on explicitly selected ports. An active sender owns
its line: the gateway never acknowledges its own frame. Both response
edges use the original slot boundaries, not foreground service times.

After the foreground drives SOF, the interrupt task owns the existing
sender slot. It alternates sampling and driving every 1,250 us. Active
frames cannot be cancelled or replaced. The IRQ releases the pin on
completion, arbitration loss or a missed deadline. A Normal transmit
fault can schedule recovery without waiting for the foreground.

After servicing the lines the bridge checks the independent 1 MHz PWM
counter for a panel sample, even under UART backpressure. Samples are at
least 20 ms apart across counter wraps. A delayed pass takes one physical
sample, not several catch-up samples.

Each port retains one complete frame or invalid capture for the foreground.
An overrun preserves the older record, flags capture loss and requests
cache repair. The foreground processes records before publishing transmit
results. It rechecks the line before admitting a sender so an unread
report or an in-progress response cannot be overtaken.

`make check-ram` optionally builds and emulates an SRAM-linked image at
`0x40001000` while the firmware fits its 24 KiB region. This is not a CI or
release requirement. `make ram-trial BOARD=482-late` only builds it.
Choose the matching board; output is `target/ram/<board>.bin`.
This is **not a flash image**. On an unprotected part, after verifying a backup,
ISP can write the binary to RAM, read it back for comparison, and use Go in ARM
mode at `0x40001000`. This exercises the protocol on real hardware without any
flash erase/program command. Power cycling normally returns to the application
installed in flash, not the RAM trial.

Each release flash image also carries the same small, SRAM-linked ISP
inspector for the [Python installer](https://github.com/jameshilliard/tekmar-tn4).
It is data to the running application, not a second bootloader. In an
already confirmed, unprotected LPC2146 ROM session the host uploads the
packaged inspector and verifies it in SRAM before execution.
`HASH` returns SHA-256 of physical flash from zero to a specified end;
`DUMP` hashes all 256 KiB and also returns the 64 application-vector
bytes overlaid by ROM ISP. The host reads the remainder with ordinary
ISP reads and verifies it against the full digest before saving a backup.
Both operations return directly to ROM ISP. Neither starts the flash
application, erases a sector, or writes flash. See [NXP UM10139,
chapter 21](https://www.nxp.com/docs/en/user-guide/UM10139.pdf#page=298).

The Python host tools use asyncio and serialx. In a fresh ISP session,
`uv run --script tools/backup.py PORT STOCK.bin NEW_DIRECTORY` reads user
flash twice at 9600 baud, verifies the data checksums and checks the chip ID.
Use a flat binary converted from the correct vendor HEX. A separate restore
image uses its first 64 bytes only when the rest of the vendor application
matches both reads; both raw reads are retained. This helper never unlocks,
erases or programs the device.

After the backup finishes successfully, the ROM remains synchronized at 9600
with echo off. In that same session (no power cycle), run
`uv run --script tools/ram_trial.py --board 482-late PORT target/ram/482-late.bin`.
The helper rejects flash-linked images, checks the part ID, uploads to SRAM
only, reads it back, and runs the verified bytes. It checks the application
identity, requests ISP and checks the part ID again in the new ROM session.
Power-cycle normally after the trial. No erase, flash copy or persistent
installation is part of this test.

## Bench use

For the `board.py frames`, `probe`, and `send` commands,
see the [interface map and capture procedure](docs/interfaces.md).
For frame headers, checksum, payloads and the 483 message-ID catalog, see
the [native tN4 wire reference](docs/tn4-frames.md).

Use a **spare gateway disconnected from the tN4 buses**. Before the first
write, retain a verified backup and the stock HEX for that unit's lot.
Close any process using the serial adapter. Initial installation from
stock still requires [tekmar's Test-button ISP procedure](https://www.watts.com/our-story/brands/tekmar/482firmware).
Use the built `.hex`, erase only needed sectors, verify the write, then
power-cycle without Test. Neither the build nor the helper flashes a device.

```sh
PORT='/dev/serial/by-id/<your-adapter-id>'
uv run --script tools/board.py identify "$PORT"
uv run --script tools/board.py enter-isp "$PORT"
```

The application starts in Normal mode at 9600 baud, 8N1, without flow
control. A host at that rate can send its first TPCK request immediately. At
other fixed rates the helper uses [TPCK baud acquisition](docs/tpck-bridge.md#baud-acquisition).
The helper
uses BridgeCapabilities to identify the application. FirmwareBuild reports
the image's target model, board profile, and full Git commit ID (or
`unversioned`). The same [52-byte record](docs/tpck-bridge.md#firmware-identity)
is readable from ROM ISP before programming. See the wire reference for the
encoded requests and the limits of Normal-mode support.

The firmware update request drains its binary reply, returns the peripheral
clock to the 12 MHz crystal and invokes ROM ISP. The ROM has its own
handshake: select the programming baud before sending its initial `?`.
The helper never erases or programs flash. To verify ROM entry without a
write, use `lpc21isp -detectonly "$PORT" 9600 12000` and check for LPC2146
part ID `0x0402ff23`. Power cycling without Test restarts the application in
flash. Use physical ISP entry when the installed application does not
support the handoff. Only trusted clients should have access to this link.

Register and boot contracts: [NXP UM10139](https://www.nxp.com/docs/en/user-guide/UM10139.pdf),
chapters 4 and 9, and sections 21.4.2, 21.4.11-12 and 21.9.8.

### Fixed baud for ROM ISP

On the 12 MHz gateway with ROM 2.13 and the Prolific USB-RS232 adapter,
use **187500 baud, 8N1** from the initial `?` through the last ISP command.
The ROM accepts this rate by autobaud; do not send a `B` (Set Baud Rate)
command. This is a bench-tested rate for this combination, not a guarantee
for other clocks or adapters.

See the [ROM ISP baud table](docs/rom-isp-baud.md) for all six documented settings,
direct autobaud tests, and the host rates that worked after a baud change.

At that fixed rate, three 4096-byte SRAM uploads read back byte-for-byte and
48 KiB of flash matched the backup. Back-to-back uploads elicited `RESEND`
even with XON/XOFF enabled. The passing upload used no flow control, waited
one line's wire time (10 bits per byte, including CRLF) plus 2 ms after each
UU-encoded line, and checked each block's checksum reply.
