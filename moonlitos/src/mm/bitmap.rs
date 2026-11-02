use core::ops::Range;

/// One bit per physical page: 1 = occupied, 0 = free. Address-space holes
/// stay occupied. Only the backing bytes live outside kernel static storage.
pub(super) struct FrameBitmap {
    first_pfn: usize,
    page_count: usize,
    storage: usize,
    byte_count: usize,
}

impl FrameBitmap {
    /// Storage must be exclusively writable for the lifetime of this bitmap.
    /// Its backing pages must be marked occupied before publishing free pages.
    pub unsafe fn new(first_pfn: usize, page_count: usize, storage: usize) -> Self {
        assert!(page_count != 0);
        first_pfn
            .checked_add(page_count)
            .expect("Bitmap PFN overflow");
        let byte_count = page_count.div_ceil(8);
        unsafe {
            (storage as *mut u8).write_bytes(0xff, byte_count);
        }
        Self {
            first_pfn,
            page_count,
            storage,
            byte_count,
        }
    }

    pub fn pfn_range(&self) -> Range<usize> {
        self.first_pfn..self.first_pfn + self.page_count
    }

    pub fn occupied(&self, pfn: usize) -> Option<bool> {
        let index = pfn.checked_sub(self.first_pfn)?;
        if index >= self.page_count {
            return None;
        }
        let byte = unsafe { *((self.storage + index / 8) as *const u8) };
        Some(byte & (1 << (index % 8)) != 0)
    }

    /// Set a half-open PFN range. Validate the whole range before any write;
    /// byte-address alignment and intersection with managed RAM belong to MM.
    pub fn set_range(&mut self, range: Range<usize>, occupied: bool) {
        let managed = self.pfn_range();
        assert!(range.start <= range.end, "Reversed bitmap range");
        assert!(
            range.start >= managed.start && range.end <= managed.end,
            "Range outside bitmap"
        );
        for index in range.start - managed.start..range.end - managed.start {
            let ptr = (self.storage + index / 8) as *mut u8;
            let mask = 1u8 << (index % 8);
            unsafe {
                let value = ptr.read();
                ptr.write(if occupied {
                    value | mask
                } else {
                    value & !mask
                });
            }
        }
    }

    pub fn free_pages(&self) -> usize {
        // Padding bits remain set, so they never contribute to the free count.
        let bytes =
            unsafe { core::slice::from_raw_parts(self.storage as *const u8, self.byte_count) };
        bytes.iter().map(|byte| byte.count_zeros() as usize).sum()
    }
}
