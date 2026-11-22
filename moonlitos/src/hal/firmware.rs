//! Allocation-free firmware parsing shared by early boot and late discovery.
//! Numeric span checks reject malformed pointers; firmware must still guarantee
//! readable immutable storage. Unknown EFI payloads are never read here.

use core::{
    mem::{align_of, size_of},
    ops::Range,
    ptr, slice,
};
use fdt_raw::{Fdt, Header, Node};
use uefi_raw::{
    Guid, guid,
    table::{configuration::ConfigurationTable, system::SystemTable},
};

pub(super) const FDT_GUID: Guid = guid!("b1b621d5-f19c-41a5-830b-d9152c69aae0");
pub(super) const INITRD_GUID: Guid = guid!("5568e427-68fc-4f3d-ac74-ca555231cc68");

/// Linux's configuration-table payload, not an EFI system-table layout.
#[repr(C)]
pub(super) struct LinuxInitrd {
    pub base: u64,
    pub size: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    InvalidPointer,
    Overflow,
    BadSignature,
    InvalidFdt,
    MissingFdt,
    DuplicateFdt,
    DuplicateInitrd,
    InvalidInitrd,
    InvalidAddress,
    MissingInitrdProperty,
    DuplicateChosen,
    DuplicateProperty,
    ConflictingInitrd,
}

pub(super) type Result<T, E = Error> = core::result::Result<T, E>;

pub(super) fn checked_span(address: usize, bytes: usize, alignment: usize) -> Result<()> {
    if address == 0 || address % alignment != 0 || bytes > isize::MAX as usize {
        return Err(Error::InvalidPointer);
    }
    address.checked_add(bytes).ok_or(Error::Overflow)?;
    Ok(())
}

pub(super) fn image_range(base: u64, size: u64) -> Result<Option<Range<usize>>> {
    if base == 0 && size == 0 {
        return Ok(None);
    }
    let start = usize::try_from(base).map_err(|_| Error::Overflow)?;
    let size = usize::try_from(size).map_err(|_| Error::Overflow)?;
    if start == 0 || size == 0 || size > isize::MAX as usize {
        return Err(Error::InvalidInitrd);
    }
    let end = start.checked_add(size).ok_or(Error::Overflow)?;
    Ok(Some(start..end))
}

pub(super) struct EfiTables {
    pub system: Range<usize>,
    pub configuration: Range<usize>,
    pub entries: &'static [ConfigurationTable],
}

/// # Safety
/// Firmware must supply readable system/configuration table storage. Numeric
/// span checks cannot prove physical readability. No payload is dereferenced.
/// QEMU's unused header size/revision/CRC fields are intentionally not consumed.
pub(super) unsafe fn efi_tables(address: usize) -> Result<EfiTables> {
    checked_span(address, size_of::<SystemTable>(), align_of::<SystemTable>())?;
    let system = address as *const SystemTable;
    let signature = unsafe { ptr::addr_of!((*system).header.signature).read() };
    if signature != SystemTable::SIGNATURE {
        return Err(Error::BadSignature);
    }
    let count = unsafe { ptr::addr_of!((*system).number_of_configuration_table_entries).read() };
    let tables = unsafe { ptr::addr_of!((*system).configuration_table).read() };
    let bytes = count
        .checked_mul(size_of::<ConfigurationTable>())
        .ok_or(Error::Overflow)?;
    let (entries, configuration) = if count == 0 {
        (&[][..], 0..0)
    } else {
        checked_span(tables as usize, bytes, align_of::<ConfigurationTable>())?;
        (
            unsafe { slice::from_raw_parts(tables, count) },
            tables as usize..tables as usize + bytes,
        )
    };
    Ok(EfiTables {
        system: address..address + size_of::<SystemTable>(),
        configuration,
        entries,
    })
}

pub(super) fn efi_fdt_address(entries: &[ConfigurationTable]) -> Result<usize> {
    let mut found = None;
    for entry in entries.iter().filter(|entry| entry.vendor_guid == FDT_GUID) {
        if found.is_some() {
            return Err(Error::DuplicateFdt);
        }
        let address = entry.vendor_table as usize;
        checked_span(address, size_of::<Header>(), align_of::<u32>())?;
        found = Some(address);
    }
    found.ok_or(Error::MissingFdt)
}

/// # Safety
/// The recognized configuration-table payload must remain readable during use.
pub(super) unsafe fn efi_initrd_range(address: usize) -> Result<Option<Range<usize>>> {
    checked_span(address, size_of::<LinuxInitrd>(), align_of::<LinuxInitrd>())?;
    let payload = address as *const LinuxInitrd;
    let base = unsafe { ptr::addr_of!((*payload).base).read() };
    let size = unsafe { ptr::addr_of!((*payload).size).read() };
    image_range(base, size)
}

/// # Safety
/// Firmware guarantees readable immutable DT bytes at the supplied address.
pub(super) unsafe fn read_fdt(address: usize) -> Result<Fdt<'static>> {
    checked_span(address, size_of::<Header>(), align_of::<u32>())?;
    let header = unsafe { Header::from_ptr(address as *mut u8) }.map_err(|_| Error::InvalidFdt)?;
    let bytes = header.totalsize as usize;
    if bytes < size_of::<Header>() {
        return Err(Error::InvalidFdt);
    }
    checked_span(address, bytes, align_of::<u32>())?;
    let blob = unsafe { slice::from_raw_parts(address as *const u8, bytes) };
    Fdt::from_bytes(blob).map_err(|_| Error::InvalidFdt)
}

pub(super) fn decode_address(bytes: &[u8]) -> Result<usize> {
    let address = match bytes.len() {
        4 => u64::from(u32::from_be_bytes(bytes.try_into().unwrap())),
        8 => u64::from_be_bytes(bytes.try_into().unwrap()),
        _ => return Err(Error::InvalidAddress),
    };
    usize::try_from(address).map_err(|_| Error::Overflow)
}

pub(super) fn chosen_range(node: &Node<'_>) -> Result<Option<Range<usize>>> {
    let mut start = None;
    let mut end = None;
    for property in node.properties() {
        let slot = match property.name() {
            "linux,initrd-start" => &mut start,
            "linux,initrd-end" => &mut end,
            _ => continue,
        };
        if slot.is_some() {
            return Err(Error::DuplicateProperty);
        }
        *slot = Some(decode_address(property.as_slice())?);
    }
    match (start, end) {
        (None, None) => Ok(None),
        (Some(start), Some(end)) if end >= start => image_range(start as u64, (end - start) as u64),
        (Some(_), Some(_)) => Err(Error::InvalidInitrd),
        _ => Err(Error::MissingInitrdProperty),
    }
}

// fdt-raw's path lookup does not check depth; match the root child explicitly.
pub(super) fn dt_initrd<'a>(fdt: &Fdt<'a>) -> Result<Option<(Range<usize>, Node<'a>)>> {
    let mut nodes = fdt
        .all_nodes()
        .filter(|node| node.level() == 1 && node.name() == "chosen");
    let node = nodes.next();
    if nodes.next().is_some() {
        return Err(Error::DuplicateChosen);
    }
    let Some(node) = node else { return Ok(None) };
    Ok(chosen_range(&node)?.map(|range| (range, node)))
}
