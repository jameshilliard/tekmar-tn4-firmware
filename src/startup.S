.syntax unified
.cpu arm7tdmi
.arm

.equ MAMCR, 0xe01fc000
.equ MAMTIM, 0xe01fc004
.equ MAM_DISABLED, 0
.equ MAM_FULL, 2
.equ MAM_FETCH_CLOCKS_48MHZ, 3

.section .vectors,"ax",%progbits
/* Every instruction loads the handler from the corresponding word at +32. */
.rept 5
    ldr pc, [pc, #24]
.endr
    .word (-(7 * 0xe59ff018)) & 0xffffffff
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    .word _start
.rept 5
    .word fault_halt
.endr
    .word arm7_irq
    .word fault_halt

.section .text.startup,"ax",%progbits
.global _start
.type _start,%function
_start:
    msr cpsr_c, #0xd3          /* Supervisor mode, IRQ and FIQ masked. */
    bl arm7_enable_mam         /* LPC214x MAM.1: before any SRAM access. */
    msr cpsr_c, #0xd2          /* Initialize banked IRQ SP, still masked. */
    ldr sp, =__irq_stack_top
    msr cpsr_c, #0xd3
    ldr sp, =__stack_top
    ldr r0, =__data_load
    ldr r1, =__data_start
    ldr r2, =__data_end
1:  cmp r1, r2
    ldrlo r3, [r0], #4
    strlo r3, [r1], #4
    blo 1b
    /* UM10139 Table 31: power the LPC2146 auxiliary SRAM before use. */
    ldr r0, =0xe01fc0c4
    ldr r1, [r0]
    orr r1, r1, #0x80000000
    str r1, [r0]
    mov r3, #0
    ldr r1, =__main_start
    ldr r2, =__main_end
4:  cmp r1, r2
    strlo r3, [r1], #4
    blo 4b
    ldr r1, =__low_start
    ldr r2, =__low_end
3:  cmp r1, r2
    strlo r3, [r1], #4
    blo 3b
    ldr r1, =__bss_start
    ldr r2, =__bss_end
2:  cmp r1, r2
    strlo r3, [r1], #4
    blo 2b
    ldr r0, =BOOT_EXECUTOR
    ldr r1, =firmware_main
    bx r1
.size _start, .-_start

/* UM10139 3.9. No stack or SRAM, including while acceleration is off. */
.global arm7_enable_mam
.type arm7_enable_mam,%function
arm7_enable_mam:
    ldr r0, =MAMCR
    ldr r1, =MAMTIM
    mov r2, #MAM_DISABLED
    str r2, [r0]
    mov r2, #MAM_FETCH_CLOCKS_48MHZ
    str r2, [r1]
    mov r2, #MAM_FULL
    str r2, [r0]
    bx lr
.size arm7_enable_mam, .-arm7_enable_mam

/* Thumb-1 has no CPSR access. These leaves return to either instruction set. */
.global arm7_mask_interrupts
.type arm7_mask_interrupts,%function
arm7_mask_interrupts:
    mrs r0, cpsr
    orr r1, r0, #0xc0
    msr cpsr_c, r1
    bx lr
.size arm7_mask_interrupts, .-arm7_mask_interrupts

.global arm7_restore_interrupts
.type arm7_restore_interrupts,%function
arm7_restore_interrupts:
    msr cpsr_c, r0
    bx lr
.size arm7_restore_interrupts, .-arm7_restore_interrupts

.global arm7_enable_irq
.type arm7_enable_irq,%function
arm7_enable_irq:
    mrs r0, cpsr
    bic r0, r0, #0x80          /* Leave FIQ masked. */
    msr cpsr_c, r0
    bx lr
.size arm7_enable_irq, .-arm7_enable_irq

/* Non-nested IRQ: SPSR_irq preserves the interrupted ARM/Thumb state.
   The interrupted code has no call site, so save all caller-saved GPRs. */
.global arm7_irq
.type arm7_irq,%function
arm7_irq:
    stmdb sp!, {r0-r3, r12, lr}
    ldr r0, =poll_irq
    mov lr, pc
    bx r0
    ldmia sp!, {r0-r3, r12, lr}
    subs pc, lr, #4
.size arm7_irq, .-arm7_irq

.global rom_iap
.type rom_iap,%function
rom_iap:
    /* ARMv4T interworking: r0/r1 point to command/result tables. */
    /* Preserve the original ISP handoff: crystal clock, MAM disabled. */
    ldr r2, =MAMCR
    mov r3, #MAM_DISABLED
    str r3, [r2]
    adr lr, fault_halt
    ldr r2, =0x7ffffff1
    bx r2
.size rom_iap, .-rom_iap

fault_halt:
    b fault_halt
    .ltorg
