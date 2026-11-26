//! Owned user mappings and the supervisor-only, identity-mapped trap stack.
//! Kernel access to user frames uses their physical aliases, not user VAs.

use alloc::vec::Vec;

use super::{KernelFrames, KernelPageTable, PAGE_MGR, PAGE_SIZE, PageNumber, kernel::KERNEL_SPACE};
use crate::paging::{
    FlushRequest, MapFlags, PageTableMemory, PagingError, PagingResult, PhysAddr, VirtAddr,
};

mod heap;

pub(crate) const USER_BASE: usize = 0x4000_0000;
pub(crate) const USER_STACK_TOP: usize = 0x4100_0000;
pub(crate) const USER_INITIAL_STACK_BASE: usize = USER_STACK_TOP - 64 * 1024;
const USER_STACK_SLOTS: usize = 64;
// One guard below the initial stack, then 64 (thread stack, guard) pairs.
pub(crate) const SIGNAL_TRAMPOLINE: usize =
    USER_INITIAL_STACK_BASE - (2 * USER_STACK_SLOTS + 1) * PAGE_SIZE;
pub(crate) const USER_IMAGE_END: usize = SIGNAL_TRAMPOLINE;

enum Backing {
    Reserved,
    Resident(PhysAddr),
    // Only visible during an mprotect transaction.
    Pending(PhysAddr),
}

struct UserPage {
    va: usize,
    backing: Backing,
    flags: MapFlags,
}

pub(crate) struct UserMemory {
    table: KernelPageTable,
    // Sorted by VA. Includes reservations, but not the live threads' stacks.
    pages: Vec<UserPage>,
    resident_pages: usize,
    heap_base: usize,
}

impl UserMemory {
    pub(crate) fn new() -> PagingResult<Self> {
        // The kernel root is permanent. Kernel RAM mappings are installed at
        // boot and remain fixed once processes can be created.
        let table = unsafe {
            KernelPageTable::with_shared_kernel(
                &KERNEL_SPACE.get().table,
                VirtAddr::new(USER_BASE),
            )?
        };
        Ok(Self {
            table,
            pages: Vec::new(),
            resident_pages: 0,
            heap_base: USER_BASE,
        })
    }

    /// Virtual and resident pages, excluding stacks owned by live threads.
    pub(crate) fn page_counts(&self) -> (usize, usize) {
        (self.pages.len(), self.resident_pages)
    }

    pub(crate) fn fork(&self) -> PagingResult<Self> {
        let mut child = Self::new()?;
        child.heap_base = self.heap_base;
        child
            .pages
            .try_reserve_exact(self.pages.len())
            .map_err(|_| PagingError::OutOfMemory)?;
        for page in &self.pages {
            let backing = match page.backing {
                Backing::Resident(source) => Backing::Resident(Self::map_backed(
                    &mut child.table,
                    page.va,
                    page.flags,
                    Some(source),
                )?),
                Backing::Reserved => Backing::Reserved,
                Backing::Pending(_) => unreachable!("unfinished mprotect"),
            };
            child.pages.push(UserPage {
                va: page.va,
                backing,
                flags: page.flags,
            });
        }
        child.resident_pages = self.resident_pages;
        Ok(child)
    }

    /// Keep the entire loaded image, including gaps between segments, outside the heap.
    pub(crate) fn finish_image(&mut self) {
        self.heap_base = self
            .pages
            .last()
            .map_or(USER_BASE, |page| page.va + PAGE_SIZE);
    }

    pub(crate) fn free_stack_slot(&self) -> Option<usize> {
        (0..USER_STACK_SLOTS)
            .map(|slot| USER_INITIAL_STACK_BASE - (2 * slot + 2) * PAGE_SIZE)
            .find(|&base| self.table.query(VirtAddr::new(base)) == Err(PagingError::NotMapped))
    }

    pub(crate) fn executable(&self, addr: usize) -> bool {
        self.user_mapping(addr, MapFlags::EXEC).is_some()
    }

    /// Apply edits to this root while it is active on the current core.
    pub(crate) fn flush_pending(&mut self) {
        crate::arch::mmu::flush(self.table.take_flush());
    }

    pub(crate) fn map_page(
        &mut self,
        va: usize,
        flags: MapFlags,
    ) -> PagingResult<&mut [u8; PAGE_SIZE]> {
        self.map_page_from(va, flags, None)
    }

