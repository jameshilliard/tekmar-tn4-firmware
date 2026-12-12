ENTRY(_start)
EXTERN(__tekmar_no_panic_guard)
ASSERT(DEFINED(__tekmar_no_panic_guard), "missing target panic guard")
MEMORY {
    /* Custom installer checks ownership of sector 9 before any erase. */
    IMAGE (rx) : ORIGIN = DEFINED(__ram_trial) ? 0x40001000 : 0,
                 LENGTH = DEFINED(__ram_trial) ? 24K : 96K
    /* Leave the bottom 0x200 and top 0x120 bytes to the bootloader. */
    LOW (rw) : ORIGIN = 0x40000200, LENGTH = 0xe00
    RAM (rw) : ORIGIN = DEFINED(__ram_trial) ? 0x40007000 : 0x40001000,
               LENGTH = DEFINED(__ram_trial) ? 0xee0 : 0x6ee0
    AUX (rw) : ORIGIN = 0x7fd00000, LENGTH = 8K
}
SECTIONS {
    .vectors ORIGIN(IMAGE) : { KEEP(*(.vectors)) } > IMAGE
    .firmware_info ORIGIN(IMAGE) + 0x100 : { KEEP(*(.firmware_info)) } > IMAGE
    .crp ORIGIN(IMAGE) + 0x1fc : { LONG(0xffffffff) } > IMAGE
    .text : {
        *(.text.startup) *(.text .text.*)
        *(.rodata .rodata.*)
    } > IMAGE
    .ARM.exidx : { *(.ARM.exidx*) } > IMAGE
    .data : ALIGN(4) {
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(4);
        __data_end = .;
    } > RAM AT > IMAGE
    __data_load = LOADADDR(.data);
    .main_bss (NOLOAD) : ALIGN(4) {
        __main_start = .;
        *(.bss.inventory .bss.error_book .bss.traffic .bss.normal_reads .bss.cache_state)
        . = ALIGN(4);
        __main_end = .;
    } > RAM
    .low_bss (NOLOAD) : ALIGN(4) {
        __low_start = .;
        *(.low_bss)
        . = ALIGN(4);
        __low_end = .;
    } > LOW
    .bss (NOLOAD) : ALIGN(4) {
        __bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > AUX
    /* ARM7 has a banked IRQ stack pointer. IRQ handlers never nest. */
    __irq_stack_top = ORIGIN(RAM) + LENGTH(RAM);
    /* Keep 3456 bytes for both stacks; the IRQ now also verifies frames. */
    __stack_top = __irq_stack_top - 512;
    ASSERT(SIZEOF(.vectors) == 64, "bad ARM7 vector table")
    ASSERT(__main_end + 2944 <= __stack_top, "not enough foreground stack")
    /DISCARD/ : { *(.ARM.extab*) *(.eh_frame*) }
}
