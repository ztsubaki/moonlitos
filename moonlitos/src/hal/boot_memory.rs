use core::{mem, slice};
use log::info;

use super::dev::{Fdt, FdtNode};
use crate::mm::PAGE_SIZE;

unsafe extern "C" {
    fn DATA_START();
}

pub(crate) struct MemoryRegion {
    pub start: usize,
    pub size: usize,
    pub usable: bool,
}

/// The temporary region table is owned by this descriptor until MM consumes it.
/// Its backing pages are reclaimed only after every borrowed region is unused.
pub(crate) struct BootMemoryRegions {
    start: usize,
    count: usize,
    limit: usize,
}

impl BootMemoryRegions {
    pub(crate) fn table_start(&self) -> usize {
        self.start
    }

    pub(crate) fn table_end(&self) -> usize {
        self.start + self.count * mem::size_of::<MemoryRegion>()
    }

    pub(crate) fn table_limit(&self) -> usize {
        self.limit
    }

    pub(crate) fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn regions(&self) -> &[MemoryRegion] {
        // collect() validates and initializes the whole table before publishing
        // the descriptor. The returned borrow cannot outlive that descriptor.
        unsafe { slice::from_raw_parts(self.start as *const MemoryRegion, self.count) }
    }
}

fn property(fdt: &Fdt, node: &FdtNode, name: &str) -> Option<&'static [u8]> {
    let mut prop = node.get_property();
    while let Some(p) = prop {
        if fdt.property_name(p).and_then(|n| n.to_str().ok()) == Some(name) {
            return Some(p.get_value());
        }
        prop = p.next();
    }
    None
}

fn cells(fdt: &Fdt, node: &FdtNode, name: &str, default: usize) -> usize {
    let count = property(fdt, node, name)
        .map(|v| u32::from_be_bytes(v.try_into().expect("Invalid cell count")) as usize)
        .unwrap_or(default);
    assert!((1..=2).contains(&count), "Unsupported address/size cells");
    count
}

fn read_cells(bytes: &[u8]) -> usize {
    bytes.chunks_exact(4).fold(0usize, |value, cell| {
        let next = u32::from_be_bytes(cell.try_into().unwrap()) as usize;
        value
            .checked_mul(1usize << 32)
            .unwrap()
            .checked_add(next)
            .unwrap()
    })
}

fn visit_reg(
    fdt: &Fdt,
    node: &FdtNode,
    ac: usize,
    sc: usize,
    usable: bool,
    visit: &mut impl FnMut(usize, usize, bool),
) {
    if property(fdt, node, "status").is_some_and(|s| s != b"okay\0" && s != b"ok\0") {
        return;
    }
    if let Some(reg) = property(fdt, node, "reg") {
        let stride = (ac + sc) * 4;
        assert_eq!(reg.len() % stride, 0, "Invalid memory reg");
        for entry in reg.chunks_exact(stride) {
            let start = read_cells(&entry[..ac * 4]);
            let size = read_cells(&entry[ac * 4..]);
            start.checked_add(size).expect("Memory range overflow");
            if size != 0 {
                visit(start, size, usable);
            }
        }
    }
}

/// Visit every source without allocating a temporary region array.
fn visit_regions(fdt: &Fdt, mut visit: impl FnMut(usize, usize, bool)) {
    let root = fdt.get_node().expect("Missing FDT root");
    let ac = cells(fdt, root, "#address-cells", 2);
    let sc = cells(fdt, root, "#size-cells", 1);
    let mut node = root.get_child();
    while let Some(n) = node {
        let name = n.get_name().to_str().unwrap_or("");
        if name == "memory" || name.starts_with("memory@") {
            if property(fdt, n, "device_type") == Some(&b"memory\0"[..]) {
                visit_reg(fdt, n, ac, sc, true, &mut visit);
            }
        } else if name == "reserved-memory" {
            let rac = cells(fdt, n, "#address-cells", ac);
            let rsc = cells(fdt, n, "#size-cells", sc);
            assert!(
                property(fdt, n, "ranges").is_none_or(|v| v.is_empty()),
                "Translated reserved-memory is unsupported"
            );
            let mut child = n.get_child();
            while let Some(c) = child {
                visit_reg(fdt, c, rac, rsc, false, &mut visit);
                child = c.get_next();
            }
        }
        node = n.get_next();
    }
    fdt.address()
        .checked_add(fdt.total_size())
        .expect("FDT range overflow");
    visit(fdt.address(), fdt.total_size(), false);
    let mut entry = fdt.get_mem_reserve_entry();
    while let Some(e) = entry {
        let start = usize::try_from(e.address()).unwrap();
        let size = usize::try_from(e.size()).unwrap();
        start.checked_add(size).expect("Reserved range overflow");
        if size != 0 {
            visit(start, size, false);
        }
        entry = e.next();
    }
}

