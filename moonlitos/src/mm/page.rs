use super::{Address, PageNumber};

enum PageType {
    KernelPage,
    UserPage,
    SlabPage,
    PageTable,
    PageInfo,
    Reserved,
    Unused,
    EndOfMemory,
}

struct PageAllocator {
    free_list: *mut Pinfo,
    total_pages: usize,
    used_pages: usize,
}

struct Pinfo {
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
}

fn page(address: usize) -> usize {
    address >> 12
}

pub fn init(info_addr: Address) {
    /*    let page_info_addr = usize::from(info_addr) as *const () as usize;
        let mut offset = 0;
        let page_info_size = size_of::<Pinfo>();
        for i in unsafe { page(MEMORY_BASE) }..page(BASE_ADDRESS as *const () as usize) as usize {
            let pinfo_addr = page_info_addr + offset;
            let pinfo = unsafe { &mut *(pinfo_addr as *mut Pinfo) };
            pinfo.page_type = PageType::Reserved;
            pinfo.slab_size = 0;
            pinfo.mmap_size = 0;
            pinfo.page = (i<<12) as *mut Page;
            pinfo.alloced = true;
            pinfo.next_free = core::ptr::null_mut();
            offset += page_info_size;
        }
        for i in page(BASE_ADDRESS as *const () as usize)..page(page_info_addr) as usize {
            let pinfo_addr = page_info_addr + offset;
            let pinfo = unsafe { &mut *(pinfo_addr as *mut Pinfo) };
            pinfo.page_type = PageType::KernelPage;
            pinfo.slab_size = 0;
            pinfo.mmap_size = 0;
            pinfo.page = (i<<12) as *mut Page;
            pinfo.alloced = true;
            pinfo.next_free = core::ptr::null_mut();
            offset += page_info_size;
        }
        for i in page(page_info_addr) as usize..unsafe{page(MEMORY_BASE + MEMORY_SIZE)} as usize {
            let pinfo_addr = page_info_addr + offset;
            let pinfo = unsafe { &mut *(pinfo_addr as *mut Pinfo) };
            pinfo.page_type = PageType::Unused;
            pinfo.slab_size = 0;
            pinfo.mmap_size = 0;
            pinfo.page = (i<<12) as *mut Page;
            pinfo.alloced = false;
            offset += page_info_size;
            pinfo.next_free = (page_info_addr + offset) as * mut Pinfo;
        }
        let end_of_memory_addr = page_info_addr + offset;
        let pinfo = unsafe { &mut *(end_of_memory_addr as *mut Pinfo) };
        pinfo.page_type = PageType::EndOfMemory;
        pinfo.slab_size = 0;
        pinfo.mmap_size = 0;
        pinfo.page = core::ptr::null_mut();
        pinfo.alloced = false;
        pinfo.next_free = core::ptr::null_mut();
        for i in page(page_info_addr) as usize..page(page_info_addr + offset) as usize {
            let pinfo_addr = page_info_addr + (i - unsafe{page(MEMORY_BASE)} as usize) * page_info_size;
            let pinfo = unsafe { &mut *(pinfo_addr as *mut Pinfo) };
            pinfo.page_type = PageType::PageInfo;
            pinfo.alloced = true;
        }
    */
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
