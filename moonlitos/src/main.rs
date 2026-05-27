#![no_std]
#![no_main]

mod arch;
mod hal;
mod mm;
mod utils;

use arch::arch::ARCH_NAME;
use hal::shutdown;
use log::{error, info, trace};
extern crate alloc;
use alloc::vec::Vec;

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
    //    KernelAllocator::init();
    hal::hw_init(a1);
    mm::init();
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    let page = mm::PAGE_MGR.get().alloc_page().unwrap();
    info!("Page alloc: {:#08x}", usize::from(page));
    mm::PAGE_MGR.get().free_page(page);
    info!("Page freed: {:#08x}", usize::from(page));
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    info!(
        "Page alloc: {:#08x}",
        usize::from(mm::PAGE_MGR.get().alloc_page().unwrap())
    );
    let mut vec = Vec::new();
    for i in 0..10 {
        vec.push(i);
    }
    info!("Test vector: {:?}", vec);
    info!("Vector address: {:p}", vec.as_ptr());
    drop(vec);
    let mut vec2 = Vec::with_capacity(10);
    for i in 0..10 {
        vec2.push(i * i);
    }
    info!("Test vector with capacity: {:?}", vec2);
    info!("Vector with capacity address: {:p}", vec2.as_ptr());
    let mut vec3 = Vec::new();
    for i in 0..100 {
        vec3.push(i * i * i);
    }
    info!("Test vector with more elements: {:?}", vec3);
    info!("Vector with more elements address: {:p}", vec3.as_ptr());
    info!("Test vector after vec3: {:?}", vec2);
    info!("Initialization complete, shutting down.");
    shutdown();
}

use core::panic::PanicInfo;

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    error!("{}", info.message());
    shutdown();
}
