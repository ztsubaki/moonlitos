use core::marker::PhantomData;

use super::{
    FlushRequest, INDEX_BITS, LEVELS, MapFlags, Mapping, PAGE_SHIFT, PageTableEntry,
    PageTableMemory, PagingError, PagingFormat, PagingResult, PhysAddr, TABLE_ENTRIES, VirtAddr,
    Walk,
};

const FRAME_SIZE: usize = 1 << PAGE_SHIFT;
const SLOT_LEVEL: usize = LEVELS - 2;
const SLOT_SIZE: usize = 1 << (PAGE_SHIFT + INDEX_BITS * SLOT_LEVEL);

/// Owns a four-level root and its paging frames, but never mapped data frames.
pub struct PageTable<F: PagingFormat, H: PageTableMemory> {
    root: PhysAddr,
    flush: FlushRequest,
    // Process roots own the root, the copied directory above this slot, and
    // only the subtree under the slot. All other entries borrow kernel tables.
    private_slot: Option<VirtAddr>,
    format: PhantomData<(F, H)>,
}

/// A path ends at either a missing entry or a leaf. Frame order is root first.
struct Path<E> {
    frames: [Option<PhysAddr>; LEVELS],
    indices: [usize; LEVELS],
    depth: usize,
    level: usize,
    entry: E,
}

impl<F: PagingFormat, H: PageTableMemory> PageTable<F, H> {
    pub fn new() -> PagingResult<Self> {
        Self::validate_geometry()?;
        let root = Self::allocate_frame()?;
        Ok(Self {
            root,
            flush: FlushRequest::None,
            private_slot: None,
            format: PhantomData,
        })
    }

    /// Share kernel mappings, reserving one empty, aligned 1 GiB slot for
    /// private mappings. Only the root and the directory containing the slot
    /// need copying; all other kernel paging frames remain shared.
    ///
    /// # Safety
    /// `kernel` must outlive the new table and its mappings must remain stable
    /// while the new table exists. It must contain only supervisor mappings.
    pub(crate) unsafe fn with_shared_kernel(kernel: &Self, slot: VirtAddr) -> PagingResult<Self> {
        kernel.validate_address(slot)?;
        if kernel.private_slot.is_some() || slot.as_usize() & (SLOT_SIZE - 1) != 0 {
            return Err(PagingError::InvalidAddress);
        }
        let root_index = Self::index(slot, LEVELS - 1);
        let parent = Self::read_entry(kernel.root, root_index);
        if parent.is_present(LEVELS - 1) {
            if parent.is_leaf(LEVELS - 1) || !Self::valid_frame(parent.paddr()) {
                return Err(PagingError::InvalidEntry);
            }
            let entry = Self::read_entry(parent.paddr(), Self::index(slot, SLOT_LEVEL));
            if entry.is_present(SLOT_LEVEL) {
                return Err(PagingError::AlreadyMapped);
            }
        }

        let mut table = Self::new()?;
        let directory = Self::allocate_frame()?;
        if parent.is_present(LEVELS - 1) {
            unsafe {
                H::frame_ptr(parent.paddr())
                    .copy_to_nonoverlapping(H::frame_ptr(directory), FRAME_SIZE);
            }
        }
        unsafe {
            H::frame_ptr(kernel.root).copy_to_nonoverlapping(H::frame_ptr(table.root), FRAME_SIZE);
        }
        Self::write_entry(table.root, root_index, F::Entry::new_table(directory));
        table.private_slot = Some(slot);
        Ok(table)
    }

    fn validate_geometry() -> PagingResult<()> {
        let word_bits = usize::BITS as usize;
        if F::VA_BITS != PAGE_SHIFT + INDEX_BITS * LEVELS
            || F::VA_BITS >= word_bits
            || !(PAGE_SHIFT..=word_bits).contains(&F::PA_BITS)
            || core::mem::size_of::<F::Entry>() != FRAME_SIZE / TABLE_ENTRIES
        {
            return Err(PagingError::InvalidAddress);
        }
        Ok(())
    }

    fn valid_frame(frame: PhysAddr) -> bool {
        frame.as_usize() != 0 && frame.as_usize() & (FRAME_SIZE - 1) == 0 && F::paddr_valid(frame)
    }

    fn allocate_frame() -> PagingResult<PhysAddr> {
        let frame = H::alloc_frame().ok_or(PagingError::OutOfMemory)?;
        if !Self::valid_frame(frame) {
            // SAFETY: even an unrepresentable address is still owned by H.
            unsafe { H::free_frame(frame) };
            return Err(PagingError::InvalidAddress);
        }
        // SAFETY: H supplies exclusive, writable storage for this owned frame.
        unsafe { H::frame_ptr(frame).write_bytes(0, FRAME_SIZE) };
        Ok(frame)
    }

    fn validate_address(&self, addr: VirtAddr) -> PagingResult<()> {
        if F::vaddr_valid(addr) {
            Ok(())
        } else {
            Err(PagingError::InvalidAddress)
        }
    }

