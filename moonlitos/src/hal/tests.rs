//! Firmware discovery boundaries using readable tables and image storage.
//! Unknown EFI payloads deliberately use unreadable addresses; rejected numeric
//! ranges must never reach a payload or image dereference.

use super::*;
use crate::hal::{
    device::DeviceState,
    firmware::{FDT_GUID, INITRD_GUID, LinuxInitrd},
};
use alloc::{boxed::Box, vec::Vec};
use core::{
    ffi::c_void,
    mem::{align_of, size_of},
    ptr,
};
use fdt_raw::Fdt;
use uefi_raw::{
    Guid, guid,
    table::{configuration::ConfigurationTable, system::SystemTable},
};

fn entry(guid: Guid, address: usize) -> ConfigurationTable {
    ConfigurationTable {
        vendor_guid: guid,
        vendor_table: address as *mut c_void,
    }
}

fn system(entries: &mut [ConfigurationTable]) -> SystemTable {
    let mut system = SystemTable::default();
    // Native QEMU leaves unused size/revision fields unset.
    system.header.size = 0;
    system.number_of_configuration_table_entries = entries.len();
    system.configuration_table = entries.as_mut_ptr();
    system
}

fn tables(blob: &[u8], efi: Option<&SystemTable>) -> FirmwareTables {
    FirmwareTables {
        fdt: blob.as_ptr() as usize,
        efi: efi.map(|table| table as *const _ as usize),
    }
}

fn rejected(blob: &[u8], efi: Option<&SystemTable>, expected: DiscoveryError) {
    assert_eq!(discover(tables(blob, efi)).err(), Some(expected));
}

pub(in crate::hal) struct Dtb {
    structure: Vec<u8>,
    strings: Vec<u8>,
}

impl Dtb {
    pub(in crate::hal) fn new() -> Self {
        Self {
            structure: Vec::new(),
            strings: Vec::new(),
        }
    }
    fn word(&mut self, value: u32) {
        self.structure.extend_from_slice(&value.to_be_bytes());
    }
    pub(in crate::hal) fn begin(&mut self, name: &str) {
        self.word(1);
        self.structure.extend_from_slice(name.as_bytes());
        self.structure.push(0);
        while self.structure.len() % 4 != 0 {
            self.structure.push(0);
        }
    }
    pub(in crate::hal) fn end(&mut self) {
        self.word(2);
    }
    pub(in crate::hal) fn property(&mut self, name: &str, bytes: &[u8]) {
        self.word(3);
        self.word(bytes.len() as u32);
        self.word(self.strings.len() as u32);
        self.strings.extend_from_slice(name.as_bytes());
        self.strings.push(0);
        self.structure.extend_from_slice(bytes);
        while self.structure.len() % 4 != 0 {
            self.structure.push(0);
        }
    }
    pub(in crate::hal) fn finish(mut self) -> Vec<u8> {
        self.word(9);
        let strings_offset = 56 + self.structure.len();
        let size = strings_offset + self.strings.len();
        let header = [
            0xd00dfeed,
            size as u32,
            56,
            strings_offset as u32,
            40,
            17,
            16,
            0,
            self.strings.len() as u32,
            self.structure.len() as u32,
        ];
        let mut bytes = Vec::with_capacity(size);
        for word in header {
            bytes.extend_from_slice(&word.to_be_bytes());
        }
        bytes.extend_from_slice(&[0; 16]);
        bytes.extend_from_slice(&self.structure);
        bytes.extend_from_slice(&self.strings);
        bytes
    }
}

