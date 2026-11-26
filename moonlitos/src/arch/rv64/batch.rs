use core::{
    arch::global_asm,
    mem::{offset_of, size_of},
};

use crate::arch::TrapFrame;

global_asm!(
    include_str!("batch.asm"),
    frame_size = const size_of::<TrapFrame>(),
    frame_fpr = const offset_of!(TrapFrame, fpr),
    frame_fcsr = const offset_of!(TrapFrame, fcsr),
);

unsafe extern "C" {
    pub(crate) fn batch_init() -> usize;
    pub(crate) fn batch_idle();
    pub(crate) fn batch_switch(save_sp: *mut usize, next_sp: usize);
    pub(crate) fn batch_first_user() -> !;
}