    fn validate_write(&self, addr: VirtAddr) -> PagingResult<()> {
        self.validate_address(addr)?;
        if let Some(slot) = self.private_slot
            && addr.as_usize() & !(SLOT_SIZE - 1) != slot.as_usize()
        {
            return Err(PagingError::InvalidAddress);
        }
        if addr.as_usize() & (FRAME_SIZE - 1) != 0 {
            return Err(PagingError::Unaligned);
        }
        Ok(())
    }

    fn index(addr: VirtAddr, level: usize) -> usize {
        (addr.as_usize() >> (PAGE_SHIFT + INDEX_BITS * level)) & (TABLE_ENTRIES - 1)
    }

    fn read_entry(frame: PhysAddr, index: usize) -> F::Entry {
        // SAFETY: callers use owned paging frames and an in-bounds index.
        // The unsafe entry contract specifies eight-byte PTEs.
        unsafe { H::frame_ptr(frame).cast::<F::Entry>().add(index).read() }
    }

    fn write_entry(frame: PhysAddr, index: usize, entry: F::Entry) {
        // SAFETY: callers hold exclusive access to this private paging frame.
        unsafe {
            H::frame_ptr(frame)
                .cast::<F::Entry>()
                .add(index)
                .write(entry)
        };
    }

    fn empty_entry() -> F::Entry {
        // SAFETY: the PageTableEntry contract requires the all-zero empty value.
        unsafe { core::mem::zeroed() }
    }

    fn path(&self, addr: VirtAddr) -> PagingResult<Path<F::Entry>> {
        self.validate_address(addr)?;
        let mut frames = [None; LEVELS];
        let mut indices = [0; LEVELS];
        let mut frame = self.root;
        for depth in 0..LEVELS {
            let level = LEVELS - 1 - depth;
            let index = Self::index(addr, level);
            frames[depth] = Some(frame);
            indices[depth] = index;
            let entry = Self::read_entry(frame, index);
            if !entry.is_present(level) || entry.is_leaf(level) {
                return Ok(Path {
                    frames,
                    indices,
                    depth,
                    level,
                    entry,
                });
            }
            if level == 0 || !Self::valid_frame(entry.paddr()) {
                return Err(PagingError::InvalidEntry);
            }
            frame = entry.paddr();
        }
        // A present lowest-level entry must have been a leaf above.
        Err(PagingError::InvalidEntry)
    }

    fn mapping(path: &Path<F::Entry>, addr: VirtAddr) -> PagingResult<Mapping> {
        if !path.entry.is_present(path.level) {
            return Err(PagingError::NotMapped);
        }
        let page_size = 1usize << (PAGE_SHIFT + INDEX_BITS * path.level);
        let encoded = path.entry.paddr();
        if !F::paddr_valid(encoded) || encoded.as_usize() & (FRAME_SIZE - 1) != 0 {
            return Err(PagingError::InvalidEntry);
        }
        // Large-leaf formats may reuse low physical-address bits for flags.
        // Their effective base is aligned to the size selected by this level.
        let base = encoded.as_usize() & !(page_size - 1);
        let phys = PhysAddr::new(base | (addr.as_usize() & (page_size - 1)));
        if !F::paddr_valid(phys) {
            return Err(PagingError::InvalidEntry);
        }
        Ok(Mapping {
            phys,
            flags: path.entry.flags(),
            page_size,
        })
    }

    pub fn map(&mut self, addr: VirtAddr, phys: PhysAddr, flags: MapFlags) -> PagingResult<()> {
        self.validate_write(addr)?;
        if !F::paddr_valid(phys) {
            return Err(PagingError::InvalidAddress);
        }
        if phys.as_usize() & (FRAME_SIZE - 1) != 0 {
            return Err(PagingError::Unaligned);
        }
        // Encode before allocating or changing anything, including the flush batch.
        let leaf = F::Entry::new_page(phys, flags)?;
        let path = self.path(addr)?;
        if path.entry.is_present(path.level) {
            return Err(PagingError::AlreadyMapped);
        }

        // Build the entire missing chain off-tree. Publishing its first pointer
        // is the sole change to existing entries, so allocation failure is atomic.
        let mut allocated = [None; LEVELS - 1];
        for slot in 0..path.level {
            match Self::allocate_frame() {
                Ok(frame) => allocated[slot] = Some(frame),
                Err(error) => {
                    for frame in allocated.into_iter().flatten() {
                        // SAFETY: these frames have not been published anywhere.
                        unsafe { H::free_frame(frame) };
                    }
                    return Err(error);
                }
            }
        }
        for slot in 0..path.level {
            let frame = allocated[slot].unwrap();
            let level = path.level - slot - 1;
            let entry = if level == 0 {
                leaf
            } else {
                F::Entry::new_table(allocated[slot + 1].unwrap())
            };
            Self::write_entry(frame, Self::index(addr, level), entry);
        }
        let entry = if path.level == 0 {
            leaf
        } else {
            F::Entry::new_table(allocated[0].unwrap())
        };
        Self::write_entry(
            path.frames[path.depth].unwrap(),
            path.indices[path.depth],
            entry,
        );
        self.flush.merge(FlushRequest::Page(addr));
        Ok(())
    }

