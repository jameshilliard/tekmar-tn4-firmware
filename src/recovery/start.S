/* The only code run before the application has passed its integrity check. */
.syntax unified
.cpu arm7tdmi
.arm
.equ APP, 0x1000
.equ MAMCR, 0xe01fc000
.equ MAMTIM, 0xe01fc004
.equ MAM_FULL, 2
.equ MAM_FETCH_CLOCKS_48MHZ, 3
.equ MEMMAP, 0xe01fc040
.equ USER_FLASH, 1
.equ STACK_TOP, 0x40007000
.equ VECTOR_BYTES, 64
.equ IAP_ENTRY, 0x7ffffff1
.equ REINVOKE_ISP, 57
.equ ISP_RESULT, 0x40004000

.section .vectors,"ax",%progbits
.rept 5
    ldr pc, [pc, #24]
.endr
    .word (-(7 * 0xe59ff018)) & 0xffffffff
    ldr pc, [pc, #24]
    ldr pc, [pc, #24]
    .word _recovery_start
/* Forward exceptions to the relocated ARM vectors, preserving all registers. */
.irp offset,4,8,12,16,20,24,28
    .word APP + \offset
.endr

.section .text.entry,"ax",%progbits
.global _recovery_start
.type _recovery_start,%function
_recovery_start:
    msr cpsr_c, #0xd3
    /* LPC214x MAM.1: no SRAM, including stack accesses, before full MAM. */
    ldr r0, =MAMCR
    mov r1, #0
    str r1, [r0]
    ldr r2, =MAMTIM
    mov r1, #MAM_FETCH_CLOCKS_48MHZ
    str r1, [r2]
    mov r1, #MAM_FULL
    str r1, [r0]
    ldr r0, =MEMMAP
    mov r1, #USER_FLASH
    str r1, [r0]
    ldr r2, [r0]
    and r2, r2, #3
    cmp r2, r1
    bne recovery_isp

    /* Pass the physical vectors by value in SRAM, not a null Rust reference. */
    ldr sp, =STACK_TOP - VECTOR_BYTES
    mov r0, sp
    mov r1, #0
1:  ldr r2, [r1]
    str r2, [r0, r1]
    add r1, r1, #4
    cmp r1, #VECTOR_BYTES
    bne 1b
    adr lr, checked
    ldr r2, =verify_application
    bx r2
checked:
    cmp r0, #1
    moveq pc, #APP
recovery_isp:
    /* Still on the crystal, with IRQ and FIQ masked. */
    adr r0, isp_command
    ldr r1, =ISP_RESULT
    ldr r2, =IAP_ENTRY
    ldr r3, =MAMCR
    mov r4, #0
    str r4, [r3]
    bx r2
isp_command:
    .word REINVOKE_ISP, 0, 0, 0, 0
    .ltorg
