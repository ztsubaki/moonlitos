use core::mem::{offset_of, size_of};

#[cfg(target_arch = "riscv64")]
pub mod rv64;

#[cfg(target_arch = "riscv64")]
pub use rv64::*;

#[cfg(target_arch = "loongarch64")]
pub mod la64;

#[cfg(target_arch = "loongarch64")]
pub use la64::*;

const TICKS_PER_SECOND: u64 = 100; // 10 ms per dispatch.

/// Publish newly written instructions on the current core before user entry.
pub(crate) fn sync_user_text() {
    unsafe {
        #[cfg(target_arch = "riscv64")]
        core::arch::asm!("fence.i", options(nostack));
        #[cfg(target_arch = "loongarch64")]
        core::arch::asm!("dbar 0", "ibar 0", options(nostack));
    }
}

/// User integer and scalar floating-point context; vector state stays disabled.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub(crate) struct TrapFrame {
    pub(crate) gpr: [usize; 32],
    pub(crate) pc: usize,
    pub(crate) status: usize,
    pub(crate) cause: usize,
    pub(crate) bad_addr: usize,
    pub(crate) fpr: [u64; 32],
    pub(crate) fcsr: u64,
    #[cfg(target_arch = "loongarch64")]
    pub(crate) fcc: [u8; 8],
}

const _: () = {
    assert!(offset_of!(TrapFrame, pc) == 256);
    assert!(offset_of!(TrapFrame, status) == 264);
    assert!(offset_of!(TrapFrame, cause) == 272);
    assert!(offset_of!(TrapFrame, bad_addr) == 280);
    assert!(offset_of!(TrapFrame, fpr) == 288);
    assert!(offset_of!(TrapFrame, fcsr) == 544);
    #[cfg(target_arch = "loongarch64")]
    assert!(offset_of!(TrapFrame, fcc) == 552);
    assert!(size_of::<TrapFrame>() == 560);
};

#[cfg(target_arch = "riscv64")]
const REGISTERS: (usize, usize, usize) = (2, 10, 17);
#[cfg(target_arch = "loongarch64")]
const REGISTERS: (usize, usize, usize) = (3, 4, 11);
pub(crate) const SP: usize = REGISTERS.0;
pub(crate) const A0: usize = REGISTERS.1;
pub(crate) const A7: usize = REGISTERS.2;

impl TrapFrame {
    pub(crate) fn user_entry(pc: usize, sp: usize, status: usize) -> Self {
        let mut gpr = [0; 32];
        gpr[SP] = sp;
        Self {
            gpr,
            pc,
            status,
            cause: 0,
            bad_addr: 0,
            fpr: [0; 32],
            fcsr: 0,
            #[cfg(target_arch = "loongarch64")]
            fcc: [0; 8],
        }
    }

    pub(crate) fn is_syscall(&self) -> bool {
        #[cfg(target_arch = "riscv64")]
        return self.status & (1 << 8) == 0 && self.cause == 8;
        #[cfg(target_arch = "loongarch64")]
        return self.status & 3 == 3 && (self.cause >> 16) & 0x3f == 0xb;
    }
}

/// Callee-saved kernel state on a suspended stack. The switch routine needs
/// only its SP. LA64 leaves unused GPR/FPR slots untouched.
#[repr(C, align(16))]
pub(crate) struct KernelContext {
    ra: usize,
    gpr: [usize; 12],
    fpr: [u64; 12],
    fcsr: usize,
}

const _: () = {
    assert!(offset_of!(KernelContext, fpr) == 104);
    assert!(offset_of!(KernelContext, fcsr) == 200);
    assert!(size_of::<KernelContext>() == 208);
};

impl KernelContext {
    /// `top` must be 16-byte aligned with room for the saved context below it.
    pub(crate) unsafe fn seed(top: usize, entry: usize) -> usize {
        let context = (top as *mut Self).wrapping_sub(1);
        unsafe {
            context.write_bytes(0, 1);
            (&raw mut (*context).ra).write(entry);
        }
        context as usize
    }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = ".bss.stack")]
static BOOT_STACK: [u8; 64 * 1024] = [0; 64 * 1024];
