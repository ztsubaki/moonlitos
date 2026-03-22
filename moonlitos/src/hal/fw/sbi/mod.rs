pub fn console_putchar(ch: u8) {
    use sbi_rt::console_write_byte;
    console_write_byte(ch);
    return;
}

pub fn shutdown() -> ! {
    use sbi_rt::{NoReason, Shutdown, system_reset};
    system_reset(Shutdown, NoReason);
    unreachable!()
}
