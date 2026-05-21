mod dev;
mod fw;

use log::{info, warn};

pub use dev::FDT;

pub struct MemoryRegion {
    pub start: usize,
    pub size: usize,
}

pub use fw::console_putchar;
pub fn shutdown() -> ! {
    warn!("The system will be shuting down");
    fw::shutdown()
}

pub fn hw_init(a1: usize) {
    let fdt_addr = a1 as *const u32;

    if unsafe { fdt_addr.read_volatile() } == 0xedfe0dd0 {
        info!("FDT found at a1 address {:#x}", a1);
        dev::fdt_init(a1);
        return;
    }
    info!("No FDT found at address {:#x}", a1);
    #[cfg(target_arch = "loongarch64")]
    {
        if unsafe { (0x100000 as *const u32).read_volatile() } == 0xedfe0dd0 {
            info!("FDT found at address {:#x}", 0x100000);
            dev::fdt_init(0x100000);
            return;
        }
        info!("No FDT found at address {:#x}", 0x100000);
    }
    warn!("No FDT found, hardware initialization may be incomplete");
}
