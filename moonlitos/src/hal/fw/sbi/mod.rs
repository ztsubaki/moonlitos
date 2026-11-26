pub fn console_putchar(ch: u8) {
    use sbi_rt::console_write_byte;
    console_write_byte(ch);
    return;
}

/// The kernel buffer is in supervisor identity-mapped RAM.
pub(crate) fn console_read(buffer: &mut [u8]) -> Result<usize, ()> {
    let result = sbi_rt::console_read(sbi_rt::Physical::new(
        buffer.len(),
        buffer.as_mut_ptr() as usize,
        0,
    ));
    if result.error == 0 && result.value <= buffer.len() {
        Ok(result.value)
    } else {
        Err(())
    }
}

pub fn shutdown() -> ! {
    use sbi_rt::{NoReason, Shutdown, system_reset};
    system_reset(Shutdown, NoReason);
    unreachable!()
}
