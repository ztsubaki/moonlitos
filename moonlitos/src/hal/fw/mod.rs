#[cfg(target_arch = "riscv64")]
mod sbi;

#[cfg(target_arch = "riscv64")]
pub use sbi::console_putchar;

#[cfg(target_arch = "riscv64")]
pub use sbi::shutdown;
