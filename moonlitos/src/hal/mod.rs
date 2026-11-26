//! Two-stage firmware bootstrap and post-MM system discovery.
//!
//! Early boot translates firmware data into MM's plain memory-region records.
//! MM sees only a slice; HAL keeps the raw FDT/EFI addresses for late discovery.
//!
//! HAL initializes each device by binding its first matching static driver and
//! invoking probe. No runtime driver instance owns resources here. Filesystems
//! produced by probes are registered with VFS without selecting a system root.
//! Successful image probes explicitly return source pages to MM; failed imports
//! leave their bitmap bits and bytes unchanged.

pub(crate) mod boot;
pub(crate) mod clock;
pub mod device;
mod discovery;
pub(crate) mod drivers;
mod firmware;
mod fw;

use log::{info, warn};

pub(crate) use discovery::init;
pub use fw::console_putchar;
pub(crate) use fw::console_read;

pub(crate) fn run_tests() {
    boot::run_tests();
    discovery::run_tests();
    drivers::run_tests();
    info!("HAL firmware and initramfs checks PASS");
}

pub fn shutdown() -> ! {
    warn!("The system will be shuting down");
    fw::shutdown()
}
