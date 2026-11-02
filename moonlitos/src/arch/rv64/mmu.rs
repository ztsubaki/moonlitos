//! Local-hart MMU register operations, separate from inactive table editing.

use core::arch::asm;
use core::ops::Range;

use crate::mm::{
    PAGE_SIZE,
    pagetable::{FlushRequest, KernelPageTable, MapFlags, PagingResult, PhysAddr, VirtAddr},
};

/// Build the boot kernel root from its image and all ordinary RAM ranges.
/// The first range is the kernel image; subsequent ranges cover the remaining
/// full RAM pages, including reserved and pre-allocator RAM. Devices are not mapped.
///
/// # Safety
/// The ranges must describe accessible, page-aligned, non-overlapping RAM, with
/// the first covering the live kernel image. This must run before activating
/// the returned address space.
pub unsafe fn init_kernel_table(ram: &[Range<usize>]) -> PagingResult<KernelPageTable> {
    let mut table = KernelPageTable::new()?;
    let rw = MapFlags::READ | MapFlags::WRITE;
    for (index, range) in ram.iter().enumerate() {
        // Linker sections can share pages; keep the kernel image RWX for now.
        let flags = if index == 0 { rw | MapFlags::EXEC } else { rw };
        for address in range.clone().step_by(PAGE_SIZE) {
            table.map(VirtAddr::new(address), PhysAddr::new(address), flags)?;
        }
        log::info!("Kernel identity RAM [{:#x}, {:#x})", range.start, range.end);
    }
    Ok(table)
}

/// Permanently enable this hart's Sv48 identity address space with ASID zero.
/// Supervisor interrupts remain masked; no test-specific trap entry is installed.
///
/// # Safety
/// The caller must exclusively own this hart's MMU and trap configuration on an
/// Sv48-capable hart. The root must be 4 KiB-aligned and below 2^56, and must
/// identity-map the running kernel, stack, trap entry, all ordinary RAM, and
/// page-table frames. The root, table frames, and live mappings must remain valid
/// permanently. This function must run with supervisor CSR access.
pub unsafe fn enable(root: PhysAddr) {
    unsafe {
        asm!("csrci sstatus, 2", options(nostack));
        install_root(root);
    }
    flush(FlushRequest::All);
    assert!(is_enabled(root), "Sv48 mode and root did not become active");
}

/// Read back Sv48 mode and the selected root on this hart, without accessing it.
pub fn is_enabled(root: PhysAddr) -> bool {
    let satp: usize;
    unsafe {
        asm!("csrr {satp}, satp", satp = out(reg) satp, options(nostack));
    }
    satp == (9usize << 60) | (root.as_usize() >> 12)
}

/// Install an Sv48 root with ASID zero on this hart.
///
/// This writes `satp`, which selects address translation for S/U-mode accesses;
/// it does not establish traps, address-space policy, or remote-hart coherence.
/// Call `flush(FlushRequest::All)` after switching roots and before relying on
/// translations: writing `satp` alone does not invalidate cached translations.
///
/// # Safety
/// The caller must run at sufficient privilege on an Sv48-capable hart, pass a
/// 4 KiB-aligned physical root below 2^56, and keep that table and all live
/// mappings valid. Execution, stack, and trap mappings must survive the switch.
pub unsafe fn install_root(root: PhysAddr) {
    let satp = (9usize << 60) | (root.as_usize() >> 12);
    unsafe {
        asm!("csrw satp, {root}", root = in(reg) satp, options(nostack));
    }
}

/// Apply a pending invalidation on this hart, not a remote TLB shootdown.
/// Page invalidation includes global translations by using the literal `x0`
/// ASID operand. The caller remains responsible for active-frame lifetimes.
pub fn flush(request: FlushRequest) {
    match request {
        FlushRequest::None => {}
        FlushRequest::Page(addr) => unsafe {
            asm!("sfence.vma {addr}, x0", addr = in(reg) addr.as_usize(), options(nostack));
        },
        FlushRequest::All => unsafe {
            asm!("sfence.vma x0, x0", options(nostack));
        },
    }
}
