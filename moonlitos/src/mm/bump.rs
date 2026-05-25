use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::slice;

pub struct BumpArena<'a> {
    current: *mut u8,
    end: *mut u8,
    _marker: PhantomData<&'a mut [u8]>,
}

impl<'a> BumpArena<'a> {
    pub unsafe fn new(base_addr: usize, total_size: usize) -> Self {
        Self {
            current: base_addr as *mut u8,
            end: (base_addr + total_size) as *mut u8,
            _marker: PhantomData,
        }
    }

    pub fn alloc_slice<T, F>(&mut self, len: usize, mut init_fn: F) -> Option<&'a mut [T]>
    where
        F: FnMut(usize) -> T,
    {
        let align = align_of::<T>();
        let size = size_of::<T>().checked_mul(len)?;

        let current_addr = self.current as usize;
        let aligned_addr = (current_addr + align - 1) & !(align - 1);

        let next_addr = aligned_addr.checked_add(size)?;
        if next_addr > self.end as usize {
            return None;
        }

        self.current = next_addr as *mut u8;

        unsafe {
            let slice_ptr = aligned_addr as *mut T;

            for i in 0..len {
                slice_ptr.add(i).write(init_fn(i));
            }

            Some(slice::from_raw_parts_mut(slice_ptr, len))
        }
    }

    pub fn alloc<T, F>(&mut self, init_fn: F) -> Option<&'a mut T>
    where
        F: FnOnce() -> T,
    {
        let align = align_of::<T>();
        let size = size_of::<T>();

        let current_addr = self.current as usize;
        let aligned_addr = (current_addr + align - 1) & !(align - 1);

        let next_addr = aligned_addr.checked_add(size)?;
        if next_addr > self.end as usize {
            return None;
        }

        self.current = next_addr as *mut u8;

        unsafe {
            let ptr = aligned_addr as *mut T;
            ptr.write(init_fn());
            Some(&mut *ptr)
        }
    }

    pub fn get_end(&self) -> usize {
        self.current as usize
    }
}