fn chosen_fixture(properties: &[(&str, &[u8])]) -> Vec<u8> {
    let mut dt = Dtb::new();
    dt.begin("");
    dt.property("#address-cells", &2u32.to_be_bytes());
    dt.property("#size-cells", &2u32.to_be_bytes());
    dt.begin("memory@0");
    dt.property("device_type", b"memory\0");
    // A synthetic RAM geometry covering actual fixture allocations. This does
    // not claim that numeric range membership makes arbitrary addresses safe.
    let mut reg = [0; 16];
    reg[8..].copy_from_slice(&((usize::MAX & !(crate::mm::PAGE_SIZE - 1)) as u64).to_be_bytes());
    dt.property("reg", &reg);
    dt.end();
    dt.begin("chosen");
    for (name, bytes) in properties {
        dt.property(name, bytes);
    }
    dt.end();
    dt.end();
    dt.finish()
}

fn image_fixture(range: Range<usize>) -> Vec<u8> {
    chosen_fixture(&[
        ("linux,initrd-start", &(range.start as u64).to_be_bytes()),
        ("linux,initrd-end", &(range.end as u64).to_be_bytes()),
    ])
}

fn image_range(bytes: &[u8]) -> Range<usize> {
    bytes.as_ptr() as usize..bytes.as_ptr() as usize + bytes.len()
}

fn assert_single_archive(devices: DeviceTable, expected: &[u8], efi: Option<usize>) {
    let mut archives = devices.iter().filter(|device| device.address() != 0);
    let device = archives.next().expect("Missing archive descriptor");
    assert!(archives.next().is_none(), "Duplicate archive descriptor");
    assert_eq!(device.address(), expected.as_ptr() as usize);
    match (device.source(), efi) {
        (DeviceSource::EfiConfiguration { guid, table }, Some(expected)) => {
            assert_eq!(*guid, INITRD_GUID);
            assert_eq!(*table, expected);
        }
        (DeviceSource::DeviceTree(node), None) => {
            assert_eq!(node.path().as_str(), "/chosen");
        }
        _ => panic!("Archive lost its real firmware provenance"),
    }
}

fn discovery_tests() {
    let archive = Vec::from(&b"actual initramfs bytes"[..]);
    let blob = image_fixture(image_range(&archive));
    assert_single_archive(discover(tables(&blob, None)).unwrap(), &archive, None);

    let payload = LinuxInitrd {
        base: archive.as_ptr() as u64,
        size: archive.len() as u64,
    };
    let payload_address = &payload as *const _ as usize;
    let mut entries = [
        entry(guid!("01234567-89ab-cdef-0123-456789abcdef"), usize::MAX),
        entry(INITRD_GUID, payload_address),
        entry(FDT_GUID, blob.as_ptr() as usize),
    ];
    assert_single_archive(
        discover(tables(&blob, Some(&system(&mut entries)))).unwrap(),
        &archive,
        Some(payload_address),
    );

    // EFI also supplies the image when DT has no initrd properties.
    let blob = chosen_fixture(&[]);
    entries[2].vendor_table = blob.as_ptr() as *mut c_void;
    assert_single_archive(
        discover(tables(&blob, Some(&system(&mut entries)))).unwrap(),
        &archive,
        Some(payload_address),
    );

    // A chosen node or initrd GUID alone must not bind the archive driver.
    let empty = LinuxInitrd { base: 0, size: 0 };
    let mut entries = [
        entry(FDT_GUID, blob.as_ptr() as usize),
        entry(INITRD_GUID, &empty as *const _ as usize),
    ];
    for efi in [None, Some(system(&mut entries))] {
        let mut devices = discover(tables(&blob, efi.as_ref())).unwrap();
        for device in devices.iter_mut() {
            assert_eq!(device.address(), 0);
            drivers::initialize(device).unwrap();
            assert_eq!(device.state(), DeviceState::Unbound);
        }
    }
}

