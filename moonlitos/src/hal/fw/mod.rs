#[cfg(target_arch = "riscv64")]
mod sbi;

#[cfg(target_arch = "riscv64")]
pub use sbi::console_putchar;
#[cfg(target_arch = "riscv64")]
pub(crate) use sbi::console_read;

#[cfg(target_arch = "riscv64")]
pub use sbi::shutdown;

#[cfg(target_arch = "loongarch64")]
mod la64;

#[cfg(target_arch = "loongarch64")]
pub use la64::console_putchar;
#[cfg(target_arch = "loongarch64")]
pub(crate) use la64::console_read;

#[cfg(target_arch = "loongarch64")]
pub use la64::shutdown;
