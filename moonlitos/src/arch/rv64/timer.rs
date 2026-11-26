use core::arch::asm;
use fdt_raw::Fdt;

use crate::arch::TICKS_PER_SECOND;

#[derive(Clone, Copy)]
pub(crate) struct Timer {
    frequency: u64,
    interval: u64,
    boot: u64,
}

impl Timer {
    pub(crate) fn from_boot(fdt: &Fdt<'_>) -> Self {
        let hz = fdt
            .all_nodes()
            .find(|node| node.level() == 1 && node.name() == "cpus")
            .and_then(|node| node.find_property("timebase-frequency"))
            .and_then(|property| property.as_u32())
            .filter(|&hz| hz != 0)
            .expect("Missing RISC-V /cpus/timebase-frequency");
        let frequency = u64::from(hz);
        Self {
            frequency,
            interval: frequency.div_ceil(TICKS_PER_SECOND),
            boot: counter(),
        }
    }

    pub(crate) fn monotonic_ns(self) -> u64 {
        let ticks = counter().wrapping_sub(self.boot);
        ((u128::from(ticks) * 1_000_000_000) / u128::from(self.frequency)) as u64
    }

    pub(crate) fn resolution_ns(self) -> u64 {
        1_000_000_000u64.div_ceil(self.frequency)
    }

    pub(crate) fn is_irq(cause: usize) -> bool {
        cause == (1 << (usize::BITS - 1)) | 5 // scause: supervisor timer interrupt
    }

    /// Arm a one-shot deadline and clear any pending supervisor timer IRQ.
    pub(crate) fn arm(self) {
        let result = sbi_rt::set_timer(counter().wrapping_add(self.interval));
        assert_eq!(result.error, 0, "SBI TIME set_timer failed");
    }
}

fn counter() -> u64 {
    let value: u64;
    unsafe { asm!("rdtime {value}", value = out(reg) value, options(nostack)) };
    value
}
