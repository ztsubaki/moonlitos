use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

use talc::{TalcLock, source::GlobalAllocSource};

use super::{PAGE_MGR, PAGE_SIZE, PageNumber, page::MAX_ORDER};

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
        (order <= MAX_ORDER).then_some(order)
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

/// No pages are reserved by this initializer. The first object allocation asks
/// the existing page manager for memory. GlobalAllocSource stores bookkeeping
/// in its own backing blocks and returns empty heaps to the same page manager.
/// Its initial metadata heap remains live for this static allocator's lifetime.
///
/// Lock order: Talc -> PAGE_MGR -> buddy. Never allocate while holding a page
/// manager guard, or from an interrupt that can preempt a heap lock holder.
pub(super) struct KernelAllocator {
    inner: TalcLock<spin::Mutex<()>, GlobalAllocSource<BuddySource>>,
}

impl KernelAllocator {
    fn supported(layout: Layout) -> bool {
        let limit = PAGE_SIZE << MAX_ORDER;
        layout.size() <= limit && layout.align() <= limit
    }
}

// SAFETY: valid requests are delegated to Talc under its lock. Requests that
// cannot fit any buddy block are rejected before Talc adds its heap metadata:
// Talc 5.1.1 constructs its backing Layout unchecked after adding that overhead.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !Self::supported(layout) {
            return ptr::null_mut();
        }
        unsafe { self.inner.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            self.inner.dealloc(ptr, layout);
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > PAGE_SIZE << MAX_ORDER || !Self::supported(layout) {
            return ptr::null_mut();
        }
        unsafe { self.inner.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
pub(super) static KERNEL_ALLOCATOR: KernelAllocator = KernelAllocator {
    inner: TalcLock::new(GlobalAllocSource::with_block_size(BuddySource, PAGE_SIZE)),
};
