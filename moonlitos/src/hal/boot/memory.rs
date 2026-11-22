//! Build the boot memory layout in the kernel's linker-reserved tail page.

use core::{mem, ops::Range, slice};
use fdt_raw::{Fdt, Node, data::Bytes};
use log::info;

use crate::hal::firmware::{self, EfiTables, INITRD_GUID, LinuxInitrd};
use crate::mm::{MemoryKind, MemoryRegion, PAGE_SIZE};

unsafe extern "C" {
    fn BOOT_MEMORY_START();
    fn DATA_START();
}

/// Initialized entries in the kernel's boot memory page.
pub(crate) struct BootMemoryRegions {
    start: usize,
    count: usize,
}

impl BootMemoryRegions {
    fn push(&mut self, start: usize, size: usize, kind: MemoryKind) {
        start.checked_add(size).expect("Memory range overflow");
        if size == 0 {
            return;
        }
        assert!(self.count < REGION_CAPACITY, "Boot memory page is full");
        // The boot protocol guarantees writable RAM for the kernel image.
        unsafe {
            (self.start as *mut MemoryRegion)
                .add(self.count)
                .write(MemoryRegion { start, size, kind });
        }
        self.count += 1;
    }

    pub(crate) fn regions(&self) -> &[MemoryRegion] {
        // Only entries initialized by push() are exposed.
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

fn is_ram(node: &Node<'_>) -> bool {
    let name = node.name();
    (name == "memory" || name.starts_with("memory@"))
        && node
            .find_property("device_type")
            .is_some_and(|p| p.as_slice() == b"memory\0")
}

// Use the caller's cell widths; node.reg() applies independent defaults.
fn reg_entries<'a>(node: &Node<'a>, ac: usize, sc: usize) -> slice::ChunksExact<'a, u8> {
    let stride = (ac + sc) * 4;
    if let Some(status) = node.find_property("status") {
        if status.as_slice() != b"okay\0" && status.as_slice() != b"ok\0" {
            return [].chunks_exact(stride);
        }
    }
    let Some(reg) = node.find_property("reg") else {
        return [].chunks_exact(stride);
    };
    let bytes = reg.data().as_slice();
    assert_eq!(bytes.len() % stride, 0, "Invalid memory reg");
    bytes.chunks_exact(stride)
}

/// Is the initrd span backed by complete RAM pages? DT ranges may be unordered.
pub(in crate::hal) fn ram_covers(range: &Range<usize>, fdt: &Fdt<'_>) -> bool {
    if range.start >= range.end {
        return range.start == range.end;
    }
    let root = fdt.all_nodes().next().expect("Missing FDT root");
    let ac = cells(&root, "#address-cells", 2);
    let sc = cells(&root, "#size-cells", 1);
    let mut cursor = range.start;
    while cursor < range.end {
        let mut limit = cursor;
        for node in fdt.all_nodes() {
            if node.level() != 1 || !is_ram(&node) {
                continue;
            }
            for entry in reg_entries(&node, ac, sc) {
                let start = read_cells(&entry[..ac * 4]);
                let size = read_cells(&entry[ac * 4..]);
                let end = start.checked_add(size).expect("Memory range overflow");
                let end = end & !(PAGE_SIZE - 1);
                let start = start.checked_next_multiple_of(PAGE_SIZE).unwrap_or(end);
                if start <= cursor && cursor < end {
                    limit = limit.max(end);
                }
            }
        }
        if cursor == limit {
            return false;
        }
        cursor = limit;
    }
    true
}

const REGION_CAPACITY: usize = PAGE_SIZE / mem::size_of::<MemoryRegion>();

/// Build the boot layout directly from firmware, before a heap is available.
pub(super) fn collect(fdt: &Fdt<'_>, efi: Option<&EfiTables>) -> BootMemoryRegions {
    let start = BOOT_MEMORY_START as *const () as usize;
    let end = DATA_START as *const () as usize;
    let mut memory = BootMemoryRegions { start, count: 0 };

    let mut nodes = fdt.all_nodes();
    let root = nodes.next().expect("Missing FDT root");
    assert_eq!(root.name(), "", "Invalid FDT root");
    let root_ac = cells(&root, "#address-cells", 2);
    let root_sc = cells(&root, "#size-cells", 1);
    let mut reserved_cells = None;

    // Root children describe RAM and initrd. Only direct children of
    // /reserved-memory describe reserved ranges.
    for node in nodes {
        let (ac, sc, kind) = match node.level() {
            1 => {
                reserved_cells = None;
                match node.name() {
                    "reserved-memory" => {
                        assert!(
                            node.find_property("ranges").is_none_or(|p| p.is_empty()),
                            "Translated reserved-memory is unsupported"
                        );
                        reserved_cells = Some((
                            cells(&node, "#address-cells", root_ac),
                            cells(&node, "#size-cells", root_sc),
                        ));
                        continue;
                    }
                    "chosen" => {
                        if let Some(image) =
                            firmware::chosen_range(&node).expect("Invalid DT initrd range")
                        {
                            memory.push(image.start, image.len(), MemoryKind::Reserved);
                        }
                        continue;
                    }
                    _ if is_ram(&node) => (root_ac, root_sc, MemoryKind::Ram),
                    _ => continue,
                }
            }
            2 => {
                let Some((ac, sc)) = reserved_cells else {
                    continue;
                };
                (ac, sc, MemoryKind::Reserved)
            }
            _ => continue,
        };
        for entry in reg_entries(&node, ac, sc) {
            let address = read_cells(&entry[..ac * 4]);
            let size = read_cells(&entry[ac * 4..]);
            memory.push(address, size, kind);
        }
    }

    // The DT blob and its header's reservation list are separate from its nodes.
    memory.push(
        fdt.as_slice().as_ptr() as usize,
        fdt.header().totalsize as usize,
        MemoryKind::Reserved,
    );
    for entry in fdt.memory_reservations() {
        let address = usize::try_from(entry.address).expect("Reserved address overflow");
        let size = usize::try_from(entry.size).expect("Reserved size overflow");
        memory.push(address, size, MemoryKind::Reserved);
    }

    // Preserve EFI tables and known initrd payloads for device discovery.
    if let Some(efi) = efi {
        memory.push(efi.system.start, efi.system.len(), MemoryKind::Reserved);
        memory.push(
            efi.configuration.start,
            efi.configuration.len(),
            MemoryKind::Reserved,
        );
        for entry in efi.entries {
            if entry.vendor_guid != INITRD_GUID {
                continue;
            }
            let address = entry.vendor_table as usize;
            let image =
                unsafe { firmware::efi_initrd_range(address) }.expect("Invalid EFI initrd range");
            memory.push(address, mem::size_of::<LinuxInitrd>(), MemoryKind::Reserved);
            if let Some(image) = image {
                memory.push(image.start, image.len(), MemoryKind::Reserved);
            }
        }
    }

    let count = memory.count;
    let regions = unsafe { slice::from_raw_parts_mut(start as *mut MemoryRegion, count) };
    regions.sort_unstable_by_key(|region| region.start);
    let mut previous_end = 0usize;
    for region in regions
        .iter()
        .filter(|region| region.kind == MemoryKind::Ram)
    {
        let end = region.start + region.size;
        assert!(region.start >= previous_end, "Overlapping RAM regions");
        previous_end = end;
        info!("RAM [{:#x}, {:#x})", region.start, end);
    }
    info!("Boot memory page [{start:#x}, {end:#x}): {count}/{REGION_CAPACITY} entries");
    memory
}
