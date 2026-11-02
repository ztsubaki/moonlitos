mod allocator;
mod bitmap;
mod boot_memory;
pub(crate) mod kernel;
mod page;
pub mod pagetable;
pub(crate) mod tests;

use self::boot_memory::MemoryRegion;
use crate::utils::KernelGlobal;
use core::ops::{Add, Sub};
use fdt_raw::Fdt;
use log::info;

pub const PAGE_SIZE: usize = 4096;
pub static PAGE_MGR: KernelGlobal<page::PageManager> = KernelGlobal::new();

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Address {
    addr: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageNumber {
    page: usize,
}

impl Add<Address> for Address {
    type Output = Address;

    fn add(self, other: Address) -> Address {
        Address {
            addr: self.addr + other.addr,
        }
    }
}

impl Sub<Address> for Address {
    type Output = Address;

    fn sub(self, other: Address) -> Address {
        Address {
            addr: self.addr - other.addr,
        }
    }
}

impl From<Address> for PageNumber {
    fn from(addr: Address) -> Self {
        PageNumber {
            page: addr.addr >> 12,
        }
    }
}

impl From<PageNumber> for Address {
    fn from(page: PageNumber) -> Self {
        Address {
            addr: page.page << 12,
        }
    }
}

impl From<usize> for Address {
    fn from(addr: usize) -> Self {
        Address { addr }
    }
}

impl From<Address> for usize {
    fn from(addr: Address) -> Self {
        addr.addr
    }
}

impl From<usize> for PageNumber {
    fn from(addr: usize) -> Self {
        PageNumber { page: addr >> 12 }
    }
}

impl From<PageNumber> for usize {
    fn from(page: PageNumber) -> Self {
        page.page << 12
    }
}

impl Add<PageNumber> for PageNumber {
    type Output = PageNumber;

    fn add(self, other: PageNumber) -> PageNumber {
        PageNumber {
            page: self.page + other.page,
        }
    }
}

impl Add<PageNumber> for usize {
    type Output = PageNumber;

    fn add(self, other: PageNumber) -> PageNumber {
        PageNumber {
            page: self + other.page,
        }
    }
}

impl PageNumber {
    pub const fn from_index(index: usize) -> Self {
        Self { page: index }
    }
    pub const fn index(&self) -> usize {
        self.page
    }
}

fn overlaps(start: usize, end: usize, other_start: usize, other_end: usize) -> bool {
    start < other_end && other_start < end
}

fn page_align_up(addr: usize) -> usize {
    addr.checked_add(PAGE_SIZE - 1)
        .expect("Page alignment overflow")
        & !(PAGE_SIZE - 1)
}

/// Find bitmap backing RAM before the buddy lists exist. Keep the temporary
/// region table intact until every region has been converted into bitmap bits.
fn find_bitmap_storage(areas: &[MemoryRegion], table_limit: usize, bytes: usize) -> usize {
    let storage_size = page_align_up(bytes);
    for area in areas.iter().filter(|a| a.usable) {
        let mut candidate = page_align_up(area.start.max(table_limit));
        let ram_end = (area.start + area.size) & !(PAGE_SIZE - 1);
        while let Some(end) = candidate.checked_add(storage_size) {
            if end > ram_end {
                break;
            }
            let conflict = areas
                .iter()
                .find(|a| !a.usable && overlaps(candidate, end, a.start, a.start + a.size));
            if let Some(reserved) = conflict {
                candidate = page_align_up(reserved.start + reserved.size);
            } else {
                return candidate;
            }
        }
    }
    panic!("No available RAM for physical page bitmap");
}

pub(crate) fn init(fdt: &Fdt<'_>) {
    let memory = boot_memory::collect(fdt);
    // Keep the descriptor pages reserved until heap-backed mapping ranges have
    // been copied. Only then may buddy reuse the temporary region table.
    let (bitmap, table_start, table_end, table_limit, region_count, memory) = {
        let table_start = memory.table_start();
        let table_end = memory.table_end();
        let table_limit = memory.table_limit();
        let region_count = memory.len();
        let areas = memory.regions();
        // A dense PFN bitmap covers RAM and every reservation. Holes between
        // ranges remain occupied, so no persistent region descriptor is needed.
        unsafe extern "C" {
            fn BASE_ADDRESS();
        }
        let kernel_start = BASE_ADDRESS as *const () as usize;
        let first_pfn = areas
            .iter()
            .map(|a| a.start / PAGE_SIZE)
            .min()
            .unwrap()
            .min(kernel_start / PAGE_SIZE);
        let end_pfn = areas
            .iter()
            .map(|a| (a.start + a.size).div_ceil(PAGE_SIZE))
            .max()
            .unwrap()
            .max(table_limit / PAGE_SIZE);
        let page_count = end_pfn.checked_sub(first_pfn).unwrap();
        let bitmap_bytes = page_count.div_ceil(8);
        let storage = find_bitmap_storage(areas, table_limit, bitmap_bytes);
        let mut bitmap = unsafe { bitmap::FrameBitmap::new(first_pfn, page_count, storage) };
        let managed = bitmap.pfn_range();
        let storage_end = storage + page_align_up(bitmap_bytes);
        for area in areas.iter().filter(|a| a.usable) {
            // Only complete RAM pages can become free.
            let first = area.start.div_ceil(PAGE_SIZE);
            let end = (area.start + area.size) / PAGE_SIZE;
            if first < end {
                bitmap.set_range(first..end, false);
            }
        }
        // Apply reservations last so overlapping RAM declarations cannot clear
        // occupied bits. The kernel ends at the start of the region table.
        for area in areas.iter().filter(|a| !a.usable) {
            // Any overlap with a reservation occupies the whole page.
            bitmap.set_range(
                area.start / PAGE_SIZE..(area.start + area.size).div_ceil(PAGE_SIZE),
                true,
            );
        }
        // The boot prefix may begin before the bitmap (e.g. RV RAM at 0x80000000).
        // Intersect explicitly here; the bitmap itself never clips a range.
        let prefix_end = table_start.div_ceil(PAGE_SIZE).min(managed.end);
        if managed.start < prefix_end {
            bitmap.set_range(managed.start..prefix_end, true);
        }
        bitmap.set_range(storage / PAGE_SIZE..storage_end / PAGE_SIZE, true);
        bitmap.set_range(table_start / PAGE_SIZE..table_limit / PAGE_SIZE, true);
        for pfn in table_start / PAGE_SIZE..table_limit / PAGE_SIZE {
            assert_eq!(
                bitmap.occupied(pfn),
                Some(true),
                "Region table page must remain reserved"
            );
        }
        for area in areas.iter().filter(|a| !a.usable) {
            for pfn in area.start / PAGE_SIZE..(area.start + area.size).div_ceil(PAGE_SIZE) {
                assert_eq!(
                    bitmap.occupied(pfn),
                    Some(true),
                    "Reserved page marked free"
                );
            }
        }
        for range in [
            storage / PAGE_SIZE..storage_end / PAGE_SIZE,
            kernel_start / PAGE_SIZE..table_start / PAGE_SIZE,
        ] {
            for pfn in range {
                assert_eq!(
                    bitmap.occupied(pfn),
                    Some(true),
                    "Kernel or bitmap page marked free"
                );
            }
        }
        info!(
            "Bitmap: [{:#x}, {:#x}), PFNs [{:#x}, {:#x}), free_pages={}",
            storage,
            storage + bitmap_bytes,
            first_pfn,
            end_pfn,
            bitmap.free_pages()
        );
        (
            bitmap,
            table_start,
            table_end,
            table_limit,
            region_count,
            memory,
        )
    };
    PAGE_MGR.init(page::PageManager::new());
    let mgr = PAGE_MGR.get();
    unsafe {
        mgr.initialize(bitmap);
    }
    assert_ne!(mgr.free_pages(), 0, "No usable pages");
    drop(mgr);
    let ranges = kernel::memory_ranges(memory.regions(), table_start);
    let probe_ranges = kernel::probe_ranges(memory.regions(), table_start);
    // No reference into the temporary table survives copying its ranges.
    drop(memory);
    let mgr = PAGE_MGR.get();
    for pfn in table_start / PAGE_SIZE..table_limit / PAGE_SIZE {
        unsafe {
            mgr.free_page(PageNumber::from_index(pfn));
        }
        assert_eq!(mgr.occupied(pfn), Some(false));
    }
    info!(
        "Region table reclaimed: [{:#x}, {:#x}), {} entries, {} pages returned before coalescing",
        table_start,
        table_end,
        region_count,
        (table_limit - table_start) / PAGE_SIZE
    );
    info!(
        "Buddy: max_order={}, free_pages={}, counts={:?}",
        page::MAX_ORDER,
        mgr.free_pages(),
        mgr.counts()
    );
    drop(mgr);
    kernel::init(ranges, probe_ranges);
}
