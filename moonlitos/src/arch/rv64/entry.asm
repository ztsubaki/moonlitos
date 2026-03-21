    .section .text.entry
    .globl _start
_start:
    la sp, estack
    call os_main

    .section .bss.kstack
    .space 1024*64 // 64KB kernel stack
