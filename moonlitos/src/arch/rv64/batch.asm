    # TrapFrame offsets, checked by arch::TrapFrame's layout assertions.
    .equ TF_PC, 256
    .equ TF_STATUS, 264
    .equ TF_CAUSE, 272
    .equ TF_BAD_ADDR, 280
    .equ TF_FPR, {frame_fpr}
    .equ TF_FCSR, {frame_fcsr}
    .equ TF_SIZE, {frame_size}

    .equ SSTATUS_SIE, 1 << 1
    .equ SSTATUS_SPIE, 1 << 5
    .equ SSTATUS_SPP, 1 << 8
    .equ SSTATUS_VS, 3 << 9
    .equ SSTATUS_FS, 3 << 13
    .equ SSTATUS_FS_CLEAN, 2 << 13
    .equ SSTATUS_SUM, 1 << 18

    .section .text.batch, "ax", @progbits
    .option push
    .option norelax
    .p2align 2
    .macro user_fpr op
        .set offset, TF_FPR
        .irp reg,f0,f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14,f15,f16,f17,f18,f19,f20,f21,f22,f23,f24,f25,f26,f27,f28,f29,f30,f31
            \op \reg, offset(sp)
            .set offset, offset + 8
        .endr
    .endm

    .globl batch_init
    .type batch_init, @function
batch_init:
    csrci sstatus, SSTATUS_SIE
    # Enable only STIE. From U-mode this is deliverable even with SIE=0;
    # while in S-mode SIE=0 keeps the kernel non-preemptible.
    li t0, 1 << 5
    csrw sie, t0
    lla t0, .Lbatch_kernel_regs
    sd gp, 0(t0)
    sd tp, 8(t0)
    csrw sscratch, zero
    lla t1, .Lbatch_vector
    csrw stvec, t1

    csrr a0, sstatus
    li t1, SSTATUS_SPIE | SSTATUS_SPP | SSTATUS_VS | SSTATUS_FS | SSTATUS_SUM
    not t1, t1
    and a0, a0, t1
    li t1, SSTATUS_FS_CLEAN
    or a0, a0, t1
    ret
    .size batch_init, . - batch_init

    .globl batch_idle
    .type batch_idle, @function
batch_idle:
    # WFI wakes on locally enabled STIP even with sstatus.SIE clear.
    # Do not enter the supervisor exception path or enable preemption.
1:  csrr t0, sip
    andi t0, t0, 1 << 5
    bnez t0, 2f
    wfi
    j 1b
2:  ret
    .size batch_idle, . - batch_idle

    # void batch_switch(usize *save_sp, usize next_sp)
    # KernelContext = ra, 12 saved GPRs, 12 saved FPRs, FCSR.
    .p2align 2
    .globl batch_switch
    .type batch_switch, @function
batch_switch:
    li t0, SSTATUS_FS
    csrs sstatus, t0
    addi sp, sp, -208
    sd ra, 0(sp)
    .set offset, 8
    .irp reg,s0,s1,s2,s3,s4,s5,s6,s7,s8,s9,s10,s11
        sd \reg, offset(sp)
        .set offset, offset + 8
    .endr
    .irp reg,fs0,fs1,fs2,fs3,fs4,fs5,fs6,fs7,fs8,fs9,fs10,fs11
        fsd \reg, offset(sp)
        .set offset, offset + 8
    .endr
    frcsr t0
    sd t0, 200(sp)
    sd sp, 0(a0)
    mv sp, a1
    ld t0, 200(sp)
    fscsr t0
    ld ra, 0(sp)
    .set offset, 8
    .irp reg,s0,s1,s2,s3,s4,s5,s6,s7,s8,s9,s10,s11
        ld \reg, offset(sp)
        .set offset, offset + 8
    .endr
    .irp reg,fs0,fs1,fs2,fs3,fs4,fs5,fs6,fs7,fs8,fs9,fs10,fs11
        fld \reg, offset(sp)
        .set offset, offset + 8
    .endr
    addi sp, sp, 208
    ret
    .size batch_switch, . - batch_switch

    .globl batch_first_user
    .type batch_first_user, @function
batch_first_user:
    fence.i                       # Initial ELF or newly copied text pages.
    j .Lrestore_user
    .size batch_first_user, . - batch_first_user

    # Direct stvec target; sscratch is the trusted stack top in U-mode and
    # zero while running the S-mode handler. During the handoff it holds the
    # interrupted sp only until t0 can be saved on the resident kernel stack.
    .p2align 2