fn efi_error_tests() {
    let blob = chosen_fixture(&[]);
    for (base, size, expected) in [
        (0x4000, 0, Error::InvalidInitrd),
        (0, 1, Error::InvalidInitrd),
        (u64::MAX - 7, 16, Error::Overflow),
        (0x4000, isize::MAX as u64 + 1, Error::InvalidInitrd),
    ] {
        let payload = LinuxInitrd { base, size };
        let mut entries = [
            entry(FDT_GUID, blob.as_ptr() as usize),
            entry(INITRD_GUID, &payload as *const _ as usize),
        ];
        rejected(&blob, Some(&system(&mut entries)), expected.into());
    }

    let payload = LinuxInitrd { base: 0, size: 0 };
    let address = &payload as *const _ as usize;
    let mut entries = [
        entry(FDT_GUID, blob.as_ptr() as usize),
        entry(INITRD_GUID, address),
    ];
    let mut table = system(&mut entries);
    for bad in [0, address + 1] {
        entries[1].vendor_table = bad as *mut c_void;
        rejected(&blob, Some(&table), Error::InvalidPointer.into());
    }
    entries[1].vendor_table = address as *mut c_void;

    let mut duplicate = [
        entry(FDT_GUID, blob.as_ptr() as usize),
        entry(FDT_GUID, blob.as_ptr() as usize),
    ];
    rejected(
        &blob,
        Some(&system(&mut duplicate)),
        Error::DuplicateFdt.into(),
    );
    let mut duplicate = [
        entry(FDT_GUID, blob.as_ptr() as usize),
        entry(INITRD_GUID, address),
        entry(INITRD_GUID, address),
    ];
    rejected(
        &blob,
        Some(&system(&mut duplicate)),
        Error::DuplicateInitrd.into(),
    );
    rejected(
        &blob,
        Some(&SystemTable::default()),
        Error::MissingFdt.into(),
    );

    entries[0].vendor_table = ptr::null_mut();
    rejected(&blob, Some(&table), Error::InvalidPointer.into());
    let other = chosen_fixture(&[]);
    entries[0].vendor_table = other.as_ptr() as *mut c_void;
    rejected(&blob, Some(&table), DiscoveryError::FdtAddressMismatch);
    entries[0].vendor_table = blob.as_ptr() as *mut c_void;
    table.header.signature = 0;
    rejected(&blob, Some(&table), Error::BadSignature.into());
    table.header.signature = SystemTable::SIGNATURE;
    table.configuration_table = 1 as *mut ConfigurationTable;
    rejected(&blob, Some(&table), Error::InvalidPointer.into());
    table.number_of_configuration_table_entries = usize::MAX;
    rejected(&blob, Some(&table), Error::Overflow.into());
    table.configuration_table = entries.as_mut_ptr();
    table.number_of_configuration_table_entries =
        isize::MAX as usize / size_of::<ConfigurationTable>() + 1;
    rejected(&blob, Some(&table), Error::InvalidPointer.into());
    table.number_of_configuration_table_entries = 1;
    table.configuration_table =
        (usize::MAX & !(align_of::<ConfigurationTable>() - 1)) as *mut ConfigurationTable;
    rejected(&blob, Some(&table), Error::Overflow.into());
    assert_eq!(
        discover(FirmwareTables {
            fdt: blob.as_ptr() as usize,
            efi: Some(1),
        })
        .err(),
        Some(Error::InvalidPointer.into()),
    );
}

