use core::{cell::RefCell, cmp::min};

use super::{Address, PageNumber};
use log::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum PageType {
    KernelPage,
    UserPage,
    SlabPage,
    PageTable,
    PageInfo,
    Reserved,
    Unused,
}

pub struct PageManager<'a> {
    allocators: RefCell<&'a mut [PageAllocator<'a>]>,
}

unsafe impl Sync for PageManager<'_> {}

pub struct PageAllocator<'a> {
    mem_area: &'a super::MemArea,
    first_free: usize,
    total_pages: usize,
    used_pages: usize,
    page_info: &'a mut [Pinfo],
}

pub struct Pinfo {
    page_type: PageType,
    slab_size: usize,
    mmap_size: usize,
    page: *mut Page,
    alloced: bool,
    next_free: usize,
}

unsafe impl Sync for Pinfo {}
unsafe impl Send for Pinfo {}

pub struct Page {
    _data: [u8; 4096],
}

unsafe extern "C" {
    fn BASE_ADDRESS();
    fn DATA_START();
}

impl<'a> PageAllocator<'a> {
    pub fn new(mem_area: &'a super::MemArea) -> Self {
        let data_start = DATA_START as *const () as usize;
        let base_address = BASE_ADDRESS as *const () as usize;
        let start_page = PageNumber::from(mem_area.start);
        let end_page =
            PageNumber::from(Address::from(mem_area.start) + Address::from(mem_area.size));
        let mut current_page = start_page;
        let mut page_info_start = mem_area.start;
        if data_start >= mem_area.start.into()
            && (DATA_START as *const () as usize) < (mem_area.start + mem_area.size).into()
        {
            page_info_start = (data_start + 4096).into();
        }
        let page_info = unsafe {
            core::slice::from_raw_parts_mut(
                usize::from(page_info_start) as *mut Pinfo,
                (end_page.page - start_page.page) as usize,
            )
        };
        let mut total_pages = 0;
        let mut free_pages = 0;
        let mut used_pages = 0;
        let page_info_end =
            page_info.last().unwrap() as *const Pinfo as usize + core::mem::size_of::<Pinfo>();
        let mut first_free = (end_page.page - start_page.page) as usize;
        for (index, page) in page_info.iter_mut().enumerate() {
            if Address::from(current_page) < Address::from(base_address) {
                page.page_type = PageType::Reserved;
                page.alloced = true;
                page.next_free = (end_page.page - start_page.page) as usize;
                used_pages += 1;
            } else if Address::from(current_page) < Address::from(data_start + 4096) {
                page.page_type = PageType::KernelPage;
                page.alloced = true;
                page.next_free = (end_page.page - start_page.page) as usize;
                used_pages += 1;
            } else if Address::from(current_page) < Address::from(page_info_end) {
                page.page_type = PageType::PageInfo;
                page.alloced = true;
                page.next_free = (end_page.page - start_page.page) as usize;
                used_pages += 1;
            } else {
                first_free = min(index, first_free);
                page.page_type = PageType::Unused;
                page.alloced = false;
                page.next_free = index + 1;
                free_pages += 1;
            }
            page.page = usize::from(Address::from(current_page)) as *mut Page;
            page.slab_size = 0;
            page.mmap_size = 0;
            current_page.page += 1;
            total_pages += 1;
        }
        assert!((*page_info).len() == total_pages);
        assert!(free_pages + used_pages == total_pages);
        assert!(total_pages == (end_page.page - start_page.page) as usize);
        assert!(first_free < total_pages);
        assert!(page_info[first_free].alloced == false);
        info!(
            "Last page: {:#x}",
            page_info.last().unwrap() as *const Pinfo as usize
        );
        Self {
            mem_area,
            first_free,
            total_pages,
            used_pages,
            page_info,
        }
    }
    fn get_page_idx(&self, page: PageNumber) -> Option<usize> {
        let page_number = page.page;
        let start_page = PageNumber::from(self.mem_area.start);
        let end_page = PageNumber::from(
            Address::from(self.mem_area.start) + Address::from(self.mem_area.size),
        );
        if page_number < start_page.page || page_number >= end_page.page {
            return None;
        }
        Some((page_number - start_page.page) as usize)
    }

    #[allow(dead_code)]
    pub fn print(&self) {
        let start_page = PageNumber::from(self.mem_area.start);
        let end_page = PageNumber::from(
            Address::from(self.mem_area.start) + Address::from(self.mem_area.size),
        );
        for page_number in start_page.page..end_page.page {
            let idx = self.get_page_idx(PageNumber { page: page_number }).unwrap();
            let pinfo = &self.page_info[idx];
            info!(
                "Page {:08x}: type={:?}, alloced={}, slab_size={}, mmap_size={}",
                page_number, pinfo.page_type, pinfo.alloced, pinfo.slab_size, pinfo.mmap_size
            );
        }
        info!(
            "Total pages: {}, Used pages: {}, Free pages: {}, First free: {}",
            self.total_pages,
            self.used_pages,
            self.total_pages - self.used_pages,
            self.first_free
        );
    }
    fn alloc_page(&mut self) -> Option<PageNumber> {
        if self.first_free >= self.total_pages {
            return None;
        }
        let pinfo = &mut self.page_info[self.first_free];
        self.first_free = pinfo.next_free;
        pinfo.alloced = true;
        pinfo.page_type = PageType::KernelPage;
        self.used_pages += 1;
        Some(PageNumber::from(pinfo.page as usize))
    }

    fn free_page(&mut self, page: PageNumber) -> Option<()> {
        let idx = self.get_page_idx(page)?;
        let pinfo = &mut self.page_info[idx];
        pinfo.alloced = false;
        pinfo.next_free = self.first_free;
        pinfo.page_type = PageType::Unused;
        self.first_free = idx;
        self.used_pages -= 1;
        return Some(());
    }
}

impl Page {
    pub fn get_page_number(&self) -> PageNumber {
        PageNumber {
            page: (self as *const Page as usize) >> 12,
        }
    }
}

impl<'a> PageManager<'a> {
    pub fn new(allocators: &'a mut [PageAllocator<'a>]) -> Self {
        Self {
            allocators: RefCell::new(allocators),
        }
    }

    pub fn alloc_page(&self) -> Option<PageNumber> {
        for allocator in self.allocators.borrow_mut().iter_mut() {
            if let Some(page) = allocator.alloc_page() {
                return Some(page);
            }
        }
        None
    }

    pub fn free_page(&self, page: PageNumber) {
        for allocator in self.allocators.borrow_mut().iter_mut() {
            if let Some(_) = allocator.free_page(page) {
                return;
            }
        }
    }

    #[allow(dead_code)]
    pub fn print(&self) {
        for allocator in self.allocators.borrow().iter() {
            info!(
                "Memory Area: start={:08x}, size={:08x}",
                usize::from(allocator.mem_area.start),
                usize::from(allocator.mem_area.size)
            );
        }
    }
}
