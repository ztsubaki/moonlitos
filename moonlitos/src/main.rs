#![no_std]
#![no_main]

mod hal;
mod arch;

use hal::console_putchar;
use hal::shutdown;

#[unsafe(no_mangle)]
pub extern "C" fn os_main() -> ! {
    for ch in b"  __  __                       _  _  _     ____    _____ 
 |  \\/  |                     | |(_)| |   / __ \\  / ____|
 | \\  / |  ___    ___   _ __  | | _ | |_ | |  | || (___  
 | |\\/| | / _ \\  / _ \\ | '_ \\ | || || __|| |  | | \\___ \\ 
 | |  | || (_) || (_) || | | || || || |_ | |__| | ____) |
 |_|  |_| \\___/  \\___/ |_| |_||_||_| \\__| \\____/ |_____/ \n" {
        console_putchar(*ch as usize);
    }
    shutdown();
}

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {}
}


