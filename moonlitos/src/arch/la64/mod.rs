pub mod mmu;
pub mod pagetable;

use core::arch::global_asm;

global_asm!(include_str!("entry.asm"));

pub static ARCH_NAME: &str = "LoongArch 64";
