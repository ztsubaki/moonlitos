mod batch;
pub mod mmu;
pub mod pagetable;
mod timer;

pub(crate) use batch::{batch_first_user, batch_idle, batch_init, batch_switch};
pub(crate) use timer::Timer;

use core::arch::global_asm;

global_asm!(include_str!("entry.asm"));

pub static ARCH_NAME: &str = "LoongArch 64";
