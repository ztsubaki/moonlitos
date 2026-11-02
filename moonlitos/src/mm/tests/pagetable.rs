//! Software checks use inactive four-level tables while the kernel root remains active.

use crate::mm::pagetable::{
    FlushRequest, KernelPageTable, LEVELS, MapFlags, Mapping, PagingError, PhysAddr, VirtAddr,
};
use crate::mm::{PAGE_MGR, PAGE_SIZE, PageNumber};

const RW: MapFlags = MapFlags(MapFlags::READ.0 | MapFlags::WRITE.0);

fn mapping(page: PageNumber, offset: usize, flags: MapFlags) -> Mapping {
    Mapping {
        phys: PhysAddr::new(usize::from(page) + offset),
        flags,
        page_size: PAGE_SIZE,
    }
}

pub(super) fn test_pagetable() {
    let data: [PageNumber; 2] = core::array::from_fn(|index| {
        let page = PAGE_MGR
            .get()
            .alloc_page()
            .expect("No data page for page-table test");
        unsafe {
            (usize::from(page) as *mut usize).write_volatile(0x1234 + index);
        }
        page
    });
    let private = VirtAddr::new(0x2000);
    let neighbor = VirtAddr::new(0x3000);
    let distant = VirtAddr::new((3usize << 39) + 0x1000);
    let mut table = KernelPageTable::new().unwrap();
    let root = table.root_pa();
    let empty = table.walk(private).unwrap();
    assert_eq!(LEVELS, 4);
    assert_eq!(empty.as_slice().len(), LEVELS);
    assert_eq!(empty.frames[0], Some(root));
    assert!(empty.as_slice()[1..].iter().all(Option::is_none));
    assert_eq!(table.take_flush(), FlushRequest::None);
    assert_eq!(table.query(private), Err(PagingError::NotMapped));
    assert_eq!(
        table.protect(private, MapFlags::READ),
        Err(PagingError::NotMapped)
    );
    assert_eq!(table.unmap(private), Err(PagingError::NotMapped));

    table.map(private, data[1].into(), RW).unwrap();
    assert_eq!(table.take_flush(), FlushRequest::Page(private));
    let path = table.walk(private).unwrap();
    assert!(path.as_slice().iter().all(Option::is_some));
    for frame in path.as_slice().iter().flatten() {
        assert_eq!(
            PAGE_MGR.get().occupied(frame.as_usize() / PAGE_SIZE),
            Some(true)
        );
    }
    assert_eq!(
        table.query(VirtAddr::new(private.as_usize() + 17)),
        Ok(mapping(data[1], 17, RW))
    );
    assert_eq!(
        table.map(private, data[0].into(), RW),
        Err(PagingError::AlreadyMapped)
    );
    assert_eq!(
        table.map(VirtAddr::new(private.as_usize() + 1), data[0].into(), RW),
        Err(PagingError::Unaligned)
    );
    assert_eq!(
        table.map(neighbor, PhysAddr::new(usize::from(data[0]) + 1), RW),
        Err(PagingError::Unaligned)
    );
    assert_eq!(table.walk(private).unwrap(), path);
    assert_eq!(table.query(private), Ok(mapping(data[1], 0, RW)));
    assert_eq!(table.take_flush(), FlushRequest::None);

    table.map(neighbor, data[0].into(), RW).unwrap();
    assert_eq!(table.walk(neighbor).unwrap(), path);
    assert_eq!(table.take_flush(), FlushRequest::Page(neighbor));
    table.protect(private, MapFlags::READ).unwrap();
    assert_eq!(
        table.query(private),
        Ok(mapping(data[1], 0, MapFlags::READ))
    );
    assert_eq!(table.take_flush(), FlushRequest::Page(private));
    assert_eq!(
        table.unmap(private),
        Ok(mapping(data[1], 0, MapFlags::READ))
    );
    assert_eq!(table.query(private), Err(PagingError::NotMapped));
    assert_eq!(table.query(neighbor), Ok(mapping(data[0], 0, RW)));
    assert_eq!(
        table.walk(private).unwrap(),
        path,
        "Live neighbor lost its paging frames"
    );
    assert_eq!(
        table.take_flush(),
        FlushRequest::None,
        "unmap must invalidate synchronously"
    );
    assert_eq!(table.unmap(neighbor), Ok(mapping(data[0], 0, RW)));
    assert_eq!(table.walk(private).unwrap(), empty);
    for frame in path.as_slice()[1..].iter().flatten() {
        assert_eq!(
            PAGE_MGR.get().occupied(frame.as_usize() / PAGE_SIZE),
            Some(false)
        );
    }
    assert_eq!(
        PAGE_MGR.get().occupied(root.as_usize() / PAGE_SIZE),
        Some(true)
    );
    assert_eq!(table.take_flush(), FlushRequest::None);

    table.map(private, data[1].into(), RW).unwrap();
    table.map(distant, data[0].into(), RW).unwrap();
    let private_path = table.walk(private).unwrap();
    let distant_path = table.walk(distant).unwrap();
    assert_eq!(private_path.frames[0], distant_path.frames[0]);
    for depth in 1..LEVELS {
        assert_ne!(private_path.frames[depth], distant_path.frames[depth]);
    }
    assert_eq!(
        table.query(VirtAddr::new(distant.as_usize() + 31)),
        Ok(mapping(data[0], 31, RW))
    );
    assert_eq!(table.take_flush(), FlushRequest::All);
    table.zero();
    assert_eq!(table.query(private), Err(PagingError::NotMapped));
    assert_eq!(table.query(distant), Err(PagingError::NotMapped));
    assert_eq!(table.walk(private).unwrap(), empty);
    assert_eq!(table.walk(distant).unwrap(), empty);
    assert_eq!(table.take_flush(), FlushRequest::All);
    for path in [private_path, distant_path] {
        for frame in path.as_slice()[1..].iter().flatten() {
            assert_eq!(
                PAGE_MGR.get().occupied(frame.as_usize() / PAGE_SIZE),
                Some(false)
            );
        }
    }
    assert_eq!(
        PAGE_MGR.get().occupied(root.as_usize() / PAGE_SIZE),
        Some(true)
    );

    table.map(distant, data[0].into(), RW).unwrap();
    let dropped_path = table.walk(distant).unwrap();
    assert!(dropped_path.as_slice().iter().all(Option::is_some));
    drop(table);
    for frame in dropped_path.as_slice().iter().flatten() {
        assert_eq!(
            PAGE_MGR.get().occupied(frame.as_usize() / PAGE_SIZE),
            Some(false)
        );
    }
    for (index, page) in data.into_iter().enumerate() {
        assert_eq!(
            PAGE_MGR.get().occupied(page.index()),
            Some(true),
            "Page table freed mapped data"
        );
        assert_eq!(
            unsafe { (usize::from(page) as *const usize).read_volatile() },
            0x1234 + index
        );
        unsafe {
            PAGE_MGR.get().free_page(page);
        }
    }
}
