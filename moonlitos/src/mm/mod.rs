mod allocator;
mod bitmap;
pub(crate) mod kernel;
mod page;
pub(crate) mod tests;
pub(crate) mod user;

use crate::{
    paging::{PageTable, PageTableMemory, PhysAddr},
    utils::KernelGlobal,
};
use core::{
    alloc::{GlobalAlloc, Layout},
    ops::{Add, Sub},
    ptr,
};
use log::info;

pub const PAGE_SIZE: usize = 4096;
static PAGE_MGR: KernelGlobal<page::PageManager<'static>> = KernelGlobal::new();

/// Total managed physical RAM and currently free buddy RAM, in bytes.
pub(crate) fn memory_bytes() -> (usize, usize) {
    let (total, free) = PAGE_MGR.get().page_counts();
    (total * PAGE_SIZE, free * PAGE_SIZE)
}

// Both consumers get physical RAM through adapters defined here. Lock order:
// Talc -> PAGE_MGR -> buddy. Page allocation must not use the object heap.

/// Backing allocations are whole buddy blocks. This is not the global object
/// allocator: Talc subdivides these blocks and keeps their original layouts.
#[derive(Debug)]
struct BuddySource;

impl BuddySource {
    fn order(layout: Layout) -> Option<usize> {
        let bytes = layout
            .size()
            .max(layout.align())
            .max(PAGE_SIZE)
            .checked_next_power_of_two()?;
        let order = (bytes / PAGE_SIZE).trailing_zeros() as usize;
        (order <= page::MAX_ORDER).then_some(order)
    }
}

// SAFETY: each successful allocation exclusively owns an aligned buddy block
// at least as large as the layout. Talc's GlobalAllocSource returns its exact
// original pointer and layout only after the heap is no longer referenced.
unsafe impl GlobalAlloc for BuddySource {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(order) = Self::order(layout) else {
            return ptr::null_mut();
        };
        PAGE_MGR
            .get()
            .alloc(order)
            // Both current boot paths directly address physical RAM. If the
            // kernel adopts a direct map, translate here and invert in dealloc.
            .map_or(ptr::null_mut(), |page| usize::from(page) as *mut u8)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let order = Self::order(layout).expect("Invalid buddy backing layout");
        let page = PageNumber::from_index(ptr as usize / PAGE_SIZE);
        unsafe {
            PAGE_MGR.get().free(page, order);
        }
    }
}

#[global_allocator]
static KERNEL_ALLOCATOR: allocator::KernelAllocator<BuddySource> =
    allocator::KernelAllocator::new(BuddySource, PAGE_SIZE, PAGE_SIZE << page::MAX_ORDER);

struct KernelFrames;

impl From<PageNumber> for PhysAddr {
    fn from(page: PageNumber) -> Self {
        Self::new(usize::from(page))
    }
}

// SAFETY: the buddy owns distinct physical frames. Boot direct access and the
// architecture's permanent identity PTEs/DMW use the same allocator RAM pointers.
unsafe impl PageTableMemory for KernelFrames {
    fn alloc_frame() -> Option<PhysAddr> {
        PAGE_MGR.get().alloc_page().map(PhysAddr::from)
    }
    unsafe fn free_frame(frame: PhysAddr) {
        unsafe {
            PAGE_MGR
                .get()
                .free_page(PageNumber::from_index(frame.as_usize() / PAGE_SIZE));
        }
    }
    unsafe fn frame_ptr(frame: PhysAddr) -> *mut u8 {
        frame.as_usize() as *mut u8
    }
}

/// Concrete kernel choices; no virtual dispatch or architecture-specific walker.
type KernelPageTable = PageTable<crate::arch::pagetable::Format, KernelFrames>;

/// Physical memory layout supplied to MM at boot, independent of firmware ABI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryKind {
    Ram,
    Reserved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemoryRegion {
    pub start: usize,
    pub size: usize,
    pub kind: MemoryKind,
}

