use core::{mem, slice};
use fdt_raw::{Fdt, Node, data::Bytes};
use log::info;

use super::PAGE_SIZE;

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

fn cells(node: &Node<'_>, name: &str, default: usize) -> usize {
    let count = node
        .find_property(name)
        .map(|p| {
            assert_eq!(p.len(), 4, "Invalid cell count");
            p.as_u32().expect("Invalid cell count") as usize
        })
        .unwrap_or(default);
    assert!((1..=2).contains(&count), "Unsupported address/size cells");
    count
}

fn read_cells(bytes: &[u8]) -> usize {
    let mut reader = Bytes::new(bytes).reader();
    let value = match bytes.len() {
        4 => u64::from(reader.read_u32().unwrap()),
        8 => reader.read_u64().unwrap(),
        _ => unreachable!("Unsupported address/size cells"),
    };
    usize::try_from(value).expect("Memory cell overflow")
}

// Keep strict tuple length checks and the existing reserved-memory cell
// fallback; the library's node.reg() uses independent spec defaults.
fn visit_reg(
    node: &Node<'_>,
    ac: usize,
    sc: usize,
    usable: bool,
    visit: &mut impl FnMut(usize, usize, bool),
) {
    if node
        .find_property("status")
        .is_some_and(|p| p.as_slice() != b"okay\0" && p.as_slice() != b"ok\0")
    {
        return;
    }
    if let Some(reg) = node.find_property("reg").map(|p| p.data()) {
        let stride = (ac + sc) * 4;
        assert_eq!(reg.len() % stride, 0, "Invalid memory reg");
        for entry in reg.as_slice().chunks_exact(stride) {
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
fn visit_regions(fdt: &Fdt<'_>, mut visit: impl FnMut(usize, usize, bool)) {
    let mut nodes = fdt.all_nodes();
    let root = nodes.next().expect("Missing FDT root");
    assert_eq!(root.name(), "", "Invalid FDT root");
    let ac = cells(&root, "#address-cells", 2);
    let sc = cells(&root, "#size-cells", 1);
    let mut reserved_cells = None;
    for node in nodes {
        match node.level() {
            1 => {
                reserved_cells = None;
                let name = node.name();
                if name == "memory" || name.starts_with("memory@") {
                    if node
                        .find_property("device_type")
                        .is_some_and(|p| p.as_slice() == b"memory\0")
                    {
                        visit_reg(&node, ac, sc, true, &mut visit);
                    }
                } else if name == "reserved-memory" {
                    let rac = cells(&node, "#address-cells", ac);
                    let rsc = cells(&node, "#size-cells", sc);
                    assert!(
                        node.find_property("ranges").is_none_or(|p| p.is_empty()),
                        "Translated reserved-memory is unsupported"
                    );
                    reserved_cells = Some((rac, rsc));
                }
            }
            2 => {
                if let Some((rac, rsc)) = reserved_cells {
                    visit_reg(&node, rac, rsc, false, &mut visit);
                }
            }
            _ => {}
        }
    }
    let address = fdt.as_slice().as_ptr() as usize;
    address
        .checked_add(fdt.header().totalsize as usize)
        .expect("FDT range overflow");
    visit(address, fdt.header().totalsize as usize, false);
    for entry in fdt.memory_reservations() {
        let start = usize::try_from(entry.address).expect("Reserved address overflow");
        let size = usize::try_from(entry.size).expect("Reserved size overflow");
        start.checked_add(size).expect("Reserved range overflow");
        if size != 0 {
            visit(start, size, false);
        }
    }
}

pub(super) fn collect(fdt: &Fdt<'_>) -> BootMemoryRegions {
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
