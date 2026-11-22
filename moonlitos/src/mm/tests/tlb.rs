//! Shared translation/remapping checks, entered only after kernel paging is live.

use crate::arch::mmu;
use crate::mm::pagetable::{MapFlags, PagingError, PhysAddr, VirtAddr};
use crate::mm::{KernelPageTable, PAGE_MGR, kernel::KERNEL_SPACE};

// VSEG=0xf cannot hit LA64's VSEG=0 DMW; this is also a canonical Sv48 VA.
const ALIAS: VirtAddr = VirtAddr::new(0xffff_8000_0010_0000);
const INITIAL_A: usize = 0x1234_5678;
const INITIAL_B: usize = 0x8765_4321;
const WRITTEN_A: usize = 0x1357_2468;
const WRITTEN_B: usize = 0x8642_7531;

// Match the physical access path's memory type: LA64 uses an uncached DMW,
// while baseline RISC-V takes ordinary RAM attributes from the platform PMA.
#[cfg(target_arch = "loongarch64")]
const RAM_FLAGS: MapFlags = MapFlags(MapFlags::READ.0 | MapFlags::WRITE.0 | MapFlags::DEVICE.0);
#[cfg(target_arch = "riscv64")]
const RAM_FLAGS: MapFlags = MapFlags(MapFlags::READ.0 | MapFlags::WRITE.0);

unsafe fn exercise(table: &mut KernelPageTable, a: usize, b: usize) -> Result<(), &'static str> {
    let alias = ALIAS.as_usize() as *mut usize;
    unsafe {
        if alias.read_volatile() != INITIAL_A {
            return Err("Alias did not translate to A");
        }
        alias.write_volatile(WRITTEN_A);
        if (a as *const usize).read_volatile() != WRITTEN_A {
            return Err("Alias write did not reach A");
        }
    }
    // The old translation has been used. unmap invalidates and returns empty
    // intermediate tables before map builds the replacement path.
    table.unmap(ALIAS).map_err(|_| "Alias unmap failed")?;
    table
        .map(ALIAS, PhysAddr::new(b), RAM_FLAGS)
        .map_err(|_| "Alias remap failed")?;
    mmu::flush(table.take_flush());
    unsafe {
        if alias.read_volatile() != INITIAL_B {
            return Err("TLB invalidation retained A instead of B");
        }
        alias.write_volatile(WRITTEN_B);
        if (b as *const usize).read_volatile() != WRITTEN_B {
            return Err("Remapped write did not reach B");
        }
        if (a as *const usize).read_volatile() != WRITTEN_A {
            return Err("Remapped write changed A");
        }
    }
    Ok(())
}

pub(super) fn test_tlb() {
    let mut space = KERNEL_SPACE.get();
    let table = &mut space.table;
    let before = table.walk(ALIAS).unwrap();
    // Use a previously empty high root slot; never overwrite existing mappings
    // or reclaim table frames that belonged to the kernel before this test.
    assert!(
        before.as_slice()[1..].iter().all(Option::is_none),
        "TLB test high slot is in use"
    );
    let a = PAGE_MGR.get().alloc_page().expect("No TLB data page A");
    let b = PAGE_MGR.get().alloc_page().expect("No TLB data page B");
    let a_addr = usize::from(a);
    let b_addr = usize::from(b);
    unsafe {
        (a_addr as *mut usize).write_volatile(INITIAL_A);
        (b_addr as *mut usize).write_volatile(INITIAL_B);
    }
    table.map(ALIAS, a.into(), RAM_FLAGS).unwrap();
    mmu::flush(table.take_flush());
    let result = unsafe { exercise(table, a_addr, b_addr) };
    // Even a failed value check restores the original empty high branch.
    // Remapping can leave the leaf absent on error, so handle that state too.
    match table.unmap(ALIAS) {
        Ok(_) | Err(PagingError::NotMapped) => {}
        Err(error) => panic!("TLB test alias cleanup failed: {:?}", error),
    }
    assert_eq!(
        table.walk(ALIAS).unwrap(),
        before,
        "TLB test did not restore the high branch"
    );
    unsafe {
        PAGE_MGR.get().free_page(a);
        PAGE_MGR.get().free_page(b);
    }
    result.expect("Hardware translation/TLB check failed after high-branch restoration");
}
