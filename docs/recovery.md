# Recovery and boot

The LPC2146 ROM checks only the sum of its eight vector words. A valid
sum can survive a partially written application. Sector zero therefore
contains an independent verifier, linked without the gateway application
or its revision. See [NXP UM10139, chapter 21](https://www.nxp.com/docs/en/user-guide/UM10139.pdf#page=297).

| Flash location | Contents |
| --- | --- |
| 0x0000 | ROM-valid vectors. Reset enters recovery; exceptions forward to the relocated vectors. |
| 0x0100 | `TN4BOOT1`, board model and hardware profile (two little-endian u16s). |
| 0x01FC | Erased protection word. |
| 0x0200 | ARM reset entry, Thumb verifier and ROM ISP handoff, all below 0x0FE0. |
| 0x0FE0 | SHA-256 of bytes 0 through 0x0FDF, including physical vectors and the board tag. |
| 0x1000 | Application vectors. |
| 0x1040 | Complete sealed image length in bytes (little-endian u32). |
| 0x1100 | [FirmwareBuild record](tpck-bridge.md#firmware-identity), including the revision. |
| 0x1200 | Start of application code. |
| Last 44 bytes | `TN4IMG01`, optional inspector size (little-endian u32), SHA-256. |

On reset, interrupts remain masked. Recovery enables full flash acceleration
before accessing RAM, maps physical flash, checks the board and length, and
hashes bytes from zero to the start of the final 32-byte digest. It includes
the physical vectors, both headers and any packaged inspector. Only a match
enters the application. Otherwise the verifier invokes ROM IAP command 57
on the crystal clock. A host can then identify the gateway through ISP.
This detects accidental corruption; it is not image authentication or rollback.

The installer leaves a matching recovery sector alone. First installation
and automatic replacement of a different verified recovery sector program and compare
the replacement body before committing its first 256 bytes. While those
bytes are erased the ROM sees an invalid vector checksum and selects ISP.
Neither ROM nor software can guarantee recovery from every interruption
during the sector erase or the final vector programming operation. ISP
availability also does not establish the board identity.

The sector digest is independent of the application revision. The installer
verifies it against physical flash before trusting the hardware profile.
This works even when the application is missing and does not need a history
of recovery builds. Stock images lack this record and require a known
complete application fingerprint.

`make check` boots the combined images and tests an erased or incomplete
application, invalid lengths, changed vectors, code and digest, and
resealed wrong-board headers. Rejected images must reach ROM ISP without
executing any instruction outside recovery first.