    /// Remove a mapping, invalidate locally and reclaim empty paging frames.
    /// The mapped data frame remains owned by the caller. Remote users require
    /// shootdown coordination; this kernel currently uses a single core.
    pub fn unmap(&mut self, addr: VirtAddr) -> PagingResult<Mapping> {
        self.validate_write(addr)?;
        let path = self.path(addr)?;
        let mapping = Self::mapping(&path, addr)?;
        if addr.as_usize() & (mapping.page_size - 1) != 0 {
            return Err(PagingError::Unaligned);
        }
        Self::write_entry(
            path.frames[path.depth].unwrap(),
            path.indices[path.depth],
            Self::empty_entry(),
        );
        // Walk upward only while each child table is empty; retain the root.
        let mut first_detached = path.depth + 1;
        // A process owns the copied directory but must keep it in place;
        // it may still contain borrowed mappings outside the private slot.
        let first_owned_child = if self.private_slot.is_some() { 2 } else { 1 };
        for depth in (first_owned_child..=path.depth).rev() {
            let frame = path.frames[depth].unwrap();
            let level = LEVELS - 1 - depth;
            if (0..TABLE_ENTRIES).any(|index| Self::read_entry(frame, index).is_present(level)) {
                break;
            }
            Self::write_entry(
                path.frames[depth - 1].unwrap(),
                path.indices[depth - 1],
                Self::empty_entry(),
            );
            first_detached = depth;
        }
        let reclaimed_tables = first_detached <= path.depth;
        self.flush
            .merge(if reclaimed_tables || mapping.page_size != FRAME_SIZE {
                FlushRequest::All
            } else {
                FlushRequest::Page(addr)
            });
        // Current paging is single-core. Invalidate leaf translations and cached
        // walks synchronously before any detached frame can be reused.
        F::flush_local(self.take_flush());
        for depth in first_detached..=path.depth {
            unsafe {
                H::free_frame(path.frames[depth].unwrap());
            }
        }
        Ok(mapping)
    }

    pub fn protect(&mut self, addr: VirtAddr, flags: MapFlags) -> PagingResult<()> {
        self.validate_write(addr)?;
        let path = self.path(addr)?;
        let mapping = Self::mapping(&path, addr)?;
        if path.level != 0 {
            return Err(PagingError::UnsupportedPageSize);
        }
        let leaf = F::Entry::new_page(mapping.phys, flags)?;
        Self::write_entry(
            path.frames[path.depth].unwrap(),
            path.indices[path.depth],
            leaf,
        );
        self.flush.merge(FlushRequest::Page(addr));
        Ok(())
    }

    pub fn query(&self, addr: VirtAddr) -> PagingResult<Mapping> {
        Self::mapping(&self.path(addr)?, addr)
    }

    pub fn root_pa(&self) -> PhysAddr {
        self.root
    }

    pub fn walk(&self, addr: VirtAddr) -> PagingResult<Walk> {
        let path = self.path(addr)?;
        Ok(Walk {
            frames: path.frames,
        })
    }

    pub fn take_flush(&mut self) -> FlushRequest {
        core::mem::replace(&mut self.flush, FlushRequest::None)
    }

    fn release_children(frame: PhysAddr, level: usize) {
        if level == 0 {
            return;
        }
        for index in 0..TABLE_ENTRIES {
            Self::release_entry(Self::read_entry(frame, index), level);
        }
    }

    fn release_entry(entry: F::Entry, level: usize) {
        // Leaf interpretation is level-dependent: never traverse data mappings.
        if level != 0 && entry.is_present(level) && !entry.is_leaf(level) {
            let child = entry.paddr();
            if Self::valid_frame(child) {
                Self::release_children(child, level - 1);
                unsafe { H::free_frame(child) };
            }
        }
    }

    fn private_directory(&self, slot: VirtAddr) -> PhysAddr {
        Self::read_entry(self.root, Self::index(slot, LEVELS - 1)).paddr()
    }

    /// Clear owned mappings in an inactive table, retaining its root, shared
    /// mappings and any data frames.
    pub fn zero(&mut self) {
        if let Some(slot) = self.private_slot {
            let directory = self.private_directory(slot);
            let index = Self::index(slot, SLOT_LEVEL);
            Self::release_entry(Self::read_entry(directory, index), SLOT_LEVEL);
            Self::write_entry(directory, index, Self::empty_entry());
        } else {
            Self::release_children(self.root, LEVELS - 1);
            unsafe { H::frame_ptr(self.root).write_bytes(0, FRAME_SIZE) };
        }
        self.flush.merge(FlushRequest::All);
    }

    fn release(&mut self) {
        if let Some(slot) = self.private_slot {
            let directory = self.private_directory(slot);
            Self::release_entry(
                Self::read_entry(directory, Self::index(slot, SLOT_LEVEL)),
                SLOT_LEVEL,
            );
            unsafe { H::free_frame(directory) };
        } else {
            Self::release_children(self.root, LEVELS - 1);
        }
        unsafe { H::free_frame(self.root) };
    }
}

impl<F: PagingFormat, H: PageTableMemory> Drop for PageTable<F, H> {
    fn drop(&mut self) {
        self.release();
    }
}
