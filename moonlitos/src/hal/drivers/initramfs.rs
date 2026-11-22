//! One-shot firmware initramfs import into a VFS-owned RamFs. Matching requires
//! a nonzero data address and the real DT chosen/EFI initrd source, not a name.
//! Probe rereads the source length from firmware and checks its base against the
//! device address. Only a complete import releases source pages and transfers
//! the filesystem to VFS; failures preserve the source and publish nothing.
//! No driver instance or static driver state retains a filesystem or source.

use alloc::sync::Arc;
use core::slice;
use log::info;

use super::{Driver, DriverError, Result};
use crate::{
    hal::{
        device::{Device, DeviceSource},
        firmware::{self, INITRD_GUID},
    },
    mm, vfs,
};

pub(super) mod archive;

pub(super) const DRIVER: Driver = Driver {
    name: "initramfs",
    match_device,
    probe,
};

fn match_device(device: &Device) -> bool {
    if device.address() == 0 {
        return false;
    }
    match device.source() {
        DeviceSource::DeviceTree(node) => node.level() == 1 && node.name() == "chosen",
        DeviceSource::EfiConfiguration { guid, .. } => *guid == INITRD_GUID,
    }
}

fn probe(device: &mut Device) -> Result<()> {
    let range = match device.source() {
        DeviceSource::DeviceTree(node) => firmware::chosen_range(node)?,
        DeviceSource::EfiConfiguration { table, .. } => {
            // SAFETY: early boot preserved the recognized firmware descriptor;
            // its storage remains readable and immutable through this probe.
            unsafe { firmware::efi_initrd_range(*table) }?
        }
    }
    .ok_or(DriverError::MissingMemoryResource)?;
    if range.start != device.address() {
        return Err(DriverError::SourceAddressMismatch);
    }
    let filesystem = {
        // SAFETY: firmware helpers validate a nonempty, representable span;
        // discovery validated this base and boot reserved its readable pages.
        // No source borrow escapes unpack or survives the block.
        let image = unsafe { slice::from_raw_parts(device.address() as *const u8, range.len()) };
        archive::unpack(image)
    };
    match filesystem {
        Ok(filesystem) => {
            // No source borrow survives unpack; publish only after reclamation.
            // SAFETY: unpack owns its output and the source is no longer used.
            let (start, end) = (range.start, range.end);
            let released = unsafe { mm::release_memory(range) };
            info!(
                "initramfs source {:#x}..{:#x}: released {} pages",
                start, end, released
            );
            vfs::VFS.lock().register_filesystem(Arc::new(filesystem));
            Ok(())
        }
        Err(error) => {
            info!(
                "initramfs source {:#x}..{:#x}: retained after import failure",
                range.start, range.end
            );
            Err(error.into())
        }
    }
}
