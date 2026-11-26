//! Decode architecture boot arguments and collect memory regions without a heap.
//! Device discovery runs separately, after MM initialization.

use super::firmware;
use crate::arch::Timer;

pub(super) mod memory;
mod tests;

use memory::BootMemoryRegions;

/// Raw, protected firmware storage, consumed once by post-MM discovery.
/// Readability comes from the firmware ABI, not from numeric range checks.
pub(crate) struct FirmwareTables {
    pub(crate) fdt: usize,
    pub(crate) efi: Option<usize>,
}

pub(crate) fn probe(
    _a0: usize,
    a1: usize,
    a2: usize,
) -> (BootMemoryRegions, FirmwareTables, Timer) {
    #[cfg(target_arch = "loongarch64")]
    let (address, efi_address, efi) = {
        let _ = a1;
        let efi = unsafe { firmware::efi_tables(a2) }.expect("Invalid EFI boot handoff");
        let address = firmware::efi_fdt_address(efi.entries).expect("Missing boot FDT");
        (address, Some(a2), Some(efi))
    };
    #[cfg(target_arch = "riscv64")]
    let (address, efi_address, efi) = {
        let _ = a2;
        (a1, None, None)
    };
    let fdt = unsafe { firmware::read_fdt(address) }.expect("Invalid boot FDT");
    let timer = Timer::from_boot(&fdt);
    // MMIO access is still direct, before RV64 replaces the boot address space.
    unsafe { super::clock::init(timer, &fdt) };
    let memory = memory::collect(&fdt, efi.as_ref());
    log::info!(
        "Boot firmware protected: FDT at {:#x}, EFI {:?}",
        address,
        efi_address
    );
    (
        memory,
        FirmwareTables {
            fdt: address,
            efi: efi_address,
        },
        timer,
    )
}

pub(super) fn run_tests() {
    tests::run_tests();
}
