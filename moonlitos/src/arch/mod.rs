#[cfg(target_arch = "riscv64")]
pub mod rv64;

#[cfg(target_arch = "riscv64")]
#[allow(unused)]
pub use rv64 as arch;

#[cfg(target_arch = "loongarch64")]
pub mod la64;

#[cfg(target_arch = "loongarch64")]
#[allow(unused)]
pub use la64 as arch;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".bss.kstack")]
static mut BOOT_STACK: [u8; 1024 * 1024] = [0; 1024 * 1024];
