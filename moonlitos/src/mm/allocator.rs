use core::alloc::{GlobalAlloc, Layout};
use core::fmt::Debug;
use core::ptr;

use talc::{TalcLock, source::GlobalAllocSource};

/// Object heap over a backing allocator. Talc keeps the original backing
/// layouts and returns empty heaps to that source.
pub(super) struct KernelAllocator<S: GlobalAlloc + Debug> {
    inner: TalcLock<spin::Mutex<()>, GlobalAllocSource<S>>,
    max_request: usize,
}

impl<S: GlobalAlloc + Debug> KernelAllocator<S> {
    pub(super) const fn new(source: S, block_size: usize, max_request: usize) -> Self {
        Self {
            inner: TalcLock::new(GlobalAllocSource::with_block_size(source, block_size)),
            max_request,
        }
    }

    fn supported(&self, layout: Layout) -> bool {
        layout.size() <= self.max_request && layout.align() <= self.max_request
    }
}

// SAFETY: valid requests are delegated to Talc under its lock. Requests that
// cannot fit the backing source are rejected before Talc adds heap metadata:
// Talc 5.1.1 constructs its backing Layout unchecked after adding that overhead.
unsafe impl<S: GlobalAlloc + Debug> GlobalAlloc for KernelAllocator<S> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !self.supported(layout) {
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
        if new_size > self.max_request || !self.supported(layout) {
            return ptr::null_mut();
        }
        unsafe { self.inner.realloc(ptr, layout, new_size) }
    }
}
