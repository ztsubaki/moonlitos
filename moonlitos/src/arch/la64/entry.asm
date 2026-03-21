    .section .text.entry
    .globl _start
_start:
    la.global $t0 , estack
    move $sp, $t0
    bl os_main
