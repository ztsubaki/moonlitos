const UART_BASE: *mut u8 = 0x1fe001e0 as *mut u8;

pub fn console_putchar(ch: u8) {
    let uart0_thr = UART_BASE;
    let uart0_lsr = unsafe { UART_BASE.add(5) };
    // Wait until the UART is ready to transmits
    while unsafe { uart0_lsr.read_volatile() } & 0x20 == 0 {}
    // Write the character to the UART
    unsafe {
        uart0_thr.write_volatile(ch as u8);
    }
}

pub(crate) fn console_read(buffer: &mut [u8]) -> Result<usize, ()> {
    let status = unsafe { UART_BASE.add(5) };
    for (index, byte) in buffer.iter_mut().enumerate() {
        if unsafe { status.read_volatile() } & 1 == 0 {
            return Ok(index);
        }
        *byte = unsafe { UART_BASE.read_volatile() };
    }
    Ok(buffer.len())
}

pub fn shutdown() -> ! {
    let shutdown_reg = 0x100e001c as *mut u8;
    let shutdown_code = 0x34 as u8;
    unsafe {
        shutdown_reg.write_volatile(shutdown_code);
    }
    unreachable!()
}
