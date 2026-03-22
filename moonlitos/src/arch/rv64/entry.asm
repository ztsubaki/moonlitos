    .section .text.entry
    .globl _start
_start:
    la sp, estack
    call os_main