pub(super) fn collect(fdt: &Fdt) -> BootMemoryRegions {
    let table_start = DATA_START as *const () as usize;
    assert_ne!(table_start, 0, "Null memory region table address");
    assert_eq!(
        table_start % PAGE_SIZE,
        0,
        "Memory region table must start on a page"
    );
    assert_eq!(
        table_start % mem::align_of::<MemoryRegion>(),
        0,
        "Misaligned memory region table"
    );

    // Pass one checks every source before any write after the kernel. A region
    // containing the start supplies the RAM ceiling; the nearest reservation
    // supplies the other ceiling, including reservations outside usable RAM.
    let mut count = 0usize;
    let mut ram_limit = table_start;
    let mut reserved_limit = usize::MAX;
    visit_regions(fdt, |start, size, usable| {
        count = count.checked_add(1).expect("Memory region count overflow");
        let end = start.checked_add(size).expect("Memory range overflow");
        if usable {
            if start <= table_start && table_start < end {
                ram_limit = ram_limit.max(end);
            }
        } else {
            assert!(
                !(start <= table_start && table_start < end),
                "Memory region table pages overlap reserved memory"
            );
            if table_start < start {
                reserved_limit = reserved_limit.min(start);
            }
        }
    });
    let table_bytes = count
        .checked_mul(mem::size_of::<MemoryRegion>())
        .expect("Memory region table size overflow");
    assert!(
        table_bytes <= isize::MAX as usize,
        "Memory region table exceeds slice capacity"
    );
    let table_end = table_start
        .checked_add(table_bytes)
        .expect("Memory region table overflow");
    let table_limit = table_end
        .checked_add(PAGE_SIZE - 1)
        .expect("Page alignment overflow")
        & !(PAGE_SIZE - 1);
    assert!(
        table_limit <= ram_limit,
        "No RAM after kernel for region table"
    );
    assert!(
        table_limit <= reserved_limit,
        "Memory region table pages overlap reserved memory"
    );

    // Pass two writes directly into the preflighted storage. No global slice or
    // extra fixed-capacity region buffer survives the value handoff to MM.
    let mut index = 0usize;
    visit_regions(fdt, |start, size, usable| {
        assert!(
            index < count,
            "Memory region count changed during collection"
        );
        unsafe {
            (table_start as *mut MemoryRegion)
                .add(index)
                .write(MemoryRegion {
                    start,
                    size,
                    usable,
                });
        }
        index += 1;
    });
    assert_eq!(
        index, count,
        "Memory region count changed during collection"
    );
    let regions = unsafe { slice::from_raw_parts_mut(table_start as *mut MemoryRegion, count) };
    regions.sort_unstable_by_key(|region| region.start);
    let mut previous_end = 0usize;
    for region in regions.iter().filter(|region| region.usable) {
        let end = region.start + region.size;
        assert!(region.start >= previous_end, "Overlapping RAM regions");
        previous_end = end;
        info!("RAM [{:#x}, {:#x})", region.start, end);
    }
    info!(
        "Boot memory regions: table [{:#x}, {:#x}), {} entries, {} pages",
        table_start,
        table_end,
        count,
        (table_limit - table_start) / PAGE_SIZE
    );
    BootMemoryRegions {
        start: table_start,
        count,
        limit: table_limit,
    }
}
