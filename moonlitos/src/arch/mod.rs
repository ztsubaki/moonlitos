#[cfg(target_arch = "riscv64")]
pub mod rv64;

#[cfg(target_arch = "riscv64")]
#[allow(unused)]
pub use rv64 as arch;
