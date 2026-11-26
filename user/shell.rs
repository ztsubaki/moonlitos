#![no_std]
#![no_main]

use core::{
    ffi::{CStr, c_int},
    ptr,
};

#[allow(dead_code)]
mod syscall;
use syscall::{_exit, execve, fork, print, read, waitpid};

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    // This freestanding shell edits and echoes its own input.
    let mut termios = [0u8; 36];
    unsafe {
        if syscall::call(29, 0, 0x5401, termios.as_mut_ptr() as usize, 0) == 0 {
            termios[0..8].fill(0);
            termios[12..16].fill(0);
            termios[17 + 5] = 0; // VTIME
            termios[17 + 6] = 1; // VMIN
            syscall::call(29, 0, 0x5402, termios.as_ptr() as usize, 0);
        }
    }
    let mut line = [0; 256];
    let mut after_cr = false;
    loop {
        print(b"moonlit> ");
        let (mut len, mut overflow) = (0, 0usize);
        loop {
            let mut byte = [0];
            if read(0, &mut byte) != 1 {
                unsafe { _exit(1) }
            }
            let skip = after_cr && byte[0] == b'\n';
            after_cr = byte[0] == b'\r';
            if skip {
                continue;
            }
            match byte[0] {
                b'\r' | b'\n' => {
                    print(b"\r\n");
                    break;
                }
                8 | 127 if overflow != 0 => overflow -= 1,
                8 | 127 if len != 0 => {
                    len -= 1;
                    print(b"\x08 \x08");
                }
                b' '..=b'~' | b'\t' if len < line.len() - 1 => {
                    line[len] = byte[0];
                    len += 1;
                    print(&byte);
                }
                b' '..=b'~' | b'\t' => {
                    overflow = overflow.saturating_add(1);
                    print(b"\x07");
                }
                _ => {}
            }
        }
        if overflow != 0 {
            print(b"line too long\r\n");
        } else {
            line[len] = 0;
            execute(&mut line[..=len]);
        }
    }
}

fn execute(line: &mut [u8]) {
    let mut argv = [ptr::null(); 17];
    let mut offsets = [0; 16];
    let (mut count, mut cursor) = (0, 0);
    while cursor < line.len() - 1 {
        if line[cursor].is_ascii_whitespace() {
            cursor += 1;
            continue;
        }
        if count == offsets.len() {
            print(b"too many arguments\r\n");
            return;
        }
        offsets[count] = cursor;
        count += 1;
        while line[cursor] != 0 && !line[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        line[cursor] = 0;
        cursor += 1;
    }
    if count == 0 {
        return;
    }
    for (argument, offset) in argv.iter_mut().zip(&offsets[..count]) {
        *argument = line.as_ptr().wrapping_add(*offset).cast();
    }
    let path = unsafe { CStr::from_ptr(argv[0]) };
    if path.to_bytes() == b"exit" {
        unsafe { _exit(0) }
    }
    if !path.to_bytes().starts_with(b"/") {
        print(b"use an absolute path\r\n");
        return;
    }
    match fork() {
        0 => unsafe {
            execve(path, argv.as_ptr(), ptr::null());
            print(b"exec failed\r\n");
            _exit(127);
        },
        pid if pid > 0 => {
            if waitpid(pid as c_int, &mut 0, 0) != pid {
                print(b"wait failed\r\n");
            }
        }
        _ => print(b"fork failed\r\n"),
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    unsafe { _exit(1) }
}
