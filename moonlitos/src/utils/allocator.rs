extern crate alloc;

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

pub struct KernelAllocator {
    begin: *mut AddressArea,
}

struct AddressArea {
    start: usize,
    end: usize,
    next: *mut AddressArea,
}

unsafe extern "C" {
    fn ebss();
}

#[global_allocator]
static mut KERNEL_ALLOCATOR: KernelAllocator = KernelAllocator {
    begin: ebss as *mut AddressArea,
};

impl KernelAllocator {
    pub fn init() {
        let begin_ptr = unsafe { KERNEL_ALLOCATOR.begin };
        unsafe {
            begin_ptr.write(AddressArea {
                start: begin_ptr as usize,
                end: begin_ptr as usize + core::mem::size_of::<AddressArea>(),
                next: ptr::null_mut(),
            });
        }
        log::info!("Kernel allocator initialized at {:#x}", begin_ptr as usize);
    }
}

unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut current = unsafe { &mut *self.begin };
        while !current.next.is_null() {
            unsafe {
                let next = &*current.next;
                let aligned_start =
                    (current.end + core::mem::size_of::<AddressArea>() + layout.align() - 1)
                        & !(layout.align() - 1);
                if next.start - aligned_start >= layout.size() {
                    let new_area =
                        (aligned_start - core::mem::size_of::<AddressArea>()) as *mut AddressArea;
                    new_area.write(AddressArea {
                        start: aligned_start - core::mem::size_of::<AddressArea>(),
                        end: aligned_start + layout.size(),
                        next: current.next,
                    });
                    current.next = new_area;
                    return (aligned_start) as *mut u8;
                }
                current = &mut *current.next;
            }
        }
        let aligned_start = (current.end + core::mem::size_of::<AddressArea>() + layout.align()
            - 1)
            & !(layout.align() - 1);
        let new_area = (aligned_start - core::mem::size_of::<AddressArea>()) as *mut AddressArea;
        unsafe {
            new_area.write(AddressArea {
                start: aligned_start - core::mem::size_of::<AddressArea>(),
                end: aligned_start + layout.size(),
                next: ptr::null_mut(),
            });
            current.next = new_area;
            return aligned_start as *mut u8;
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() || ptr < self.begin as *mut u8 {
            return;
        }
        let mut current = unsafe { &mut *self.begin };
        while !current.next.is_null() {
            unsafe {
                let next = &*current.next;
                if next.start + core::mem::size_of::<AddressArea>() == ptr as usize {
                    current.next = next.next;
                    return;
                }
                current = &mut *current.next;
            }
        }
    }
}

pub struct PageAllocator {
    begin: usize,
    size: usize,
    bitmap: Vec<u64>,
}

impl PageAllocator {
    pub fn new(begin: usize, size: usize) -> Self {
        let bitmap_size = (size / 4096 + 63) / 64;
        PageAllocator {
            begin,
            size,
            bitmap: Vec::with_capacity(bitmap_size),
        }
    }

    pub fn alloc(&mut self) -> Option<usize> {
        for (i, word) in self.bitmap.iter_mut().enumerate() {
            if *word != u64::MAX {
                for j in 0..64 {
                    if (*word & (1 << j)) == 0 {
                        *word |= 1 << j;
                        return Some(self.begin + (i * 64 + j) * 4096);
                    }
                }
            }
        }
        None
    }

    pub fn dealloc(&mut self, addr: usize) {
        if addr < self.begin || addr >= self.begin + self.size {
            return;
        }
        let index = (addr - self.begin) / 4096;
        let word_index = index / 64;
        let bit_index = index % 64;
        self.bitmap[word_index] &= !(1 << bit_index);
    }
}
