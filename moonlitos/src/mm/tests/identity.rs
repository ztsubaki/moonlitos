//! Read every safely probeable RAM byte after paging activation (PTEs or DMW).

use crate::mm::kernel::KERNEL_SPACE;

pub(super) fn test_identity() {
    let space = KERNEL_SPACE.get();
    let mut bytes = 0usize;
    for range in &space.probe_ram {
        // Read only: these ranges contain live code, allocator metadata, free
        // lists and paging frames. Firmware-protected RAM and MMIO are excluded.
        for address in range.clone() {
            unsafe {
                (address as *const u8).read_volatile();
            }
        }
        bytes += range.end - range.start;
        log::info!(
            "Kernel RAM access [{:#x}, {:#x}) PASS",
            range.start,
            range.end
        );
    }
    log::info!(
        "Kernel RAM access checked {} bytes, one volatile read per byte",
        bytes
    );
}
