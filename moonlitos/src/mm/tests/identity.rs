//! Read one byte from each free RAM page after paging activation.

use crate::mm::{PAGE_MGR, PAGE_SIZE};

pub(super) fn test_identity() {
    let mgr = PAGE_MGR.get();
    let mut pages = 0;
    let mut cursor = 0;
    while let Some(range) = mgr.next_pfn_range(cursor) {
        cursor = range.end;
        for pfn in range {
            // Firmware and allocated pages are not probed.
            if mgr.occupied(pfn) == Some(false) {
                unsafe { ((pfn * PAGE_SIZE) as *const u8).read_volatile() };
                pages += 1;
            }
        }
    }
    assert_ne!(pages, 0, "No free RAM pages to probe");
    log::info!("Kernel RAM access sampled {pages} free pages");
}
