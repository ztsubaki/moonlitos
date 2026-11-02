use crate::mm::{PAGE_MGR, PAGE_SIZE};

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
}
