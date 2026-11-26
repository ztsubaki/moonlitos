//! Private anonymous data mappings between the ELF image and the stack slots.

use super::{
    Backing, KernelFrames, KernelPageTable, MapFlags, PAGE_SIZE, PageTableMemory, PagingError,
    PagingResult, PhysAddr, USER_IMAGE_END, UserMemory, UserPage, VirtAddr,
};

impl UserMemory {
    pub(crate) fn map_heap(
        &mut self,
        hint: usize,
        len: usize,
        flags: MapFlags,
    ) -> PagingResult<usize> {
        let len = round_len(len)?;
        if len == 0 {
            return Err(PagingError::InvalidAddress);
        }
        if len > USER_IMAGE_END - self.heap_base {
            return Err(PagingError::OutOfMemory);
        }
        let hint = hint & !(PAGE_SIZE - 1);
        let va = if (self.heap_base..=USER_IMAGE_END - len).contains(&hint)
            && self.page_index(hint) == self.page_index(hint + len)
        {
            hint
        } else {
            self.heap_gap(len).ok_or(PagingError::OutOfMemory)?
        };
        let index = self.page_index(va);
        let old_len = self.pages.len();
        self.pages
            .try_reserve(len / PAGE_SIZE)
            .map_err(|_| PagingError::OutOfMemory)?;
        for page in (va..va + len).step_by(PAGE_SIZE) {
            let backing = if flags == MapFlags(0) {
                Backing::Reserved
            } else {
                match Self::map_backed(&mut self.table, page, flags, None) {
                    Ok(phys) => Backing::Resident(phys),
                    Err(error) => {
                        for page in self.pages.drain(old_len..) {
                            remove_page(&mut self.table, page);
                        }
                        return Err(error);
                    }
                }
            };
            self.pages.push(UserPage {
                va: page,
                backing,
                flags,
            });
        }
        self.pages[index..].rotate_right(len / PAGE_SIZE);
        if flags != MapFlags(0) {
            self.resident_pages += len / PAGE_SIZE;
        }
        self.flush_pending();
        Ok(va)
    }

    pub(crate) fn protect_heap(&mut self, va: usize, len: usize, flags: MapFlags) -> PagingResult {
        if va % PAGE_SIZE != 0 {
            return Err(PagingError::Unaligned);
        }
        if len == 0 {
            return Ok(());
        }
        let end = self.heap_end(va, len)?;
        let start_index = self.page_index(va);
        let end_index = self.page_index(end);
        // Reject a hole before touching any permissions or allocating memory.
        if end_index - start_index != (end - va) / PAGE_SIZE {
            return Err(PagingError::NotMapped);
        }
        let pages = &mut self.pages[start_index..end_index];
        let table = &mut self.table;
        if flags != MapFlags(0) {
            let staged = pages.iter_mut().try_for_each(|page| {
                if matches!(page.backing, Backing::Reserved) {
                    let phys = Self::map_backed(table, page.va, flags, None)?;
                    page.backing = Backing::Pending(phys);
                }
                Ok(())
            });
            if let Err(error) = staged {
                for page in pages {
                    if let Backing::Pending(phys) = page.backing {
                        remove_backed(table, page.va, phys);
                        page.backing = Backing::Reserved;
                    }
                }
                return Err(error);
            }
        }
        // No fallible allocations remain. A resident page always has a leaf;
        // PROT_NONE removes user access without discarding resident contents.
        for page in pages {
            match page.backing {
                Backing::Pending(phys) => {
                    page.backing = Backing::Resident(phys);
                    self.resident_pages += 1;
                }
                Backing::Resident(_) if page.flags != flags => table
                    .protect(VirtAddr::new(page.va), Self::pte_flags(flags))
                    .expect("resident heap page must have a valid leaf"),
                _ => (),
            }
            page.flags = flags;
        }
        self.flush_pending();
        Ok(())
    }

    pub(crate) fn unmap_heap(&mut self, va: usize, len: usize) -> PagingResult {
        let end = self.heap_end(va, len)?;
        let start_index = self.page_index(va);
        let end_index = self.page_index(end);
        for page in self.pages.drain(start_index..end_index) {
            if matches!(page.backing, Backing::Resident(_)) {
                self.resident_pages -= 1;
            }
            remove_page(&mut self.table, page);
        }
        Ok(())
    }

    fn page_index(&self, va: usize) -> usize {
        self.pages.partition_point(|page| page.va < va)
    }

    fn heap_gap(&self, len: usize) -> Option<usize> {
        let mut cursor = self.heap_base;
        for page in &self.pages[self.page_index(cursor)..] {
            if page.va >= USER_IMAGE_END {
                break;
            }
            if page.va - cursor >= len {
                return Some(cursor);
            }
            cursor = page.va + PAGE_SIZE;
        }
        (USER_IMAGE_END - cursor >= len).then_some(cursor)
    }

    fn heap_end(&self, va: usize, len: usize) -> PagingResult<usize> {
        if va % PAGE_SIZE != 0 {
            return Err(PagingError::Unaligned);
        }
        let len = round_len(len)?;
        va.checked_add(len)
            .filter(|&end| len != 0 && va >= self.heap_base && end <= USER_IMAGE_END)
            .ok_or(PagingError::InvalidAddress)
    }
}

fn round_len(len: usize) -> PagingResult<usize> {
    len.checked_add(PAGE_SIZE - 1)
        .map(|len| len & !(PAGE_SIZE - 1))
        .ok_or(PagingError::InvalidAddress)
}

fn remove_page(table: &mut KernelPageTable, page: UserPage) {
    if let Backing::Resident(phys) = page.backing {
        remove_backed(table, page.va, phys);
    }
}

fn remove_backed(table: &mut KernelPageTable, va: usize, phys: PhysAddr) {
    let mapping = table
        .unmap(VirtAddr::new(va))
        .expect("backed heap page must have a valid leaf");
    debug_assert_eq!(mapping.phys, phys);
    // unmap invalidates translations before the frame can be reused.
    unsafe { KernelFrames::free_frame(phys) };
}
