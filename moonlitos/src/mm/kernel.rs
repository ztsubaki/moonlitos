//! Boot kernel address space: choose mappings and own the live page table.

use super::KernelPageTable;
#[cfg(target_arch = "riscv64")]
use super::{PAGE_MGR, PAGE_SIZE};
#[cfg(target_arch = "riscv64")]
use crate::paging::{MapFlags, PagingResult, PhysAddr, VirtAddr};
use crate::{arch::mmu, utils::KernelGlobal};

pub(super) struct KernelSpace {
    pub(super) table: KernelPageTable,
}

pub(super) static KERNEL_SPACE: KernelGlobal<KernelSpace> = KernelGlobal::new();

pub(super) fn init() {
    #[cfg(target_arch = "riscv64")]
    let mut table = build_identity_table().expect("Kernel page table initialization failed");
    // LA64 uses its direct-mapped window for kernel and RAM addresses.
    #[cfg(target_arch = "loongarch64")]
    let mut table = KernelPageTable::new().expect("Kernel page table initialization failed");
    let root = table.root_pa();
    let _ = table.take_flush(); // enable performs a full local invalidation.
    KERNEL_SPACE.init(KernelSpace { table });
    unsafe {
        mmu::enable(root);
    }
    assert!(mmu::is_enabled(root), "Kernel paging did not become active");
    log::info!("Kernel paging enabled: root={:#x}", root.as_usize());
}

/// Identity-map every complete RAM page registered with the allocator.
#[cfg(target_arch = "riscv64")]
fn build_identity_table() -> PagingResult<KernelPageTable> {
    unsafe extern "C" {
        fn BASE_ADDRESS();
        fn DATA_START();
        fn stext();
        fn etext();
    }
    let kernel_start = BASE_ADDRESS as *const () as usize / PAGE_SIZE;
    let kernel_end = DATA_START as *const () as usize / PAGE_SIZE;
    let text_pages = (stext as *const () as usize / PAGE_SIZE)
        ..(etext as *const () as usize).div_ceil(PAGE_SIZE);
    let mut table = KernelPageTable::new()?;
    let rw = MapFlags::READ | MapFlags::WRITE;
    let mut cursor = 0;
    let mut covered_kernel_pages = 0;
    loop {
        // Drop PAGE_MGR's guard before mapping: map() can allocate tables.
        let next = PAGE_MGR.get().next_pfn_range(cursor);
        let Some(pfns) = next else { break };
        cursor = pfns.end;
        covered_kernel_pages += pfns
            .end
            .min(kernel_end)
            .saturating_sub(pfns.start.max(kernel_start));
        log::info!("Kernel identity PFNs [{:#x}, {:#x})", pfns.start, pfns.end);
        for pfn in pfns {
            let address = pfn * PAGE_SIZE;
            let flags = if text_pages.contains(&pfn) {
                rw | MapFlags::EXEC
            } else {
                rw
            };
            table.map(VirtAddr::new(address), PhysAddr::new(address), flags)?;
        }
    }
    assert_eq!(
        covered_kernel_pages,
        kernel_end - kernel_start,
        "Kernel image outside managed RAM"
    );
    Ok(table)
}
