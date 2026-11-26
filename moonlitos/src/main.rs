#![no_std]
#![no_main]

extern crate alloc;

mod arch;
mod hal;
mod mm;
mod paging;
mod process;
mod utils;
mod vfs;

use arch::ARCH_NAME;
use core::panic::PanicInfo;
use hal::shutdown;
use log::{error, info, trace};

unsafe extern "C" {
    fn stext();
    fn etext();
    fn sdata();
    fn edata();
    fn sbss();
    fn ebss();
    fn srodata();
    fn erodata();
    fn sstack();
    fn estack();
}

#[unsafe(no_mangle)]
pub extern "C" fn os_main(a0: usize, a1: usize, a2: usize) -> ! {
    utils::log::init_logger(|bytes| {
        for &byte in bytes {
            hal::console_putchar(byte);
        }
    });
    info!("MoonlitOS is starting at {}", ARCH_NAME);
    trace!("Memory layout:");
    trace!(
        "{:12}     {:16}     {:16}     {:16}",
        "Section", "Start", "End", "Size"
    );
    trace!(
        "{:12}     {:#016x}     {:#016x}     {:#016x}",
        ".text",
        stext as *const () as usize,
        etext as *const () as usize,
        etext as *const () as usize - stext as *const () as usize
    );
    trace!(
        "{:12}     {:#016x}     {:#016x}     {:#016x}",
        ".rodata",
        srodata as *const () as usize,
        erodata as *const () as usize,
        erodata as *const () as usize - srodata as *const () as usize
    );
    trace!(
        "{:12}     {:#016x}     {:#016x}     {:#016x}",
        ".data",
        sdata as *const () as usize,
        edata as *const () as usize,
        edata as *const () as usize - sdata as *const () as usize
    );
    trace!(
        "{:12}     {:#016x}     {:#016x}     {:#016x}",
        ".bss.kstack",
        sstack as *const () as usize,
        estack as *const () as usize,
        estack as *const () as usize - sstack as *const () as usize
    );
    trace!(
        "{:12}     {:#016x}     {:#016x}     {:#016x}",
        ".bss",
        sbss as *const () as usize,
        ebss as *const () as usize,
        ebss as *const () as usize - sbss as *const () as usize
    );
    let (memory, tables, timer) = hal::boot::probe(a0, a1, a2);
    mm::init(memory.regions());
    hal::init(tables);
    if cfg!(feature = "boot-checks") {
        hal::run_tests();
        mm::tests::run();
        vfs::tests::run();
    }
    process::boot(timer)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    error!("{}", info.message());
    shutdown();
}
