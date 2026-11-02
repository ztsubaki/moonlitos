mod boot_memory;
mod dev;
mod fw;

use log::{info, warn};

pub(crate) use boot_memory::{BootMemoryRegions, MemoryRegion};

pub use fw::console_putchar;
pub fn shutdown() -> ! {
    warn!("The system will be shuting down");
    fw::shutdown()
}

pub(crate) fn hw_init(a1: usize) -> BootMemoryRegions {
    let fdt_addr = a1 as *const u32;
    let address = if a1 != 0
        && a1 % core::mem::align_of::<u32>() == 0
        && unsafe { fdt_addr.read_volatile() } == 0xedfe0dd0
    {
        info!("FDT found at a1 address {:#x}", a1);
        Some(a1)
    } else {
        info!("No FDT found at address {:#x}", a1);
        None
    };
    #[cfg(target_arch = "loongarch64")]
    let address = address.or_else(|| {
        if unsafe { (0x100000 as *const u32).read_volatile() } == 0xedfe0dd0 {
            info!("FDT found at address {:#x}", 0x100000);
            Some(0x100000)
        } else {
            info!("No FDT found at address {:#x}", 0x100000);
            None
        }
    });
    let address = address.expect("No FDT found; cannot initialize boot memory");
    dev::fdt_init(address);
    let fdt = dev::FDT.get();
    boot_memory::collect(&fdt)
}
