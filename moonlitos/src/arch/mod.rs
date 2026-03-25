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

use crate::utils::allocator::PageAllocator;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".bss.stack")]
static mut BOOT_STACK: [u8; 64 * 1024] = [0; 64 * 1024];
#[unsafe(no_mangle)]
#[unsafe(link_section = ".bss.heap")]
static mut BOOT_HEAP: [u8; 1024 * 1024] = [0; 1024 * 1024];
#[unsafe(no_mangle)]
#[unsafe(link_section = ".bss.kernel_page_table")]
static mut KERNEL_PAGE_TABLE: [u8; 4096] = [0; 4096];

pub static mut PHYSICAL_PAGE_ALLOCATOR: *mut PageAllocator = core::ptr::null_mut();