    fn map_page_from(
        &mut self,
        va: usize,
        flags: MapFlags,
        source: Option<PhysAddr>,
    ) -> PagingResult<&mut [u8; PAGE_SIZE]> {
        let index = self
            .pages
            .binary_search_by_key(&va, |page| page.va)
            .err()
            .ok_or(PagingError::AlreadyMapped)?;
        self.pages
            .try_reserve(1)
            .map_err(|_| PagingError::OutOfMemory)?;
        let phys = Self::map_backed(&mut self.table, va, flags, source)?;
        self.pages.insert(
            index,
            UserPage {
                va,
                backing: Backing::Resident(phys),
                flags,
            },
        );
        self.resident_pages += 1;
        // The frame is initialized and exclusively owned by this address space.
        Ok(unsafe { &mut *KernelFrames::frame_ptr(phys).cast::<[u8; PAGE_SIZE]>() })
    }

    fn map_backed(
        table: &mut KernelPageTable,
        va: usize,
        flags: MapFlags,
        source: Option<PhysAddr>,
    ) -> PagingResult<PhysAddr> {
        let phys = KernelFrames::alloc_frame().ok_or(PagingError::OutOfMemory)?;
        let frame = unsafe { KernelFrames::frame_ptr(phys).cast::<[u8; PAGE_SIZE]>() };
        // The source, if any, belongs to a stopped user context. Initialize
        // the new, exclusive frame before publishing it in the child's root.
        unsafe {
            if let Some(source) = source {
                KernelFrames::frame_ptr(source).copy_to_nonoverlapping(frame.cast(), PAGE_SIZE);
            } else {
                frame.write_bytes(0, 1);
            }
        }
        if let Err(error) = table.map(VirtAddr::new(va), phys, Self::pte_flags(flags)) {
            unsafe { KernelFrames::free_frame(phys) };
            return Err(error);
        }
        Ok(phys)
    }

    fn pte_flags(flags: MapFlags) -> MapFlags {
        if flags == MapFlags(0) {
            // A backed PROT_NONE page keeps its data but is inaccessible to user mode.
            MapFlags::READ
        } else {
            flags | MapFlags::USER
        }
    }

    /// # Safety
    /// This space must stay alive until the core switches to another root.
    pub(crate) unsafe fn activate(&self) {
        unsafe { activate_root(self.table.root_pa()) };
    }

    /// Check a whole range before performing I/O with externally visible effects.
    pub(crate) fn permits(&self, addr: usize, len: usize, access: MapFlags) -> bool {
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        let mut cursor = addr;
        while cursor < end {
            if self.user_mapping(cursor, access).is_none() {
                return false;
            }
            cursor += page_tail(cursor).min(end - cursor);
        }
        true
    }

    fn user_mapping(&self, addr: usize, access: MapFlags) -> Option<PhysAddr> {
        let mapping = self.table.query(VirtAddr::new(addr)).ok()?;
        mapping
            .flags
            .contains(access | MapFlags::USER)
            .then_some(mapping.phys)
    }

    /// Read to the end of this page only. Ownership and ELF permissions are
    /// checked before turning a physical pointer into a kernel slice.
    pub(crate) fn readable_chunk(&self, addr: usize) -> Option<&[u8]> {
        let phys = self.user_mapping(addr, MapFlags::READ)?;
        Some(unsafe { core::slice::from_raw_parts(KernelFrames::frame_ptr(phys), page_tail(addr)) })
    }

    pub(crate) fn writable_chunk(&mut self, addr: usize) -> Option<&mut [u8]> {
        let phys = self.user_mapping(addr, MapFlags::WRITE)?;
        Some(unsafe {
            core::slice::from_raw_parts_mut(KernelFrames::frame_ptr(phys), page_tail(addr))
        })
    }
}

fn page_tail(addr: usize) -> usize {
    PAGE_SIZE - (addr & (PAGE_SIZE - 1))
}

impl Drop for UserMemory {
    fn drop(&mut self) {
        debug_assert!(!crate::arch::mmu::is_enabled(self.table.root_pa()));
        for page in &self.pages {
            if let Backing::Resident(phys) | Backing::Pending(phys) = page.backing {
                // This root is inactive. The table only reclaims its paging frames.
                unsafe { KernelFrames::free_frame(phys) };
            }
        }
    }
}

pub(crate) fn activate_kernel() {
    let root = KERNEL_SPACE.get().table.root_pa();
    unsafe { activate_root(root) };
}

unsafe fn activate_root(root: PhysAddr) {
    // Both architecture implementations use ASID zero; switching requires
    // flushing all old translations before accessing the new user mappings.
    unsafe { crate::arch::mmu::install_root(root) };
    crate::arch::mmu::flush(FlushRequest::All);
}

/// A thread owns its stack frame; its process page table only maps it.
pub(crate) struct UserStack {
    base: usize,
    frame: PhysAddr,
}

