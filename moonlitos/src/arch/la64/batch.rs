use core::{
    arch::global_asm,
    mem::{align_of, offset_of, size_of},
};

use crate::arch::TrapFrame;

const _: () = {
    assert!(offset_of!(TrapFrame, pc) == 256);
    assert!(offset_of!(TrapFrame, status) == 264);
    assert!(offset_of!(TrapFrame, cause) == 272);
    assert!(offset_of!(TrapFrame, bad_addr) == 280);
    assert!(align_of::<TrapFrame>() <= 16);
};

global_asm!(
    include_str!("batch.asm"),
    frame_size = const size_of::<TrapFrame>(),
    frame_pc = const offset_of!(TrapFrame, pc),
    frame_status = const offset_of!(TrapFrame, status),
    frame_cause = const offset_of!(TrapFrame, cause),
    frame_bad_addr = const offset_of!(TrapFrame, bad_addr),
    frame_fpr = const offset_of!(TrapFrame, fpr),
    frame_fcsr = const offset_of!(TrapFrame, fcsr),
    frame_fcc = const offset_of!(TrapFrame, fcc),
);

unsafe extern "C" {
    pub(crate) fn batch_init() -> usize;
    pub(crate) fn batch_idle();
    pub(crate) fn batch_switch(save_sp: *mut usize, next_sp: usize);
    pub(crate) fn batch_first_user() -> !;
}
