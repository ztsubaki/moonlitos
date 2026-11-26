    # Normal exception state; the TLB refill handler only uses TLBRSAVE.
    .equ .LCRMD,   0x0
    .equ .LPRMD,   0x1
    .equ .LEUEN,   0x2
    .equ .LECFG,   0x4
    .equ .LESTAT,  0x5
    .equ .LERA,    0x6
    .equ .LBADV,   0x7
    .equ .LEENTRY, 0xc
    .equ .LKSP,    0x30             # SAVE0: trusted stack top (zero on fatal entry)
    .equ .LKTP,    0x31             # SAVE1: trusted thread pointer
    .equ .LSAVED_T0, 0x32           # SAVE2: r12 before inspecting PRMD

    .pushsection .text.la64_batch, "ax", @progbits
    .macro user_fpr op
        .set offset, {frame_fpr}
        .irp reg,$f0,$f1,$f2,$f3,$f4,$f5,$f6,$f7,$f8,$f9,$f10,$f11,$f12,$f13,$f14,$f15,$f16,$f17,$f18,$f19,$f20,$f21,$f22,$f23,$f24,$f25,$f26,$f27,$f28,$f29,$f30,$f31
            \op \reg, $sp, offset
            .set offset, offset + 8
        .endr
    .endm

    .balign 4096
.Lbatch_trap_entry:
    csrwr $t0, .LSAVED_T0
    csrrd $t0, .LPRMD
    andi $t0, $t0, 3               # PPLV, not the current (PLV0) mode
    beqz $t0, .Lprivileged_trap
    xori $t0, $t0, 3
    bnez $t0, .Lstop                # Not a privilege level used by this kernel

    # SAVE0 supplies this process's trusted stack, never the user SP or TP.
    move $t0, $sp
    csrrd $sp, .LKSP
    addi.d $sp, $sp, -{frame_size}
    st.d $t0,  $sp, 24
    csrrd $t0, .LSAVED_T0
    st.d $t0,  $sp, 96
    st.d $r0,  $sp, 0
    st.d $r1,  $sp, 8
    st.d $r2,  $sp, 16
    st.d $r4,  $sp, 32
    st.d $r5,  $sp, 40
    st.d $r6,  $sp, 48
    st.d $r7,  $sp, 56
    st.d $r8,  $sp, 64
    st.d $r9,  $sp, 72
    st.d $r10, $sp, 80
    st.d $r11, $sp, 88
    st.d $r13, $sp, 104
    st.d $r14, $sp, 112
    st.d $r15, $sp, 120
    st.d $r16, $sp, 128
    st.d $r17, $sp, 136
    st.d $r18, $sp, 144
    st.d $r19, $sp, 152
    st.d $r20, $sp, 160
    st.d $r21, $sp, 168
    st.d $r22, $sp, 176
    st.d $r23, $sp, 184
    st.d $r24, $sp, 192
    st.d $r25, $sp, 200
    st.d $r26, $sp, 208
    st.d $r27, $sp, 216
    st.d $r28, $sp, 224
    st.d $r29, $sp, 232
    st.d $r30, $sp, 240
    st.d $r31, $sp, 248
    csrrd $t0, .LERA
    st.d $t0, $sp, {frame_pc}
    csrrd $t0, .LPRMD
    st.d $t0, $sp, {frame_status}
    csrrd $t0, .LESTAT
    st.d $t0, $sp, {frame_cause}
    csrrd $t0, .LBADV
    st.d $t0, $sp, {frame_bad_addr}

    csrrd $tp, .LKTP
    move $fp, $zero                 # End the kernel frame chain here
    ori $t0, $zero, 1
    csrwr $t0, .LEUEN               # Rust's LP64D code may use kernel FP registers
    # Snapshot user state before kernel code can change it.
    user_fpr fst.d
    movfcsr2gr $t0, $fcsr0
    st.d $t0, $sp, {frame_fcsr}
    movgr2fcsr $fcsr0, $zero
    .set offset, {frame_fcc}
    .irp reg,$fcc0,$fcc1,$fcc2,$fcc3,$fcc4,$fcc5,$fcc6,$fcc7
        movcf2gr $t0, \reg
        st.b $t0, $sp, offset
        .set offset, offset + 1
    .endr
    move $a0, $sp
    bl batch_trap
.Lrestore_user:
    bl batch_account_user
    addi.d $t0, $sp, {frame_size}
    csrwr $t0, .LKSP
    # Both entry paths enable FPE only; leave LSX/LASX disabled.
    user_fpr fld.d
    .set offset, {frame_fcc}
    .irp reg,$fcc0,$fcc1,$fcc2,$fcc3,$fcc4,$fcc5,$fcc6,$fcc7
        ld.bu $t0, $sp, offset
        movgr2cf \reg, $t0
        .set offset, offset + 1
    .endr
    ld.d $t0, $sp, {frame_fcsr}
    movgr2fcsr $fcsr0, $t0

    # Rust owns any ERA adjustment (e.g. to retire a syscall).
    ld.d $t0, $sp, {frame_pc}
    csrwr $t0, .LERA
    ld.d $t0, $sp, {frame_status}
    csrwr $t0, .LPRMD
    ld.d $r1,  $sp, 8
    ld.d $r2,  $sp, 16
    ld.d $r4,  $sp, 32
    ld.d $r5,  $sp, 40
    ld.d $r6,  $sp, 48
    ld.d $r7,  $sp, 56
    ld.d $r8,  $sp, 64
    ld.d $r9,  $sp, 72
    ld.d $r10, $sp, 80
    ld.d $r11, $sp, 88
    ld.d $r12, $sp, 96
    ld.d $r13, $sp, 104
    ld.d $r14, $sp, 112
    ld.d $r15, $sp, 120
    ld.d $r16, $sp, 128
    ld.d $r17, $sp, 136
    ld.d $r18, $sp, 144
    ld.d $r19, $sp, 152
    ld.d $r20, $sp, 160
    ld.d $r21, $sp, 168
    ld.d $r22, $sp, 176
    ld.d $r23, $sp, 184
    ld.d $r24, $sp, 192
    ld.d $r25, $sp, 200
    ld.d $r26, $sp, 208
    ld.d $r27, $sp, 216
    ld.d $r28, $sp, 224
    ld.d $r29, $sp, 232
    ld.d $r30, $sp, 240
    ld.d $r31, $sp, 248
    ld.d $sp,  $sp, 24              # Last memory access; never dereference user SP
    ertn

