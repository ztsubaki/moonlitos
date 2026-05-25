use super::{Address, PageNumber};
use log::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageType {
    KernelPage,
    UserPage,
    SlabPage,
    PageTable,
    PageInfo,
    Reserved,
    Unused,
}

struct PageAllocator {
    free_list: *mut Pinfo,
    total_pages: usize,
    used_pages: usize,
}

pub struct Pinfo {
    page_type: PageType,
    slab_size: usize,
    mmap_size: usize,
    page: *mut Page,
    alloced: bool,
    next_free: *mut Pinfo,
}
struct Page {
    _data: [u8; 4096],
}

unsafe extern "C" {
    fn BASE_ADDRESS();
    fn DATA_START();
}

pub fn init() {
    let base_address = BASE_ADDRESS as *const () as usize;
    let data_start = DATA_START as *const () as usize;
    for mem_area in *super::MEMAREA.get() {
        let start_page = PageNumber::from(mem_area.start);
        let _end_page =
            PageNumber::from(Address::from(mem_area.start) + Address::from(mem_area.size));
        let mut current_page = start_page;
        let mut pinfos = mem_area.page_info.borrow_mut();
        for page in pinfos.iter_mut() {
            if Address::from(current_page) < Address::from(base_address) {
                page.page_type = PageType::Reserved;
                page.alloced = true;
                page.next_free = core::ptr::null_mut();
            } else if Address::from(current_page) < Address::from(data_start + 4096) {
                page.page_type = PageType::KernelPage;
                page.alloced = true;
                page.next_free = core::ptr::null_mut();
            } else {
                page.page_type = PageType::Unused;
                page.alloced = false;
                page.next_free = unsafe { (page as *mut Pinfo).add(1) };
            }
            page.page = usize::from(Address::from(current_page)) as *mut Page;
            page.slab_size = 0;
            page.mmap_size = 0;
            current_page.page += 1;
        }
        pinfos.last_mut().unwrap().next_free = core::ptr::null_mut();
    }
}

impl PageAllocator {
    fn alloc_page(&mut self) -> Option<*mut Page> {
        if self.free_list.is_null() {
            return None;
        }
        let pinfo = unsafe { &mut *self.free_list };
        self.free_list = pinfo.next_free;
        pinfo.alloced = true;
        self.used_pages += 1;
        Some(pinfo.page)
    }

    fn free_page(&mut self, page: *mut Page) {
        let page_number = page as usize >> 12;
        let pinfo_addr = (page_number * size_of::<Pinfo>()) + (page_number * size_of::<Page>());
        let pinfo = unsafe { &mut *(pinfo_addr as *mut Pinfo) };
        pinfo.alloced = false;
        pinfo.next_free = self.free_list;
        self.free_list = pinfo as *mut Pinfo;
        self.used_pages -= 1;
    }
}
