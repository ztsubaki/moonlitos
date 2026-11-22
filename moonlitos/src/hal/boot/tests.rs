//! Check complete-page RAM coverage against synthetic device trees.

use super::memory::ram_covers;
use crate::mm::PAGE_SIZE;
use alloc::vec::Vec;
use core::ops::Range;
use fdt_raw::Fdt;

fn fixture(regions: &[(usize, usize, bool)]) -> Vec<u8> {
    let mut dt = crate::hal::discovery::tests::Dtb::new();
    dt.begin("");
    dt.property("#address-cells", &2u32.to_be_bytes());
    dt.property("#size-cells", &2u32.to_be_bytes());
    let mut ram = Vec::new();
    for &(start, size, usable) in regions {
        if usable {
            ram.extend_from_slice(&(start as u64).to_be_bytes());
            ram.extend_from_slice(&(size as u64).to_be_bytes());
        }
    }
    dt.begin("memory@0");
    dt.property("device_type", b"memory\0");
    dt.property("reg", &ram);
    dt.end();
    dt.begin("reserved-memory");
    for &(start, size, usable) in regions {
        if !usable {
            dt.begin("region");
            let mut reg = [0; 16];
            reg[..8].copy_from_slice(&(start as u64).to_be_bytes());
            reg[8..].copy_from_slice(&(size as u64).to_be_bytes());
            dt.property("reg", &reg);
            dt.end();
        }
    }
    dt.end();
    dt.end();
    dt.finish()
}

fn coverage(range: Range<usize>, regions: &[(usize, usize, bool)]) -> bool {
    let blob = fixture(regions);
    let fdt = Fdt::from_bytes(&blob).unwrap();
    ram_covers(&range, &fdt)
}

pub(super) fn run_tests() {
    let regions = [(0x2000, 0x1000, true), (0x1000, 0x1000, true)];
    assert!(coverage(0x1000..0x3000, &regions));
    let last_page = usize::MAX & !(PAGE_SIZE - 1);
    assert!(!coverage(
        0x1000..0x5000,
        &[(0x1000, 0x1000, true), (0x3000, 0x2000, true)]
    ));
    assert!(!coverage(1..0x1000, &[(1, 0x3000, true)]));
    assert!(coverage(0x1000..0x3000, &[(1, 0x3000, true)]));
    assert!(!coverage(0x2000..0x1000, &regions));
    assert!(!coverage(
        last_page..usize::MAX,
        &[(last_page, PAGE_SIZE - 1, true)]
    ));
}