/// Return the RAM pages covering a completed byte range. Already-free pages
/// are ignored, so repeating a return before reuse leaves the free lists intact.
///
/// # Safety
/// No user may still access any page covered by the rounded range.
pub(crate) unsafe fn release_memory(range: core::ops::Range<usize>) -> usize {
    if range.is_empty() {
        return 0;
    }
    let pages = range.start / PAGE_SIZE..range.end.div_ceil(PAGE_SIZE);
    unsafe { PAGE_MGR.get().release_pages(pages) }
}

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

/// Find the first page-aligned metadata block inside this RAM region.
fn find_bitmap_storage(
    areas: &[MemoryRegion],
    ram: &MemoryRegion,
    kernel: &core::ops::Range<usize>,
    bytes: usize,
) -> usize {
    let storage_size = page_align_up(bytes);
    let mut candidate = page_align_up(ram.start.max(PAGE_SIZE));
    let ram_end = (ram.start + ram.size) & !(PAGE_SIZE - 1);
    while let Some(end) = candidate.checked_add(storage_size) {
        if end > ram_end {
            break;
        }
        if overlaps(candidate, end, kernel.start, kernel.end) {
            candidate = kernel.end;
            continue;
        }
        let conflict = areas.iter().find(|a| {
            a.kind == MemoryKind::Reserved && overlaps(candidate, end, a.start, a.start + a.size)
        });
        let Some(reserved) = conflict else {
            return candidate;
        };
        let Some(next) = (reserved.start + reserved.size).checked_next_multiple_of(PAGE_SIZE)
        else {
            break;
        };
        candidate = next;
    }
    panic!("No space for allocator metadata in RAM at {:#x}", ram.start);
}

/// Initialize MM from sorted RAM regions and reservations.
pub(crate) fn init(areas: &[MemoryRegion]) {
    unsafe extern "C" {
        fn BASE_ADDRESS();
        fn DATA_START();
    }
    let kernel = BASE_ADDRESS as *const () as usize..DATA_START as *const () as usize;
    let mut manager = page::PageManager::new();
    // Prepend in reverse order so allocation tries low RAM first.
    for area in areas.iter().rev() {
        if area.kind != MemoryKind::Ram {
            continue;
        }
        let first = area.start.div_ceil(PAGE_SIZE);
        let end = (area.start + area.size) / PAGE_SIZE;
        if first >= end {
            continue;
        }
        let bytes = page::PageManager::BITMAP_OFFSET + (end - first).div_ceil(8);
        let storage = find_bitmap_storage(areas, area, &kernel, bytes);
        let storage_pages = storage / PAGE_SIZE..(storage + page_align_up(bytes)) / PAGE_SIZE;
        let mut bitmap = unsafe {
            bitmap::FrameBitmap::new(
                first,
                end - first,
                storage + page::PageManager::BITMAP_OFFSET,
            )
        };
        bitmap.set_range(first..end, false);
        if first == 0 {
            bitmap.set_range(0..1, true); // Null terminates free lists.
        }
        let start = first.max(kernel.start / PAGE_SIZE);
        let stop = end.min(kernel.end / PAGE_SIZE);
        if start < stop {
            bitmap.set_range(start..stop, true);
        }
        for reserved in areas
            .iter()
            .filter(|area| area.kind == MemoryKind::Reserved)
        {
            let start = first.max(reserved.start / PAGE_SIZE);
            let stop = end.min((reserved.start + reserved.size).div_ceil(PAGE_SIZE));
            if start < stop {
                bitmap.set_range(start..stop, true);
            }
        }
        bitmap.set_range(storage_pages, true);
        info!("RAM allocator PFNs [{first:#x}, {end:#x}): metadata at {storage:#x}, {bytes} bytes");
        unsafe { manager.add_region(storage, bitmap) };
    }
    manager.finish_init();
    assert_ne!(manager.free_pages(), 0, "No usable pages");
    PAGE_MGR.init(manager);
    let mgr = PAGE_MGR.get();
    info!(
        "Buddy: max_order={}, free_pages={}, counts={:?}",
        page::MAX_ORDER,
        mgr.free_pages(),
        mgr.counts()
    );
    drop(mgr);
    kernel::init();
}
