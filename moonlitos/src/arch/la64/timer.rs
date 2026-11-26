use core::arch::asm;
use fdt_raw::Fdt;

use crate::arch::TICKS_PER_SECOND;

const TIMER_IRQ: usize = 1 << 11;

#[derive(Clone, Copy)]
pub(crate) struct Timer {
    frequency_num: u64,
    frequency_den: u64,
    config: u64,
    boot: u64,
}

impl Timer {
    pub(crate) fn from_boot(_fdt: &Fdt<'_>) -> Self {
        // CPUCFG4 is the base frequency; CPUCFG5 supplies a 16-bit multiplier
        // and divider for both the stable counter and its timer.
        let base = u64::from(cpucfg(4));
        let ratio = cpucfg(5);
        let multiplier = u64::from(ratio & 0xffff);
        let divider = u64::from(ratio >> 16);
        assert!(
            base != 0 && multiplier != 0 && divider != 0,
            "Invalid stable timer frequency"
        );
        // TCFG.InitVal uses bits 2 and up; the low bits are Periodic and Enable.
        let frequency_num = base * multiplier;
        let ticks = frequency_num.div_ceil(divider * TICKS_PER_SECOND);
        Self {
            frequency_num,
            frequency_den: divider,
            config: ticks.next_multiple_of(4) | 1,
            boot: counter(),
        }
    }

    pub(crate) fn monotonic_ns(self) -> u64 {
        let ticks = u128::from(counter().wrapping_sub(self.boot));
        (ticks * u128::from(self.frequency_den) * 1_000_000_000 / u128::from(self.frequency_num))
            as u64
    }

    pub(crate) fn resolution_ns(self) -> u64 {
        (self.frequency_den * 1_000_000_000).div_ceil(self.frequency_num)
    }

    pub(crate) fn is_irq(cause: usize) -> bool {
        (cause >> 16) & 0x3f == 0 && cause & TIMER_IRQ != 0 // ESTAT.Ecode / IS.TI
    }

    /// Stop the previous one-shot, clear its interrupt, and start a new one.
    pub(crate) fn arm(self) {
        unsafe {
            asm!(
                "csrwr $zero, 0x41",
                "csrwr {clear}, 0x44",
                "csrwr {config}, 0x41",
                clear = inout(reg) 1usize => _,
                config = inout(reg) self.config => _,
                options(nostack),
            );
        }
    }
}

fn counter() -> u64 {
    let value: u64;
    unsafe { asm!("rdtime.d {value}, $zero", value = out(reg) value, options(nostack)) };
    value
}

fn cpucfg(index: usize) -> u32 {
    let value: usize;
    unsafe {
        asm!("cpucfg {value}, {index}", value = out(reg) value, index = in(reg) index, options(nostack))
    };
    value as u32
}
