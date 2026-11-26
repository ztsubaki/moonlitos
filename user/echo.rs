#![no_std]
#![no_main]

use core::ffi::CStr;

#[allow(dead_code)]
mod syscall;
use syscall::{_exit, print};

#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(".globl _start", "_start:", "mv a0, sp", "tail echo_main");
#[cfg(target_arch = "loongarch64")]
core::arch::global_asm!(".globl _start", "_start:", "move $a0, $sp", "b echo_main");

#[unsafe(no_mangle)]
extern "C" fn echo_main(stack: *const usize) -> ! {
    let argc = unsafe { stack.read() };
    for i in 1..argc {
        if i != 1 {
            print(b" ");
        }
        let arg = unsafe { CStr::from_ptr(stack.add(i + 1).read() as *const _) };
        print(arg.to_bytes());
    }
    print(b"\r\n");
    unsafe { _exit(0) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    unsafe { _exit(1) }
}
