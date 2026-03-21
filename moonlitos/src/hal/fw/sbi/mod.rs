pub fn console_putchar(ch: usize) {
    use sbi_rt::console_write_byte;
    console_write_byte(ch as u8);
    return;
}

pub fn shutdown() -> ! {
    use sbi_rt::{system_reset, NoReason, Shutdown};
    system_reset(Shutdown, NoReason);
    unreachable!()
}
