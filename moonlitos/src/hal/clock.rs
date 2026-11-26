//! A stable counter drives monotonic time. When firmware describes an RTC,
//! sample it once while MMIO is directly accessible and advance that UTC
//! epoch with the same counter, without mapping a device into user roots.

use core::ptr;
use fdt_raw::Fdt;
use spin::Once;

use crate::arch::Timer;

pub(crate) const SECOND: u64 = 1_000_000_000;

struct Clock {
    timer: Timer,
    utc_at_boot: Option<i128>,
}

static CLOCK: Once<Clock> = Once::new();

/// Safety: the firmware handoff must describe the directly accessible MMIO
/// ranges of this machine, and this must run before switching boot page tables.
pub(super) unsafe fn init(timer: Timer, fdt: &Fdt<'_>) {
    let before = timer.monotonic_ns();
    let sample = unsafe { rtc(fdt) };
    let after = timer.monotonic_ns();
    CLOCK.call_once(|| Clock {
        timer,
        utc_at_boot: sample.map(|utc| i128::from(utc) - i128::from(before + (after - before) / 2)),
    });
}

fn clock() -> &'static Clock {
    CLOCK.get().expect("boot clock not initialized")
}

pub(crate) fn monotonic_ns() -> u64 {
    clock().timer.monotonic_ns()
}

pub(crate) fn resolution_ns() -> u64 {
    clock().timer.resolution_ns()
}

pub(crate) fn boot_realtime_ns() -> Option<i128> {
    clock().utc_at_boot
}

pub(crate) fn realtime_ns() -> Option<i128> {
    Some(boot_realtime_ns()? + i128::from(monotonic_ns()))
}

/// Recognize only direct children of the root bus. Their addresses need no
/// `ranges` translation; disabled devices and malformed register spans are
/// not touched.
fn rtc_base(fdt: &Fdt<'_>, compatible: &[u8], required: usize) -> Option<usize> {
    let mut nodes = fdt.all_nodes();
    let root = nodes.next()?;
    let cells = |name, default| match root.find_property(name) {
        Some(value) => value.as_u32().filter(|n| (1..=2).contains(n)),
        None => Some(default),
    };
    let address_width = cells("#address-cells", 2)? as usize * 4;
    let size_width = cells("#size-cells", 1)? as usize * 4;
    let decode = |bytes: &[u8]| bytes.iter().fold(0usize, |n, b| (n << 8) | usize::from(*b));
    nodes.filter(|node| node.level() == 1).find_map(|node| {
        let names = node.find_property("compatible")?;
        if !names
            .as_slice()
            .split(|&b| b == 0)
            .any(|name| name == compatible)
            || node
                .find_property("status")
                .is_some_and(|status| !matches!(status.as_slice(), b"okay\0" | b"ok\0"))
        {
            return None;
        }
        let reg = node.find_property("reg")?;
        let bytes = reg.as_slice().get(..address_width + size_width)?;
        let base = decode(&bytes[..address_width]);
        let size = decode(&bytes[address_width..]);
        (base != 0 && base % 4 == 0 && size >= required && base.checked_add(size).is_some())
            .then_some(base)
    })
}

fn register(base: usize, offset: usize) -> *mut u32 {
    ptr::without_provenance_mut(base + offset)
}

#[cfg(target_arch = "riscv64")]
unsafe fn rtc(fdt: &Fdt<'_>) -> Option<i64> {
    let base = rtc_base(fdt, b"google,goldfish-rtc", 8)?;
    // TIME_LOW latches TIME_HIGH. The device gives Unix nanoseconds directly.
    let low = unsafe { register(base, 0).read_volatile() };
    unsafe { core::arch::asm!("fence i, i", options(nostack)) };
    let high = unsafe { register(base, 4).read_volatile() };
    Some(((u64::from(high) << 32) | u64::from(low)) as i64)
}

#[cfg(target_arch = "loongarch64")]
unsafe fn rtc(fdt: &Fdt<'_>) -> Option<i64> {
    let base = rtc_base(fdt, b"loongson,ls7a-rtc", 0x44)?;
    let ctrl = register(base, 0x40);
    let enabled = (1 << 11) | (1 << 8); // TOY and its oscillator
    let old = unsafe { ctrl.read_volatile() };
    if old & enabled != enabled {
        unsafe { ctrl.write_volatile(old | enabled) };
        unsafe { core::arch::asm!("dbar 0", options(nostack)) };
    }
    // Separate year register: retry if the sample straddles New Year's Day.
    for _ in 0..3 {
        let year = unsafe { register(base, 0x30).read_volatile() };
        let packed = unsafe { register(base, 0x2c).read_volatile() };
        if year == unsafe { register(base, 0x30).read_volatile() } {
            return toy_seconds(year, packed)?.checked_mul(SECOND as i64);
        }
    }
    None
}

#[cfg(target_arch = "loongarch64")]
fn toy_seconds(year_since_1900: u32, packed: u32) -> Option<i64> {
    let year = 1900 + i64::from(year_since_1900);
    let month = (packed >> 26) as usize;
    let day = (packed >> 21) & 31;
    let hour = (packed >> 16) & 31;
    let minute = (packed >> 10) & 63;
    let second = (packed >> 4) & 63;
    let leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let months = [
        31,
        28 + u32::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let index = month.checked_sub(1)?;
    if day == 0 || day > *months.get(index)? || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let leaps_through = |y: i64| y / 4 - y / 100 + y / 400;
    let days = 365 * (year - 1970) + leaps_through(year - 1) - leaps_through(1969)
        + i64::from(months[..index].iter().sum::<u32>() + day - 1);
    Some(days * 86_400 + i64::from(hour * 3600 + minute * 60 + second))
}
