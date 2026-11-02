use crate::mm::{PAGE_SIZE, allocator::KERNEL_ALLOCATOR};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::alloc::{GlobalAlloc, Layout};

pub(super) fn test_heap() {
    test_containers();
    test_allocator();
}

fn test_containers() {
    let object = core::hint::black_box(Box::new(0x100u64));
    let mut values = Vec::new();
    for value in 0..256u64 {
        values.push(value ^ 0x5a5a);
    }
    let shared = Arc::new(values);
    let copy = Arc::clone(&shared);
    drop(shared);
    for (index, &value) in copy.iter().enumerate() {
        assert_eq!(value, index as u64 ^ 0x5a5a);
    }
    assert_eq!(*object, 0x100);
}

fn test_allocator() {
    let layout = Layout::from_size_align(PAGE_SIZE + 17, PAGE_SIZE).unwrap();
    unsafe {
        // Direct GlobalAlloc calls make failure checks deterministic; pair all
        // raw allocations and frees through the same interface.
        let ptr = KERNEL_ALLOCATOR.alloc_zeroed(layout);
        assert!(!ptr.is_null(), "Aligned heap allocation failed");
        assert_eq!(ptr as usize % layout.align(), 0);
        assert!(
            core::slice::from_raw_parts(ptr, layout.size())
                .iter()
                .all(|&byte| byte == 0)
        );
        ptr.write_bytes(0x6d, layout.size());
        let size = 2 * PAGE_SIZE + 31;
        let grown = KERNEL_ALLOCATOR.realloc(ptr, layout, size);
        assert!(!grown.is_null(), "Heap realloc failed");
        assert_eq!(grown as usize % layout.align(), 0);
        assert!(
            core::slice::from_raw_parts(grown, layout.size())
                .iter()
                .all(|&byte| byte == 0x6d)
        );
        let grown_layout = Layout::from_size_align(size, layout.align()).unwrap();
        assert!(
            KERNEL_ALLOCATOR
                .realloc(grown, grown_layout, isize::MAX as usize)
                .is_null()
        );
        assert!(
            core::slice::from_raw_parts(grown, layout.size())
                .iter()
                .all(|&byte| byte == 0x6d)
        );
        KERNEL_ALLOCATOR.dealloc(grown, grown_layout);
        let impossible = Layout::from_size_align(isize::MAX as usize, 1).unwrap();
        assert!(KERNEL_ALLOCATOR.alloc(impossible).is_null());
    }
}
