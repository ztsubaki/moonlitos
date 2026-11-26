//! Freestanding pthread subset for MoonlitOS. Only default attributes are supported.

use core::ffi::{c_int, c_void};

use super::syscall::{_exit, call};

type Pthread = usize;
type Start = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

const EINVAL: c_int = 22;
const ENOTSUP: c_int = 95;

unsafe extern "C" fn thread_entry(start: Start, arg: *mut c_void) -> ! {
    unsafe { pthread_exit(start(arg)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_create(
    thread: *mut Pthread,
    attr: *const c_void,
    start: Option<Start>,
    arg: *mut c_void,
) -> c_int {
    if !attr.is_null() {
        return ENOTSUP;
    }
    let Some(start) = start.filter(|_| !thread.is_null()) else {
        return EINVAL;
    };
    let tid = unsafe {
        call(
            0x1000,
            start as usize,
            arg as usize,
            thread_entry as *const () as usize,
            0,
        )
    };
    if tid < 0 {
        return (-tid) as c_int;
    }
    unsafe { thread.write(tid as usize) };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_exit(value: *mut c_void) -> ! {
    unsafe {
        call(0x1001, value as usize, 0, 0, 0);
        _exit(127);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_join(thread: Pthread, result: *mut *mut c_void) -> c_int {
    -unsafe { call(0x1002, thread, result as usize, 0, 0) } as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn pthread_detach(thread: Pthread) -> c_int {
    -unsafe { call(0x1003, thread, 0, 0, 0) } as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn pthread_self() -> Pthread {
    unsafe { call(178, 0, 0, 0, 0) as Pthread }
}
