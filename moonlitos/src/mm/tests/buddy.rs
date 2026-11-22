use crate::mm::{PAGE_MGR, PAGE_SIZE, bitmap::FrameBitmap, page::PageManager};

pub(super) fn test_buddy() {
    const ORDERS: [usize; 3] = [0, 1, 4];
    let mut blocks = [None; ORDERS.len()];
    for (index, &order) in ORDERS.iter().enumerate() {
        let page = PAGE_MGR
            .get()
            .alloc(order)
            .expect("No page block for memory test");
        let addr = usize::from(page);
        let size = PAGE_SIZE << order;
        assert_eq!(addr & (size - 1), 0, "Buddy block is not aligned");
        unsafe {
            (addr as *mut u8).write_bytes(0x51 + index as u8, size);
        }
        blocks[index] = Some(page);
    }
    for (index, &order) in ORDERS.iter().enumerate() {
        let page = blocks[index].unwrap();
        let bytes = unsafe {
            core::slice::from_raw_parts(usize::from(page) as *const u8, PAGE_SIZE << order)
        };
        assert!(
            bytes.iter().all(|&byte| byte == 0x51 + index as u8),
            "Page blocks overlap or lost data"
        );
        for pfn in page.index()..page.index() + (1 << order) {
            assert_eq!(PAGE_MGR.get().occupied(pfn), Some(true));
        }
    }
    for (index, &order) in ORDERS.iter().enumerate().rev() {
        let page = blocks[index].unwrap();
        unsafe {
            PAGE_MGR.get().free(page, order);
        }
        for pfn in page.index()..page.index() + (1 << order) {
            assert_eq!(PAGE_MGR.get().occupied(pfn), Some(false));
        }
    }
    test_page_release();
    test_byte_release();
    test_cross_bitmap_merge();
}

fn test_page_release() {
    // One real allocation backs an isolated bitmap and buddy instance. Its
    // first page stores the bitmap; only the other seven pages are returned.
    let block = PAGE_MGR.get().alloc(3).expect("No release test block");
    let first = block.index();
    {
        let mut manager = PageManager::new();
        let storage = usize::from(block);
        unsafe {
            let bitmap = FrameBitmap::new(first, 8, storage + PageManager::BITMAP_OFFSET);
            manager.add_region(storage, bitmap);
        }
        unsafe {
            assert_eq!(manager.release_pages(first + 2..first + 5), 3);
            assert_eq!(manager.release_pages(first + 2..first + 5), 0);
            assert_eq!(manager.release_pages(first + 3..first + 7), 2);
            assert_eq!(manager.release_pages(first + 1..first + 8), 2);
            assert_eq!(manager.release_pages(first + 1..first + 8), 0);
        }
        assert_eq!(manager.free_pages(), 7);
        assert_eq!(manager.occupied(first), Some(true));
        for pfn in first + 1..first + 8 {
            assert_eq!(manager.occupied(pfn), Some(false));
        }
        manager.counts();

        // Returned order-0 pages remain eligible for normal buddy coalescing.
        let merged = manager.alloc(2).expect("Returned pages did not coalesce");
        assert_eq!(merged.index() & 3, 0);
        assert!((first + 1..first + 8).contains(&merged.index()));
        assert_eq!(manager.free_pages(), 3);
        unsafe {
            assert_eq!(manager.release_pages(merged.index()..merged.index() + 4), 4);
        }

        let mut allocated = [None; 7];
        for index in 0..allocated.len() {
            let page = manager
                .alloc_page()
                .expect("Returned page missing from buddy");
            assert!((first + 1..first + 8).contains(&page.index()));
            assert!(
                !allocated[..index].contains(&Some(page)),
                "Page allocated twice"
            );
            assert_eq!(manager.occupied(page.index()), Some(true));
            allocated[index] = Some(page);
        }
        assert!(manager.alloc_page().is_none());
        assert_eq!(manager.free_pages(), 0);
        manager.counts();
    }
    unsafe {
        PAGE_MGR.get().free(block, 3);
    }
}

fn test_cross_bitmap_merge() {
    let block = PAGE_MGR.get().alloc(4).expect("No cross-bitmap test block");
    let first = block.index();
    {
        let mut manager = PageManager::new();
        for (offset, pages, header) in [(9, 3, 11), (5, 3, 6), (0, 5, 0)] {
            let storage = (first + header) * PAGE_SIZE;
            unsafe {
                let bitmap =
                    FrameBitmap::new(first + offset, pages, storage + PageManager::BITMAP_OFFSET);
                manager.add_region(storage, bitmap);
            }
        }
        assert_eq!(manager.occupied(first + 8), None);
        // Release across the bitmap boundary and across a real RAM hole.
        assert_eq!(unsafe { manager.release_pages(first + 4..first + 6) }, 2);
        assert_eq!(unsafe { manager.release_pages(first + 7..first + 10) }, 2);
        let merged = manager
            .alloc(1)
            .expect("Adjacent bitmap pages did not coalesce");
        assert_eq!(merged.index(), first + 4);
        assert_eq!(manager.occupied(first + 4), Some(true));
        assert_eq!(manager.occupied(first + 5), Some(true));
        assert!(manager.alloc(1).is_none());
        unsafe { manager.free(merged, 1) };
        assert_eq!(manager.occupied(first + 4), Some(false));
        assert_eq!(manager.occupied(first + 5), Some(false));
        assert_eq!(manager.free_pages(), 4);
        manager.counts();
    }
    unsafe { PAGE_MGR.get().free(block, 4) };
}

fn test_byte_release() {
    let block = PAGE_MGR
        .get()
        .alloc(1)
        .expect("No byte-range release test block");
    let start = usize::from(block);
    let range = start + 1..start + PAGE_SIZE + 1;
    unsafe {
        assert_eq!(crate::mm::release_memory(range.clone()), 2);
        assert_eq!(crate::mm::release_memory(range), 0);
        assert_eq!(crate::mm::release_memory(start..start), 0);
    }
    for pfn in block.index()..block.index() + 2 {
        assert_eq!(PAGE_MGR.get().occupied(pfn), Some(false));
    }
    PAGE_MGR.get().counts();
}