.Lprivileged_trap:
    # Only the idle stub enables kernel IRQs. Check both the saved PC and
    # exception cause before bypassing the normal fatal kernel trap path.
    csrrd $t0, .LERA
    la.local $t1, .Lidle_begin
    bltu $t0, $t1, .Lkernel_trap
    la.local $t1, .Lidle_end
    bgeu $t0, $t1, .Lkernel_trap
    csrrd $t0, .LESTAT
    bstrpick.d $t1, $t0, 21, 16
    bnez $t1, .Lkernel_trap
    andi $t0, $t0, 1 << 11
    beqz $t0, .Lkernel_trap
    ori $t0, $zero, 1
    csrwr $t0, 0x44               # TICLR: acknowledge the one-shot timer.
    csrwr $zero, .LPRMD           # Return to PLV0 with interrupts masked.
    la.local $t0, .Lidle_end
    csrwr $t0, .LERA
    ertn

.Lkernel_trap:
    # A second fault in the fatal path must not call Rust again.
    move $t0, $zero
    csrwr $t0, .LKSP
    beqz $t0, .Lstop
    la.local $sp, estack
    csrrd $tp, .LKTP
    move $fp, $zero
    ori $t0, $zero, 1
    csrwr $t0, .LEUEN
    csrrd $a0, .LERA
    csrrd $a1, .LESTAT
    csrrd $a2, .LBADV
    bl batch_kernel_trap
.Lstop:
    b .Lstop

    .globl batch_init
    .type batch_init, @function
batch_init:
    ori $t1, $zero, 4
    move $t0, $zero
    csrxchg $t0, $t1, .LCRMD        # IE=0; preserve paging and memory attributes
    li.w $t0, 1 << 11
    csrwr $t0, .LECFG              # VS=0; unmask only the stable timer IRQ
    la.local $t0, estack
    csrwr $t0, .LKSP               # Fatal-entry sentinel before first user task.
    move $t0, $tp
    csrwr $t0, .LKTP
    la.local $t0, .Lbatch_trap_entry
    csrwr $t0, .LEENTRY
    ori $a0, $zero, 7              # Initial PRMD: PPLV=3, PIE=1, PWE=0
    ret
    .size batch_init, . - batch_init

    .globl batch_idle
    .type batch_idle, @function
batch_idle:
    ori $t1, $zero, 4
    move $t0, $t1
    csrxchg $t0, $t1, .LCRMD
.Lidle_begin:
    idle 0
    move $t0, $zero
    csrxchg $t0, $t1, .LCRMD
.Lidle_end:
    ret
    .size batch_idle, . - batch_idle

    # Same 208-byte KernelContext as RV64; LA64 uses 10 GPR and 8 FPR slots.
    .p2align 2
    .globl batch_switch
    .type batch_switch, @function
batch_switch:
    ori $t0, $zero, 1
    csrwr $t0, .LEUEN
    addi.d $sp, $sp, -208
    st.d $ra, $sp, 0
    .set offset, 8
    .irp reg,$fp,$s0,$s1,$s2,$s3,$s4,$s5,$s6,$s7,$s8
        st.d \reg, $sp, offset
        .set offset, offset + 8
    .endr
    .set offset, 104
    .irp reg,$fs0,$fs1,$fs2,$fs3,$fs4,$fs5,$fs6,$fs7
        fst.d \reg, $sp, offset
        .set offset, offset + 8
    .endr
    movfcsr2gr $t0, $fcsr0
    st.d $t0, $sp, 200
    st.d $sp, $a0, 0
    move $sp, $a1
    ld.d $t0, $sp, 200
    movgr2fcsr $fcsr0, $t0
    ld.d $ra, $sp, 0
    .set offset, 8
    .irp reg,$fp,$s0,$s1,$s2,$s3,$s4,$s5,$s6,$s7,$s8
        ld.d \reg, $sp, offset
        .set offset, offset + 8
    .endr
    .set offset, 104
    .irp reg,$fs0,$fs1,$fs2,$fs3,$fs4,$fs5,$fs6,$fs7
        fld.d \reg, $sp, offset
        .set offset, offset + 8
    .endr
    addi.d $sp, $sp, 208
    ret
    .size batch_switch, . - batch_switch

    .globl batch_first_user
    .type batch_first_user, @function
batch_first_user:
    dbar 0
    ibar 0                         # Initial ELF or newly copied text pages.
    b .Lrestore_user
    .size batch_first_user, . - batch_first_user
    .popsection

