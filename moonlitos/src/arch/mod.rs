#[cfg(target_arch = "riscv64")]
pub mod rv64;

#[cfg(target_arch = "riscv64")]
#[allow(unused)]
pub use rv64::*;

#[cfg(target_arch = "loongarch64")]
pub mod la64;

#[cfg(target_arch = "loongarch64")]
#[allow(unused)]
pub use la64::*;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".bss.stack")]
static BOOT_STACK: [u8; 64 * 1024] = [0; 64 * 1024];
