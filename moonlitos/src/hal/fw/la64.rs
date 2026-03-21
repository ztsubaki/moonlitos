pub fn console_putchar(ch: usize) {
    let uart0_base = 0x1fe001e0 as *mut u8;
    let uart0_thr = unsafe { uart0_base.add(0) };
    let uart0_lsr = unsafe { uart0_base.add(5) };
    // Wait until the UART is ready to transmits
    while unsafe { uart0_lsr.read_volatile() } & 0x20 == 0 {}
    // Write the character to the UART
    unsafe {
        uart0_thr.write_volatile(ch as u8);
    }
}


pub fn shutdown() -> ! {
    let shutdown_reg = 0x100e001c as *mut u8;
    let shutdown_code = 0x34 as u8;
    unsafe {
        shutdown_reg.write_volatile(shutdown_code);
    }
    unreachable!()
}