impl UserStack {
    pub(crate) fn new(base: usize) -> PagingResult<Self> {
        let frame = KernelFrames::alloc_frame().ok_or(PagingError::OutOfMemory)?;
        unsafe { KernelFrames::frame_ptr(frame).write_bytes(0, PAGE_SIZE) };
        Ok(Self { base, frame })
    }

    pub(crate) fn fork(&self) -> PagingResult<Self> {
        let frame = KernelFrames::alloc_frame().ok_or(PagingError::OutOfMemory)?;
        unsafe {
            KernelFrames::frame_ptr(self.frame)
                .copy_to_nonoverlapping(KernelFrames::frame_ptr(frame), PAGE_SIZE);
        }
        Ok(Self {
            base: self.base,
            frame,
        })
    }

    /// # Safety
    /// Keep this owner alive until the mapping is removed or the root dies.
    pub(crate) unsafe fn map(&self, memory: &mut UserMemory) -> PagingResult<()> {
        memory.table.map(
            VirtAddr::new(self.base),
            self.frame,
            MapFlags::READ | MapFlags::WRITE | MapFlags::USER,
        )
    }

    pub(crate) fn unmap(&self, memory: &mut UserMemory) {
        let mapping = memory
            .table
            .unmap(VirtAddr::new(self.base))
            .expect("missing thread stack");
        assert_eq!(mapping.phys, self.frame);
    }

    /// Fork inherits sibling stacks as ordinary memory, not as live threads.
    pub(crate) fn copy_as_data(&self, memory: &mut UserMemory) -> PagingResult<()> {
        memory.map_page_from(
            self.base,
            MapFlags::READ | MapFlags::WRITE,
            Some(self.frame),
        )?;
        Ok(())
    }

    pub(crate) fn top(&self) -> usize {
        self.base + PAGE_SIZE
    }
}

impl Drop for UserStack {
    fn drop(&mut self) {
        unsafe { KernelFrames::free_frame(self.frame) };
    }
}

/// Contiguous supervisor-only stack for trap frames, signal frames and syscalls.
const KERNEL_STACK_ORDER: usize = 2;
pub(crate) struct KernelStack(PageNumber);

impl KernelStack {
    pub(crate) fn new() -> PagingResult<Self> {
        PAGE_MGR
            .get()
            .alloc(KERNEL_STACK_ORDER)
            .map(Self)
            .ok_or(PagingError::OutOfMemory)
    }

    pub(crate) fn top(&self) -> usize {
        usize::from(self.0) + (PAGE_SIZE << KERNEL_STACK_ORDER)
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        unsafe { PAGE_MGR.get().free(self.0, KERNEL_STACK_ORDER) };
    }
}

pub(super) fn test_isolation() {
    use crate::arch::mmu;

    let kernel_root = KERNEL_SPACE.get().table.root_pa();
    let mut first = UserMemory::new().unwrap();
    let mut second = UserMemory::new().unwrap();
    let va = VirtAddr::new(USER_BASE);
    first.map_page(USER_BASE, MapFlags::READ).unwrap()[0] = 1;
    second.map_page(USER_BASE, MapFlags::READ).unwrap()[0] = 2;
    assert_ne!(first.table.root_pa(), second.table.root_pa());
    assert_ne!(
        first.table.query(va).unwrap().phys,
        second.table.query(va).unwrap().phys
    );
    assert_eq!(
        KERNEL_SPACE.get().table.query(va),
        Err(PagingError::NotMapped)
    );

    #[cfg(target_arch = "riscv64")]
    {
        let stack = KernelStack::new().unwrap();
        let addr = VirtAddr::new(stack.top() - PAGE_SIZE);
        let kernel = KERNEL_SPACE.get();
        let shared = kernel.table.walk(addr).unwrap().frames[2];
        assert!(shared.is_some());
        for space in [&first, &second] {
            assert_eq!(space.table.walk(addr).unwrap().frames[2], shared);
            let mapping = space.table.query(addr).unwrap();
            assert_eq!(mapping.phys.as_usize(), addr.as_usize());
            assert!(!mapping.flags.contains(MapFlags::USER));
        }
    }

    // Both roots must stay live until the core is back on the kernel root.
    unsafe { first.activate() };
    assert!(mmu::is_enabled(first.table.root_pa()));
    assert_eq!(first.readable_chunk(USER_BASE).unwrap()[0], 1);
    unsafe { second.activate() };
    assert!(mmu::is_enabled(second.table.root_pa()));
    assert_eq!(second.readable_chunk(USER_BASE).unwrap()[0], 2);
    activate_kernel();
    assert!(mmu::is_enabled(kernel_root));
    drop(first);
    assert_eq!(second.readable_chunk(USER_BASE).unwrap()[0], 2);
}
