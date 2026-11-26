//! Static match/probe callbacks. Devices probe the first matching driver once;
//! a failed probe is terminal. Completed filesystems transfer directly to VFS.

use log::{error, info};

use super::{
    device::{Device, DeviceState},
    firmware,
};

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

static DRIVERS: &[Driver] = &[initramfs::DRIVER];

/// Bind the first matching static driver, then probe it exactly once.
/// A failed probe retains its binding and never falls through to another
/// driver. Unmatched devices remain unbound; initialized devices are inert.
pub(super) fn initialize(device: &mut Device) -> Result<()> {
    match device.state() {
        DeviceState::Inited(_) => return Ok(()),
        DeviceState::Failed(driver) => return Err(DriverError::PreviouslyFailed(driver)),
        DeviceState::Unbound => {}
    }

    for driver in DRIVERS {
        if !(driver.match_device)(device) {
            continue;
        }
        info!("Driver {}: probing device {}", driver.name, device.name());
        return match (driver.probe)(device) {
            Ok(()) => {
                device.set_state(DeviceState::Inited(driver.name));
                info!("Driver {}: device {} Inited", driver.name, device.name());
                Ok(())
            }
            Err(error) => {
                device.set_state(DeviceState::Failed(driver.name));
                error!(
                    "Driver {}: device {} Failed: {}",
                    driver.name,
                    device.name(),
                    error
                );
                Err(error)
            }
        };
    }
    Ok(())
}

/// Check archive import policy without probing synthetic boot devices.
pub(crate) fn run_tests() {
    initramfs::archive::run_tests();
    info!("Initramfs driver import tests PASS");
}
