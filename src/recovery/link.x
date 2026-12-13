ENTRY(_recovery_start)
EXTERN(__tekmar_no_panic_guard)
ASSERT(DEFINED(__tekmar_no_panic_guard), "missing target panic guard")
__flash_tail = 0x40;
/* The final SHA-256 is attached after binding the board. */
MEMORY { BOOT (rx) : ORIGIN = 0, LENGTH = 4K - 32 }
SECTIONS {
    .vectors 0 : { KEEP(*(.vectors)) } > BOOT
    ASSERT(SIZEOF(.vectors) == 64, "bad recovery vectors")
    /* The image builder binds the board at 0x100. Leave CRP erased. */
    .entry 0x200 : { KEEP(*(.text.entry)) } > BOOT
    .text : { *(.text .text.*) *(.rodata .rodata.*) } > BOOT
    .ARM.exidx : { *(.ARM.exidx*) } > BOOT
    .data : { *(.data .data.* .bss .bss.* COMMON) } > BOOT
    ASSERT(SIZEOF(.data) == 0, "recovery must not depend on initialized RAM")
    /* Never put the variable application revision into the recovery sector. */
    /DISCARD/ : { *(.firmware_info) *(.ARM.extab*) *(.eh_frame*) }
}
