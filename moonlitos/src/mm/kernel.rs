//! Boot kernel address space. Own its table for the rest of kernel execution.

use alloc::vec::Vec;
use core::ops::Range;

use super::{PAGE_SIZE, boot_memory::MemoryRegion, pagetable::KernelPageTable};
use crate::{arch::mmu, utils::KernelGlobal};

pub(super) struct KernelSpace {
    pub(super) table: KernelPageTable,
    pub(super) probe_ram: Vec<Range<usize>>,
}

pub(super) static KERNEL_SPACE: KernelGlobal<KernelSpace> = KernelGlobal::new();

/// Copy all complete ordinary RAM pages, independently of allocator reservations.
/// Keep the kernel first so the architecture can assign its executable flags.
pub(super) fn memory_ranges(areas: &[MemoryRegion], kernel_end: usize) -> Vec<Range<usize>> {
    unsafe extern "C" {
        fn BASE_ADDRESS();
    }
    let kernel_start = BASE_ADDRESS as *const () as usize;
    let mut ranges = Vec::new();
    ranges.push(kernel_start..kernel_end);
    for area in areas.iter().filter(|area| area.usable) {
        let start = area.start.div_ceil(PAGE_SIZE) * PAGE_SIZE;
        let end = (area.start + area.size) & !(PAGE_SIZE - 1);
        // Reservations affect allocation, not the RAM's identity mapping.
        // Exclude only the already-listed kernel to avoid duplicate PTEs.
        let before = end.min(kernel_start);
        if start < before {
            ranges.push(start..before);
        }
        let after = start.max(kernel_end);
        if after < end {
            ranges.push(after..end);
        }
    }
    ranges
}

/// Firmware reservations and the boot prefix can be inaccessible under PMP.
/// These ranges are for read-only startup probes, not mapping policy.
pub(super) fn probe_ranges(areas: &[MemoryRegion], kernel_end: usize) -> Vec<Range<usize>> {
    unsafe extern "C" {
        fn BASE_ADDRESS();
    }
    let mut ranges = Vec::new();
    ranges.push(BASE_ADDRESS as *const () as usize..kernel_end);
    for area in areas.iter().filter(|area| area.usable) {
        let mut cursor = (area.start.div_ceil(PAGE_SIZE) * PAGE_SIZE).max(kernel_end);
        let end = (area.start + area.size) & !(PAGE_SIZE - 1);
        for reserved in areas.iter().filter(|area| !area.usable) {
            let start = reserved.start & !(PAGE_SIZE - 1);
            let limit = (reserved.start + reserved.size).div_ceil(PAGE_SIZE) * PAGE_SIZE;
            if limit <= cursor {
                continue;
            }
            if start >= end || cursor >= end {
                break;
            }
            if cursor < start {
                ranges.push(cursor..start);
            }
            cursor = cursor.max(limit);
        }
        if cursor < end {
            ranges.push(cursor..end);
        }
    }
    ranges
}

pub(super) fn init(ram: Vec<Range<usize>>, probe_ram: Vec<Range<usize>>) {
    // Each architecture prepares its own mappings/windows before activation.
    let mut table =
        unsafe { mmu::init_kernel_table(&ram) }.expect("Kernel page table initialization failed");
    let root = table.root_pa();
    let _ = table.take_flush(); // enable performs a full local invalidation.
    KERNEL_SPACE.init(KernelSpace { table, probe_ram });
    // Keep the root and RAM description alive before activation. Architecture
    // initialization provides either identity PTEs or a direct-mapped window.
    unsafe {
        mmu::enable(root);
    }
    assert!(mmu::is_enabled(root), "Kernel paging did not become active");
    log::info!("Kernel paging enabled: root={:#x}", root.as_usize());
}
