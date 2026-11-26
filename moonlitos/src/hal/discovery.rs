//! Post-MM discovery rereads the original, early-reserved firmware tables.
//! It validates image ranges before assigning one real firmware descriptor the
//! data address; unknown EFI payloads remain opaque metadata.

use alloc::vec::Vec;
use core::{mem::size_of, ops::Range};
use log::{info, warn};

use super::{
    boot::FirmwareTables,
    device::{DEVICES, Device, DeviceSource, DeviceTable},
    drivers,
    firmware::{self, Error, INITRD_GUID, LinuxInitrd, Result},
};

#[path = "tests.rs"]
pub(super) mod tests;

pub(super) fn run_tests() {
    tests::run_tests();
}

#[derive(Debug, PartialEq, Eq)]
enum DiscoveryError {
    Firmware(Error),
    FdtAddressMismatch,
    InitrdOverlapsKernel,
    InitrdOverlapsFdt,
    InitrdOverlapsFirmware,
    InitrdOutsideRam,
}

impl From<Error> for DiscoveryError {
    fn from(error: Error) -> Self {
        Self::Firmware(error)
    }
}

fn overlaps(left: &Range<usize>, right: &Range<usize>) -> bool {
    !left.is_empty() && !right.is_empty() && left.start < right.end && right.start < left.end
}

/// Parse firmware descriptions, then initialize each device by its first
/// matching static driver. Probes publish any filesystem directly to VFS;
/// the HAL retains only device metadata and binding state.
///
/// Firmware's ABI guarantees readability and immutability of the bytes protected
/// before MM. The repeated numeric checks below catch malformed ranges, but do
/// not establish physical readability or make arbitrary pointers safe to read.
pub(crate) fn init(tables: FirmwareTables) {
    let mut devices = discover(tables).expect("Invalid post-MM firmware discovery");
    for device in devices.iter_mut() {
        if let Err(error) = drivers::initialize(device) {
            warn!("Device {} remains uninitialized: {}", device.name(), error);
        }
    }
    let initialized = devices
        .iter()
        .filter(|device| matches!(device.state(), super::device::DeviceState::Inited(_)))
        .count();
    info!(
        "Device discovery complete: {} descriptors, {} initialized",
        devices.devices.len(),
        initialized
    );
    DEVICES.init(devices);
}

fn discover(tables: FirmwareTables) -> Result<DeviceTable, DiscoveryError> {
    // SAFETY: early boot preserved these firmware-provided tables and payloads.
    // The handoff contains addresses, not the values we are about to interpret.
    let efi = tables
        .efi
        .map(|address| unsafe { firmware::efi_tables(address) })
        .transpose()?;
    if let Some(efi) = &efi {
        if firmware::efi_fdt_address(efi.entries)? != tables.fdt {
            return Err(DiscoveryError::FdtAddressMismatch);
        }
    }
    let fdt = unsafe { firmware::read_fdt(tables.fdt) }?;
    let dt_image = firmware::dt_initrd(&fdt)?;
    let mut efi_image = None;
    let mut payload = None;
    if let Some(efi) = &efi {
        for entry in efi
            .entries
            .iter()
            .filter(|entry| entry.vendor_guid == INITRD_GUID)
        {
            if payload.is_some() {
                return Err(Error::DuplicateInitrd.into());
            }
            let address = entry.vendor_table as usize;
            // The shared helper checks the recognized payload's numeric span
            // before dereferencing it. No other GUID payload is dereferenced.
            efi_image = unsafe { firmware::efi_initrd_range(address) }?;
            payload = Some(address..address + size_of::<LinuxInitrd>());
        }
    }
    if let (Some(efi), Some((dt, _))) = (&efi_image, &dt_image) {
        if efi != dt {
            return Err(Error::ConflictingInitrd.into());
        }
    }
    let image = efi_image
        .as_ref()
        .or_else(|| dt_image.as_ref().map(|(range, _)| range));
    if let Some(image) = image {
        unsafe extern "C" {
            fn BASE_ADDRESS();
            fn DATA_START();
        }
        let kernel = BASE_ADDRESS as *const () as usize..DATA_START as *const () as usize;
        let blob = fdt.as_slice();
        let fdt_range = tables.fdt..tables.fdt + blob.len();
        if overlaps(image, &kernel) {
            return Err(DiscoveryError::InitrdOverlapsKernel);
        }
        if overlaps(image, &fdt_range) {
            return Err(DiscoveryError::InitrdOverlapsFdt);
        }
        if let Some(efi) = &efi {
            if overlaps(image, &efi.system)
                || overlaps(image, &efi.configuration)
                || payload
                    .as_ref()
                    .is_some_and(|payload| overlaps(image, payload))
            {
                return Err(DiscoveryError::InitrdOverlapsFirmware);
            }
        }
        if !super::boot::memory::ram_covers(image, &fdt) {
            return Err(DiscoveryError::InitrdOutsideRam);
        }
    }

    let address = image.map_or(0, |range| range.start);
    let mut devices = Vec::new();
    for node in fdt.all_nodes() {
        let archive = efi_image.is_none()
            && dt_image.is_some()
            && node.level() == 1
            && node.name() == "chosen";
        info!("DT node {}: firmware descriptor", node.path());
        devices.push(Device::new(
            if archive { "initramfs" } else { node.name() },
            DeviceSource::DeviceTree(node),
            if archive { address } else { 0 },
        ));
    }
    if let Some(efi) = efi {
        for entry in efi.entries {
            let archive = entry.vendor_guid == INITRD_GUID;
            devices.push(Device::new(
                if archive {
                    "initramfs"
                } else {
                    "EFI configuration"
                },
                DeviceSource::EfiConfiguration {
                    guid: entry.vendor_guid,
                    table: entry.vendor_table as usize,
                },
                if archive && efi_image.is_some() {
                    address
                } else {
                    0
                },
            ));
        }
    }
    Ok(DeviceTable { devices })
}
