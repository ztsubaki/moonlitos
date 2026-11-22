//! Sv48 geometry and entry encoding; traversal and ownership live in `mm`.
//!
//! RISC-V Privileged Architecture, Supervisor ISA §§11.1.3–11.1.5:
//! <https://docs.riscv.org/reference/isa/v20260120/priv/supervisor.html#sv48>.
//! The baseline format does not assume Svpbmt, Svnapot, or hardware A/D updates.

use crate::mm::pagetable::{
    FlushRequest, MapFlags, PageTableEntry, PagingError, PagingFormat, PagingResult, PhysAddr,
    VirtAddr,
};

pub struct Format;

// SAFETY: four 9-bit indices plus a 12-bit offset cover canonical Sv48 VAs;
// 56-bit physical addresses fit the codec's 44-bit PPN without truncation.
unsafe impl PagingFormat for Format {
    type Entry = Entry;
    const VA_BITS: usize = 48;
    const PA_BITS: usize = 56;

    fn flush_local(request: FlushRequest) {
        super::mmu::flush(request);
    }

    fn vaddr_valid(addr: VirtAddr) -> bool {
        let upper = (addr.as_usize() as isize) >> (Self::VA_BITS - 1);
        upper == 0 || upper == -1
    }
}

/// An Sv48 PTE: PPN occupies bits 53:10, not a byte-address field.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Entry(u64);

impl Entry {
    const V: u64 = 1 << 0;
    const R: u64 = 1 << 1;
    const W: u64 = 1 << 2;
    const X: u64 = 1 << 3;
    const U: u64 = 1 << 4;
    const A: u64 = 1 << 6;
    const D: u64 = 1 << 7;
    const PPN_MASK: u64 = ((1 << 44) - 1) << 10;
    const ACCESS: u64 = MapFlags::READ.bits() | MapFlags::WRITE.bits() | MapFlags::EXEC.bits();
    const SUPPORTED: u64 = Self::ACCESS | MapFlags::USER.bits();
}

// SAFETY: this is an eight-byte integer with zero as the empty representation.
// V-only entries point to tables; R/W/X distinguish leaves at every level.
unsafe impl PageTableEntry for Entry {
    fn new_table(next: PhysAddr) -> Self {
        Self(((next.as_usize() as u64 >> 12) << 10) | Self::V)
    }

    fn new_page(target: PhysAddr, flags: MapFlags) -> PagingResult<Self> {
        if flags.bits() & !Self::SUPPORTED != 0
            || flags.bits() & Self::ACCESS == 0
            || (flags.contains(MapFlags::WRITE) && !flags.contains(MapFlags::READ))
        {
            return Err(PagingError::UnsupportedFlags);
        }
        if !Format::paddr_valid(target) {
            return Err(PagingError::InvalidAddress);
        }
        if target.as_usize() & 0xfff != 0 {
            return Err(PagingError::Unaligned);
        }
        // Pre-set A/D: no access/dirty fault handler is required for these entries.
        let mut bits = ((target.as_usize() as u64 >> 12) << 10) | Self::V | Self::A;
        if flags.contains(MapFlags::READ) {
            bits |= Self::R;
        }
        if flags.contains(MapFlags::WRITE) {
            bits |= Self::W | Self::D;
        }
        if flags.contains(MapFlags::EXEC) {
            bits |= Self::X;
        }
        if flags.contains(MapFlags::USER) {
            bits |= Self::U;
        }
        Ok(Self(bits))
    }

    fn is_present(self, _level: usize) -> bool {
        self.0 & Self::V != 0
    }

    fn is_leaf(self, level: usize) -> bool {
        self.is_present(level) && self.0 & (Self::R | Self::W | Self::X) != 0
    }

    fn paddr(self) -> PhysAddr {
        PhysAddr::new(((self.0 & Self::PPN_MASK) << 2) as usize)
    }

    fn flags(self) -> MapFlags {
        if !self.is_present(0) {
            return MapFlags(0);
        }
        let mut flags = MapFlags(0);
        if self.0 & Self::R != 0 {
            flags = flags | MapFlags::READ;
        }
        if self.0 & Self::W != 0 {
            flags = flags | MapFlags::WRITE;
        }
        if self.0 & Self::X != 0 {
            flags = flags | MapFlags::EXEC;
        }
        if self.0 & Self::U != 0 {
            flags = flags | MapFlags::USER;
        }
        flags
    }
}
