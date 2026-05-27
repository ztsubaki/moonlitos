extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::cell::RefCell;
use core::ptr;

use crate::mm::{Address, PAGE_MGR};

pub struct KernelAllocator {
    begin: RefCell<*mut AllocArea>,
}

struct AllocArea {
    start: usize,
    end: usize,
    next: *mut AllocArea,
}

unsafe impl Sync for AllocArea {}
unsafe impl Send for AllocArea {}
unsafe impl Sync for KernelAllocator {}

#[global_allocator]
pub static KERNEL_ALLOCATOR: KernelAllocator = KernelAllocator {
    begin: RefCell::new(core::ptr::null_mut()),
};

impl KernelAllocator {
    pub fn init(&self) {
        let begin = Address::from(
            PAGE_MGR
                .get()
                .alloc_page()
                .expect("Failed to allocate page for kernel allocator"),
        );
        let begin_ptr = usize::from(begin) as *mut AllocArea;
        unsafe {
            begin_ptr.write(AllocArea {
                start: begin_ptr as usize,
                end: begin_ptr as usize + core::mem::size_of::<AllocArea>(),
                next: ptr::null_mut(),
            });
        }
        self.begin.replace(begin_ptr);
        log::info!("Kernel allocator initialized at {:#x}", begin_ptr as usize);
    }
}

unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() >= 4096 || layout.align() >= 4096 {
            return ptr::null_mut();
        }

        let mut current_ptr = *self.begin.borrow();
        unsafe {
            while !(*current_ptr).next.is_null() {
                let next_ptr = (*current_ptr).next;
                let aligned_start =
                    ((*current_ptr).end + core::mem::size_of::<AllocArea>() + layout.align() - 1)
                        & !(layout.align() - 1);
                if (*next_ptr).start >= aligned_start
                    && (*next_ptr).start - aligned_start >= layout.size()
                {
                    let new_area =
                        (aligned_start - core::mem::size_of::<AllocArea>()) as *mut AllocArea;
                    (*new_area) = AllocArea {
                        start: aligned_start - core::mem::size_of::<AllocArea>(),
                        end: aligned_start + layout.size(),
                        next: next_ptr,
                    };
                    (*current_ptr).next = new_area;
                    return aligned_start as *mut u8;
                }
                current_ptr = next_ptr;
            }
            let mut aligned_start =
                ((*current_ptr).end + core::mem::size_of::<AllocArea>() + layout.align() - 1)
                    & !(layout.align() - 1);
            let current_page = (*current_ptr).end >> 12;
            let alloc_end_page = (aligned_start + layout.size() - 1) >> 12;
            if alloc_end_page != current_page {
                let new_page = PAGE_MGR
                    .get()
                    .alloc_page()
                    .expect("Failed to allocate page for kernel allocator");
                let new_page_addr = usize::from(Address::from(new_page));
                aligned_start =
                    (new_page_addr + core::mem::size_of::<AllocArea>() + layout.align() - 1)
                        & !(layout.align() - 1);
                let new_page_end = new_page_addr + 4096;
                if aligned_start + layout.size() > new_page_end {
                    return ptr::null_mut();
                }
            }
            let new_area = (aligned_start - core::mem::size_of::<AllocArea>()) as *mut AllocArea;
            (*new_area) = AllocArea {
                start: aligned_start - core::mem::size_of::<AllocArea>(),
                end: aligned_start + layout.size(),
                next: ptr::null_mut(),
            };
            (*current_ptr).next = new_area;
            aligned_start as *mut u8
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let mut current_ptr = *self.begin.borrow();
        unsafe {
            while !(*current_ptr).next.is_null() {
                let next_ptr = (*current_ptr).next;
                if (*next_ptr).start + core::mem::size_of::<AllocArea>() == ptr as usize {
                    (*current_ptr).next = (*next_ptr).next;
                    return;
                }
                current_ptr = next_ptr;
            }
        }
    }
}