fn dt_error_tests() {
    let start = 0x4000u32.to_be_bytes();
    let end = 0x6000u64.to_be_bytes();
    let properties = [
        ("linux,initrd-start", &start[..]),
        ("linux,initrd-end", &end[..]),
    ];
    let mixed = chosen_fixture(&properties);
    let fdt = Fdt::from_bytes(&mixed).unwrap();
    assert_eq!(
        firmware::dt_initrd(&fdt).unwrap().unwrap().0,
        0x4000..0x6000
    );
    for (properties, expected) in [
        (&properties[..1], Error::MissingInitrdProperty),
        (
            &[properties[0], properties[0], properties[1]][..],
            Error::DuplicateProperty,
        ),
        (
            &[("linux,initrd-start", &[0; 3][..]), properties[1]][..],
            Error::InvalidAddress,
        ),
        (
            &[
                ("linux,initrd-start", &end[..]),
                ("linux,initrd-end", &start[..]),
            ][..],
            Error::InvalidInitrd,
        ),
        (
            &[("linux,initrd-start", &[0; 8][..]), properties[1]][..],
            Error::InvalidInitrd,
        ),
        (
            &[properties[0], ("linux,initrd-end", &start[..])][..],
            Error::InvalidInitrd,
        ),
    ] {
        rejected(&chosen_fixture(properties), None, expected.into());
    }

    let mut duplicate = Dtb::new();
    duplicate.begin("");
    for _ in 0..2 {
        duplicate.begin("chosen");
        duplicate.end();
    }
    duplicate.end();
    rejected(&duplicate.finish(), None, Error::DuplicateChosen.into());
    assert_eq!(
        discover(FirmwareTables { fdt: 0, efi: None }).err(),
        Some(Error::InvalidPointer.into()),
    );
    let mut malformed = chosen_fixture(&[]);
    malformed[0] = 0;
    rejected(&malformed, None, Error::InvalidFdt.into());

    let mut nested = Dtb::new();
    nested.begin("");
    nested.begin("soc");
    nested.begin("chosen");
    nested.property("linux,initrd-start", &start);
    nested.property("linux,initrd-end", &end);
    nested.end();
    nested.end();
    nested.end();
    let blob = nested.finish();
    assert!(
        discover(tables(&blob, None))
            .unwrap()
            .iter()
            .all(|device| device.address() == 0)
    );
}

fn source_and_overlap_tests() {
    let archive = Vec::from(&b"first valid archive"[..]);
    let other = Vec::from(&b"other valid archive"[..]);
    let blob = image_fixture(image_range(&archive));
    let payload = LinuxInitrd {
        base: other.as_ptr() as u64,
        size: other.len() as u64,
    };
    let mut entries = [
        entry(FDT_GUID, blob.as_ptr() as usize),
        entry(INITRD_GUID, &payload as *const _ as usize),
    ];
    rejected(
        &blob,
        Some(&system(&mut entries)),
        Error::ConflictingInitrd.into(),
    );
    let empty = LinuxInitrd { base: 0, size: 0 };
    entries[1].vendor_table = &empty as *const _ as *mut c_void;
    assert_single_archive(
        discover(tables(&blob, Some(&system(&mut entries)))).unwrap(),
        &archive,
        None,
    );

    let blob = chosen_fixture(&[]);
    unsafe extern "C" {
        fn BASE_ADDRESS();
    }
    for (base, expected) in [
        (blob.as_ptr() as usize, DiscoveryError::InitrdOverlapsFdt),
        (
            BASE_ADDRESS as *const () as usize,
            DiscoveryError::InitrdOverlapsKernel,
        ),
        (usize::MAX - 1, DiscoveryError::InitrdOutsideRam),
    ] {
        let payload = LinuxInitrd {
            base: base as u64,
            size: 1,
        };
        let mut entries = [
            entry(FDT_GUID, blob.as_ptr() as usize),
            entry(INITRD_GUID, &payload as *const _ as usize),
        ];
        rejected(&blob, Some(&system(&mut entries)), expected);
    }
    // All three metadata targets live on the heap, so each case specifically
    // reaches firmware-overlap rejection rather than kernel-stack overlap.
    let mut payload = Box::new(LinuxInitrd { base: 0, size: 1 });
    let mut entries = Vec::from([
        entry(FDT_GUID, blob.as_ptr() as usize),
        entry(INITRD_GUID, payload.as_ref() as *const _ as usize),
    ]);
    let table = Box::new(system(&mut entries));
    for base in [
        table.as_ref() as *const _ as usize,
        entries.as_ptr() as usize,
        payload.as_ref() as *const _ as usize,
    ] {
        payload.base = base as u64;
        rejected(&blob, Some(&table), DiscoveryError::InitrdOverlapsFirmware);
    }
}

pub(super) fn run_tests() {
    discovery_tests();
    efi_error_tests();
    dt_error_tests();
    source_and_overlap_tests();
}
