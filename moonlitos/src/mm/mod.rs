mod allocator;
mod bump;
mod page;
mod slab;

use core::{
    ops::{Add, Sub},
    slice,
};

use crate::hal;
use crate::mm::bump::BumpArena;
use crate::mm::page::PageAllocator;
use crate::utils::KernelGlobal;
use log::info;

pub static MEMAREA: KernelGlobal<&'static [MemArea]> = KernelGlobal::new();
pub static PAGE_MGR: KernelGlobal<page::PageManager<'static>> = KernelGlobal::new();

unsafe extern "C" {
    fn DATA_START();
}

pub struct MemArea {
    start: Address,
    size: Address,
}

unsafe impl Sync for MemArea {}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Address {
    addr: usize,
}
#[derive(Clone, Copy)]
pub struct PageNumber {
    page: usize,
}

impl Add<Address> for Address {
    type Output = Address;

    fn add(self, other: Address) -> Address {
        Address {
            addr: self.addr + other.addr,
        }
    }
}

impl Sub<Address> for Address {
    type Output = Address;

    fn sub(self, other: Address) -> Address {
        Address {
            addr: self.addr - other.addr,
        }
    }
}

impl From<Address> for PageNumber {
    fn from(addr: Address) -> Self {
        PageNumber {
            page: addr.addr >> 12,
        }
    }
}

impl From<PageNumber> for Address {
    fn from(page: PageNumber) -> Self {
        Address {
            addr: page.page << 12,
        }
    }
}

impl From<usize> for Address {
    fn from(addr: usize) -> Self {
        Address { addr }
    }
}

impl From<Address> for usize {
    fn from(addr: Address) -> Self {
        addr.addr
    }
}

impl From<usize> for PageNumber {
    fn from(addr: usize) -> Self {
        PageNumber { page: addr >> 12 }
    }
}

impl From<PageNumber> for usize {
    fn from(page: PageNumber) -> Self {
        page.page << 12
    }
}

impl Add<PageNumber> for PageNumber {
    type Output = PageNumber;

    fn add(self, other: PageNumber) -> PageNumber {
        PageNumber {
            page: self.page + other.page,
        }
    }
}

impl Add<PageNumber> for usize {
    type Output = PageNumber;

    fn add(self, other: PageNumber) -> PageNumber {
        PageNumber {
            page: self + other.page,
        }
    }
}

pub fn init() {
    let mut init_bump_arena: BumpArena<'static> =
        unsafe { bump::BumpArena::new(DATA_START as *const () as usize, 4096) };
    let data_start = DATA_START as *const () as usize;
    let mut fdt_node = hal::FDT
        .get()
        .get_node()
        .unwrap()
        .get_child()
        .expect("No child found for fdt root!");
    let mut mem_area_count = 0;
    loop {
        if fdt_node.get_name().to_str().unwrap().starts_with("memory") {
            let mut property = fdt_node.get_property();
            let mut is_memory_type = false;
            let mut values = [0u8; 16];
            while let Some(prop) = property {
                let name = prop
                    .get_name()
                    .unwrap()
                    .to_str()
                    .unwrap_or("<invalid utf-8>");
                if name == "device_type" && prop.get_value() == b"memory\0" {
                    is_memory_type = true;
                }
                if name == "reg" {
                    let value = prop.get_value();
                    if value.len() >= 16 {
                        values.copy_from_slice(&value[0..16]);
                    }
                }
                property = prop.next();
            }
            if is_memory_type {
                let start = usize::from_be_bytes(values[0..8].try_into().unwrap());
                let size = usize::from_be_bytes(values[8..16].try_into().unwrap());

                info!(
                    "Memory region: start=0x{:016x}, end=0x{:016x}, total={}MiB",
                    start,
                    start + size,
                    size >> 20
                );
                init_bump_arena
                    .alloc(|| MemArea {
                        start: start.into(),
                        size: size.into(),
                    })
                    .expect("Failed to allocate memory for MemArea");
                mem_area_count += 1;
            }
        }
        match fdt_node.get_next() {
            Some(node) => fdt_node = node,
            None => break,
        }
    }
    if mem_area_count == 0 {
        panic!("No memory regions found in FDT!");
    }
    unsafe {
        MEMAREA.init(slice::from_raw_parts(
            data_start as *const MemArea,
            mem_area_count,
        ));
    }
    let page_allocators = init_bump_arena
        .alloc_slice::<PageAllocator<'static>, _>(mem_area_count, |i| {
            page::PageAllocator::new(&MEMAREA.get()[i])
        })
        .expect("Not enough memory to allocate page allocators");
    unsafe { PAGE_MGR.init(page::PageManager::new(page_allocators)) };
    PAGE_MGR.get().print();
    allocator::KERNEL_ALLOCATOR.init();
}