.Lbatch_vector:
    csrrw sp, sscratch, sp
    beqz sp, .Lkernel_trap
    addi sp, sp, -TF_SIZE
    sd t0, 40(sp)
    csrrw t0, sscratch, zero
    sd t0, 16(sp)

    csrr t0, sstatus
    sd t0, TF_STATUS(sp)
    # The entry/return stubs can still be in S-mode with sscratch armed.
    andi t0, t0, SSTATUS_SPP
    bnez t0, .Lkernel_trap

    sd zero, 0(sp)
    sd ra,    8(sp)
    sd gp,   24(sp)
    sd tp,   32(sp)
    sd t1,   48(sp)
    sd t2,   56(sp)
    sd s0,   64(sp)
    sd s1,   72(sp)
    sd a0,   80(sp)
    sd a1,   88(sp)
    sd a2,   96(sp)
    sd a3,  104(sp)
    sd a4,  112(sp)
    sd a5,  120(sp)
    sd a6,  128(sp)
    sd a7,  136(sp)
    sd s2,  144(sp)
    sd s3,  152(sp)
    sd s4,  160(sp)
    sd s5,  168(sp)
    sd s6,  176(sp)
    sd s7,  184(sp)
    sd s8,  192(sp)
    sd s9,  200(sp)
    sd s10, 208(sp)
    sd s11, 216(sp)
    sd t3,  224(sp)
    sd t4,  232(sp)
    sd t5,  240(sp)
    sd t6,  248(sp)

    csrr t0, sepc
    sd t0, TF_PC(sp)
    csrr t0, scause
    sd t0, TF_CAUSE(sp)
    csrr t0, stval
    sd t0, TF_BAD_ADDR(sp)

    lla t0, .Lbatch_kernel_regs
    ld gp, 0(t0)
    ld tp, 8(t0)
    li s0, 0                      # End the kernel frame-pointer chain here.
    # Save all user FP state before entering Rust (LP64D). Do not run the
    # kernel with the user's accrued exception flags or rounding mode.
    li t0, SSTATUS_FS
    csrs sstatus, t0
    user_fpr fsd
    frcsr t0
    sd t0, TF_FCSR(sp)
    fscsr zero
    mv a0, sp
    call batch_trap
.Lrestore_user:
    call batch_account_user

    # Kernel FP is enabled on both this path and batch_first_user. Restore
    # after the last kernel call and before installing the saved sstatus.
    user_fpr fld
    ld t0, TF_FCSR(sp)
    fscsr t0

    # scause/stval are diagnostic only; sret consumes sepc and sstatus.
    ld t0, TF_PC(sp)
    csrw sepc, t0
    ld t0, TF_STATUS(sp)
    csrw sstatus, t0

    ld ra,    8(sp)
    ld gp,   24(sp)
    ld tp,   32(sp)
    ld t1,   48(sp)
    ld t2,   56(sp)
    ld s0,   64(sp)
    ld s1,   72(sp)
    ld a0,   80(sp)
    ld a1,   88(sp)
    ld a2,   96(sp)
    ld a3,  104(sp)
    ld a4,  112(sp)
    ld a5,  120(sp)
    ld a6,  128(sp)
    ld a7,  136(sp)
    ld s2,  144(sp)
    ld s3,  152(sp)
    ld s4,  160(sp)
    ld s5,  168(sp)
    ld s6,  176(sp)
    ld s7,  184(sp)
    ld s8,  192(sp)
    ld s9,  200(sp)
    ld s10, 208(sp)
    ld s11, 216(sp)
    ld t3,  224(sp)
    ld t4,  232(sp)
    ld t5,  240(sp)
    ld t6,  248(sp)

    addi t0, sp, TF_SIZE
    csrw sscratch, t0
    ld t0, 40(sp)
    ld sp, 16(sp)
    sret

.Lkernel_trap:
    # This path never returns. Discard the interrupted sp and any user gp/tp
    # that may already be live in the entry or return stubs.
    csrw sscratch, zero
    lla sp, estack
    lla t0, .Lbatch_kernel_regs
    ld gp, 0(t0)
    ld tp, 8(t0)
    li s0, 0
    li t0, SSTATUS_FS
    csrs sstatus, t0
    csrr a0, sepc
    csrr a1, scause
    csrr a2, stval
    call batch_kernel_trap
    .option pop

    .section .bss.batch_regs, "aw", @nobits
    .p2align 3
.Lbatch_kernel_regs:
    .zero 16                     # Trusted gp and tp for this single hart.
