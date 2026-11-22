//! Firmware provenance, raw resource addresses and one-shot driver binding.
//!
//! A device stores no memory range, source slice or filesystem. Its address is
//! descriptive: the bound static driver reads sizes from the real firmware
//! source and owns no runtime instance. VFS retains published filesystems.

use alloc::vec::Vec;
use fdt_raw::Node;
use log::{error, info};
use uefi_raw::Guid;

use super::drivers::{self, DriverError};
use crate::utils::KernelGlobal;

/// HAL owns the initialized device table for the kernel lifetime.
pub(crate) static DEVICES: KernelGlobal<DeviceTable> = KernelGlobal::new();

/// Real firmware provenance; an EFI source is not a synthetic DT node.
pub enum DeviceSource<'a> {
    DeviceTree(Node<'a>),
    EfiConfiguration { guid: Guid, table: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceState {
    Unbound,
    Inited(&'static str),
    Failed(&'static str),
}

pub struct Device {
    name: &'static str,
    source: DeviceSource<'static>,
    address: usize,
    state: DeviceState,
}

impl Device {
    pub fn new(name: &'static str, source: DeviceSource<'static>, address: usize) -> Self {
        Self {
            name,
            source,
            address,
            state: DeviceState::Unbound,
        }
    }

    pub fn name(&self) -> &str {
        self.name
    }

    pub fn source(&self) -> &DeviceSource<'static> {
        &self.source
    }

    /// Zero means that this descriptor supplies no driver-readable data memory.
    pub fn address(&self) -> usize {
        self.address
    }

    pub fn state(&self) -> DeviceState {
        self.state
    }

    /// Bind the first matching static driver, then probe it exactly once.
    /// A failed probe retains its binding and never falls through to another
    /// driver. Unmatched devices remain unbound; initialized devices are inert.
    pub(crate) fn initialize(&mut self) -> drivers::Result<()> {
        match self.state {
            DeviceState::Inited(_) => return Ok(()),
            DeviceState::Failed(driver) => return Err(DriverError::PreviouslyFailed(driver)),
            DeviceState::Unbound => {}
        }

        for driver in drivers::DRIVERS {
            if !(driver.match_device)(self) {
                continue;
            }
            info!("Driver {}: probing device {}", driver.name, self.name);
            match (driver.probe)(self) {
                Ok(()) => {
                    self.state = DeviceState::Inited(driver.name);
                    info!("Driver {}: device {} Inited", driver.name, self.name);
                    return Ok(());
                }
                Err(error) => {
                    self.state = DeviceState::Failed(driver.name);
                    error!(
                        "Driver {}: device {} Failed: {}",
                        driver.name, self.name, error
                    );
                    return Err(error);
                }
            }
        }
        Ok(())
    }
}

/// DT preorder followed by actual EFI configuration entries, including opaque
/// descriptors whose payloads are never read. At most one descriptor receives
/// the boot image's nonzero address, even when DT and EFI describe that image.
pub struct DeviceTable {
    pub(super) devices: Vec<Device>,
}

impl DeviceTable {
    pub fn iter(&self) -> impl Iterator<Item = &Device> {
        self.devices.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Device> {
        self.devices.iter_mut()
    }
}
