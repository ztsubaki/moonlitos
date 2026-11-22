//! Static match/probe callbacks. Devices probe the first matching driver once;
//! a failed probe is terminal. Completed filesystems transfer directly to VFS.

use log::info;

use super::{device::Device, firmware};

mod initramfs;

pub(crate) type Result<T, E = DriverError> = core::result::Result<T, E>;

#[derive(Debug)]
pub(crate) enum DriverError {
    MissingMemoryResource,
    SourceAddressMismatch,
    Firmware(firmware::Error),
    Initramfs(initramfs::archive::InitramfsError),
    PreviouslyFailed(&'static str),
}

impl core::fmt::Display for DriverError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MissingMemoryResource => formatter.write_str("missing device memory resource"),
            Self::SourceAddressMismatch => {
                formatter.write_str("firmware initramfs base differs from device address")
            }
            Self::Firmware(error) => {
                write!(formatter, "initramfs firmware source invalid: {error:?}")
            }
            Self::Initramfs(error) => write!(formatter, "initramfs import failed: {error}"),
            Self::PreviouslyFailed(driver) => {
                write!(formatter, "driver {driver} previously failed")
            }
        }
    }
}

impl From<initramfs::archive::InitramfsError> for DriverError {
    fn from(error: initramfs::archive::InitramfsError) -> Self {
        Self::Initramfs(error)
    }
}

impl From<firmware::Error> for DriverError {
    fn from(error: firmware::Error) -> Self {
        Self::Firmware(error)
    }
}

/// Operations used during device initialization.
pub(crate) struct Driver {
    pub name: &'static str,
    pub match_device: fn(&Device) -> bool,
    pub probe: fn(&mut Device) -> Result<()>,
}

pub(super) static DRIVERS: &[Driver] = &[initramfs::DRIVER];

/// Check archive import policy without probing synthetic boot devices.
pub(crate) fn run_tests() {
    initramfs::archive::run_tests();
    info!("Initramfs driver import tests PASS");
}
