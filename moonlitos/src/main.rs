#![no_std]
#![no_main]

extern crate alloc;

mod arch;
mod hal;
mod mm;
mod utils;

use arch::ARCH_NAME;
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
pub extern "C" fn os_main(_a0: usize, a1: usize) -> ! {
    utils::log::init_logger();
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
    let memory = hal::hw_init(a1);
    mm::init(memory);

    mm::tests::run();

    info!("Initialization complete, shutting down.");
    shutdown();
}

use core::panic::PanicInfo;

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    error!("{}", info.message());
    shutdown();
}
