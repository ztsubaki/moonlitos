//! Page-table mechanisms, independent of address-space policy and MMU activation.
//! Tables own only their paging frames. Mapped data frames belong to the caller.
//! Active users must keep paging frames accessible. `unmap` synchronously
//! invalidates locally before reclaiming empty private tables; other changes
//! accumulate explicit flush requests. Remote shootdowns are not implemented.
//! Stop using a root before zero/Drop. Hardware tests restore its high branch.

use crate::mm::{PAGE_MGR, PAGE_SIZE, PageNumber};

mod table;
pub use table::PageTable;

pub const TABLE_ENTRIES: usize = 512;
pub const INDEX_BITS: usize = 9;
pub const PAGE_SHIFT: usize = 12;
pub const LEVELS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysAddr(usize);

impl PhysAddr {
    pub const fn new(value: usize) -> Self {
        Self(value)
    }
    pub const fn as_usize(self) -> usize {
        self.0
    }
}

impl From<PageNumber> for PhysAddr {
    fn from(page: PageNumber) -> Self {
        Self(usize::from(page))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct VirtAddr(usize);

impl VirtAddr {
    pub const fn new(value: usize) -> Self {
        Self(value)
    }
    pub const fn as_usize(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapFlags(pub u64);

impl MapFlags {
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXEC: Self = Self(1 << 2);
    pub const USER: Self = Self(1 << 3);
    /// Uncached/device memory. Backends must reject this if unsupported.
    pub const DEVICE: Self = Self(1 << 4);
    pub const fn bits(self) -> u64 {
        self.0
    }
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl core::ops::BitOr for MapFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagingError {
    OutOfMemory,
    InvalidAddress,
    Unaligned,
    AlreadyMapped,
    NotMapped,
    UnsupportedFlags,
    UnsupportedPageSize,
    InvalidEntry,
}

pub type PagingResult<T = ()> = Result<T, PagingError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    /// Includes the queried virtual address's offset within the mapped page.
    pub phys: PhysAddr,
    pub flags: MapFlags,
    pub page_size: usize,
}

/// A diagnostic path through the four-level hierarchy, root frame first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Walk {
    pub frames: [Option<PhysAddr>; LEVELS],
}

impl Walk {
    pub fn as_slice(&self) -> &[Option<PhysAddr>] {
        &self.frames
    }
}

/// A batchable request, not proof that old translations have been invalidated.
/// Taking it never flushes hardware or authorizes page reclamation by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushRequest {
    None,
    Page(VirtAddr),
    All,
}

impl FlushRequest {
    pub fn merge(&mut self, other: Self) {
        *self = match (*self, other) {
            (Self::None, request) | (request, Self::None) => request,
            (Self::Page(a), Self::Page(b)) if a == b => Self::Page(a),
            _ => Self::All,
        };
    }
}

/// Architecture-specific entry encoding, not traversal or frame ownership.
///
/// # Safety
/// Implementations must have an eight-byte integer representation, permit the
/// all-zero empty value, and encode/decode table frame addresses faithfully.
/// `is_leaf` must distinguish data mappings from tables at the supplied level
/// (level zero is the lowest level), so data frames are never recursively freed.
pub unsafe trait PageTableEntry: Copy {
    fn new_table(next: PhysAddr) -> Self;
    fn new_page(target: PhysAddr, flags: MapFlags) -> PagingResult<Self>;
    fn is_present(self, level: usize) -> bool;
    fn is_leaf(self, level: usize) -> bool;
    fn paddr(self) -> PhysAddr;
    fn flags(self) -> MapFlags;
}

/// Address validation and entry encoding for four-level, 4 KiB, 512-entry tables.
///
/// # Safety
/// Geometry and address validation must match the entry encoding. Every accepted
/// paging-frame address must round-trip without truncation in a table entry.
pub unsafe trait PagingFormat {
    type Entry: PageTableEntry;
    const VA_BITS: usize;
    const PA_BITS: usize;
    fn vaddr_valid(addr: VirtAddr) -> bool;
    fn paddr_valid(addr: PhysAddr) -> bool {
        Self::PA_BITS == usize::BITS as usize || addr.as_usize() >> Self::PA_BITS == 0
    }
}

/// OS-provided table frames and the kernel mapping through which to access them.
///
/// # Safety
/// Allocations must be unique, nonzero, aligned 4 KiB frames. The frame pointer
/// must stay valid while owned. Freeing must not allocate from the heap.
pub unsafe trait PageTableMemory {
    fn alloc_frame() -> Option<PhysAddr>;
    unsafe fn free_frame(frame: PhysAddr);
    unsafe fn frame_ptr(frame: PhysAddr) -> *mut u8;
}

pub struct KernelFrames;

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
pub type KernelPageTable = PageTable<crate::arch::pagetable::Format, KernelFrames>;
