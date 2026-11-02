    .section .text.entry
    .globl _start
_start:
    la.global $t0 , estack
    move $sp, $t0

    # Clear BSS
    la.global $t0, sbss
    la.global $t1, ebss
1:  bgeu $t0, $t1, 2f
    st.d $zero, $t0, 0
    addi.d $t0, $t0, 8
    b 1b
2:  bl os_main
