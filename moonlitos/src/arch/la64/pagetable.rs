//! LoongArch 4 KiB/four-level geometry and entry encoding, not MMU setup.
//!
//! Encoding follows the actual ArceOS `LA64PTE` implementation:
//! <https://github.com/arceos-org/page_table_multiarch/blob/85fb75ef/page_table_entry/src/arch/loongarch64.rs>.
//! See also LoongArch Vol. 1, “Multi-level Page Table Structure Supported by
//! page walking” and “TLB Refill Exception Entry Low-order Bits”:
//! <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html>.

use crate::mm::pagetable::{
    FlushRequest, MapFlags, PageTableEntry, PagingError, PagingFormat, PagingResult, PhysAddr,
    VirtAddr,
};

pub struct Format;

// SAFETY: four 9-bit indices and a 12-bit offset cover the selected 48-bit VA
// geometry; nonzero 48-bit paging-frame addresses fit the directory codec.
unsafe impl PagingFormat for Format {
    type Entry = Entry;
    const VA_BITS: usize = 48;
    const PA_BITS: usize = 48;

    fn flush_local(request: FlushRequest) {
        super::mmu::flush(request);
    }

    fn vaddr_valid(addr: VirtAddr) -> bool {
        let upper = (addr.as_usize() as isize) >> (Self::VA_BITS - 1);
        upper == 0 || upper == -1
    }
}

/// Directory entries contain a physical byte address without leaf flags.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Entry(u64);

impl Entry {
    const V: u64 = 1 << 0;
    const D: u64 = 1 << 1;
    const PLV3: u64 = 3 << 2;
    const MAT_MASK: u64 = 3 << 4;
    const MAT_CC: u64 = 1 << 4;
    // Global at level zero; huge-page indicator in a directory entry.
    const GH: u64 = 1 << 6;
    const P: u64 = 1 << 7;
    const W: u64 = 1 << 8;
    const NR: u64 = 1 << 61;
    const NX: u64 = 1 << 62;
    const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;
    const ACCESS: u64 = MapFlags::READ.bits() | MapFlags::WRITE.bits() | MapFlags::EXEC.bits();
    const SUPPORTED: u64 = Self::ACCESS | MapFlags::USER.bits() | MapFlags::DEVICE.bits();
}

// SAFETY: the transparent u64 permits zero as empty. Directory presence uses
// its address, not V; level-aware GH interpretation prevents descending into
// huge data pages. A directory cannot refer to physical frame zero, whose
// hardware representation is indistinguishable from an empty entry.
unsafe impl PageTableEntry for Entry {
    fn new_table(next: PhysAddr) -> Self {
        Self(next.as_usize() as u64 & Self::ADDR_MASK)
    }

    fn new_page(target: PhysAddr, flags: MapFlags) -> PagingResult<Self> {
        if flags.bits() & !Self::SUPPORTED != 0 || flags.bits() & Self::ACCESS == 0 {
            return Err(PagingError::UnsupportedFlags);
        }
        if !Format::paddr_valid(target) {
            return Err(PagingError::InvalidAddress);
        }
        if target.as_usize() & 0xfff != 0 {
            return Err(PagingError::Unaligned);
        }
        let mut bits = target.as_usize() as u64 | Self::V | Self::P;
        if !flags.contains(MapFlags::READ) {
            bits |= Self::NR;
        }
        // W is the page-walk permission; D grants stores in the resulting TLB
        // entry. Pre-set both for writable pages instead of requiring a fault.
        if flags.contains(MapFlags::WRITE) {
            bits |= Self::W | Self::D;
        }
        if !flags.contains(MapFlags::EXEC) {
            bits |= Self::NX;
        }
        if flags.contains(MapFlags::USER) {
            bits |= Self::PLV3;
        }
        // MAT=00 is strongly ordered uncached device memory; normal RAM is
        // coherent cached (01). Never silently substitute weakly uncached (10).
        if !flags.contains(MapFlags::DEVICE) {
            bits |= Self::MAT_CC;
        }
        Ok(Self(bits))
    }

    fn is_present(self, level: usize) -> bool {
        if level > 0 && self.0 & Self::GH == 0 {
            self.0 & Self::ADDR_MASK != 0
        } else {
            self.0 & (Self::V | Self::P) == Self::V | Self::P
        }
    }

    fn is_leaf(self, level: usize) -> bool {
        self.is_present(level) && (level == 0 || self.0 & Self::GH != 0)
    }

    fn paddr(self) -> PhysAddr {
        // For huge leaves the common walker must discard the page-size offset
        // bits, including the huge-page G flag at bit 12.
        PhysAddr::new((self.0 & Self::ADDR_MASK) as usize)
    }

    fn flags(self) -> MapFlags {
        if !self.is_present(0) {
            return MapFlags(0);
        }
        let mut flags = MapFlags(0);
        if self.0 & Self::NR == 0 {
            flags = flags | MapFlags::READ;
        }
        if self.0 & Self::W != 0 {
            flags = flags | MapFlags::WRITE;
        }
        if self.0 & Self::NX == 0 {
            flags = flags | MapFlags::EXEC;
        }
        if self.0 & Self::PLV3 == Self::PLV3 {
            flags = flags | MapFlags::USER;
        }
        if self.0 & Self::MAT_MASK == 0 {
            flags = flags | MapFlags::DEVICE;
        }
        flags
    }
}
