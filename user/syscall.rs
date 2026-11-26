use core::{
    arch::asm,
    ffi::{CStr, c_int, c_void},
};

pub(super) const AT_FDCWD: c_int = -100;
pub(super) const AT_REMOVEDIR: usize = 0x200;
pub(super) const O_RDONLY: usize = 0;
pub(super) const O_RDWR: usize = 2;
pub(super) const O_CREAT: usize = 0o100;
pub(super) const O_EXCL: usize = 0o200;
pub(super) const O_DIRECTORY: usize = 0o200000;
pub(super) const O_CLOEXEC: usize = 0o2000000;
pub(super) const SEEK_SET: usize = 0;
pub(super) const SEEK_CUR: usize = 1;

// RV64 and LA64 use asm-generic syscall numbers. Errors are raw negative errno.
pub(super) unsafe fn call(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> isize {
    unsafe { call6(nr, a0, a1, a2, a3, 0, 0) }
}

unsafe fn call6(
    nr: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let result: isize;
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") nr, inlateout("a0") a0 => result,
             in("a1") a1, in("a2") a2, in("a3") a3, in("a4") a4, in("a5") a5, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") nr, inlateout("$a0") a0 => result,
             in("$a1") a1, in("$a2") a2, in("$a3") a3, in("$a4") a4, in("$a5") a5, options(nostack));
    }
    result
}

pub(super) fn mmap_anon(hint: usize, len: usize, prot: usize) -> isize {
    unsafe { call6(222, hint, len, prot, 0x22, usize::MAX, 0) }
}

pub(super) fn mprotect(addr: usize, len: usize, prot: usize) -> isize {
    unsafe { call(226, addr, len, prot, 0) }
}

pub(super) fn munmap(addr: usize, len: usize) -> isize {
    unsafe { call(215, addr, len, 0, 0) }
}

pub(super) fn mkdirat(dirfd: c_int, path: &CStr, mode: usize) -> isize {
    unsafe { call(34, dirfd as usize, path.as_ptr() as usize, mode, 0) }
}

pub(super) fn unlinkat(dirfd: c_int, path: &CStr, flags: usize) -> isize {
    unsafe { call(35, dirfd as usize, path.as_ptr() as usize, flags, 0) }
}

pub(super) fn ftruncate(fd: c_int, size: isize) -> isize {
    unsafe { call(46, fd as usize, size as usize, 0, 0) }
}

pub(super) fn openat(dirfd: c_int, path: &CStr, flags: usize, mode: usize) -> isize {
    unsafe { call(56, dirfd as usize, path.as_ptr() as usize, flags, mode) }
}

pub(super) fn close(fd: c_int) -> isize {
    unsafe { call(57, fd as usize, 0, 0, 0) }
}

pub(super) fn lseek(fd: c_int, offset: isize, whence: usize) -> isize {
    unsafe { call(62, fd as usize, offset as usize, whence, 0) }
}

pub(super) fn read(fd: c_int, buf: &mut [u8]) -> isize {
    unsafe { call(63, fd as usize, buf.as_mut_ptr() as usize, buf.len(), 0) }
}

pub(super) unsafe fn write(fd: c_int, buf: *const c_void, count: usize) -> isize {
    unsafe { call(64, fd as usize, buf as usize, count, 0) }
}

pub(super) fn print(mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = unsafe { write(1, bytes.as_ptr().cast(), bytes.len()) };
        if n <= 0 {
            unsafe { _exit(1) }
        }
        bytes = &bytes[n as usize..];
    }
}

/// RV64 and LA64 use the process-only form of `clone` to implement `fork`.
pub(super) fn fork() -> isize {
    const SIGCHLD: usize = 17;
    unsafe { call(220, SIGCHLD, 0, 0, 0) }
}

pub(super) fn sched_yield() -> isize {
    unsafe { call(124, 0, 0, 0, 0) }
}

pub(super) fn waitpid(pid: c_int, status: &mut c_int, options: usize) -> isize {
    unsafe { call(260, pid as usize, status as *mut c_int as usize, options, 0) }
}

/// `argv` and `envp` point to NULL-terminated arrays of C-string pointers.
/// Success replaces the image; a return value is a negative errno.
pub(super) unsafe fn execve(
    path: &CStr,
    argv: *const *const core::ffi::c_char,
    envp: *const *const core::ffi::c_char,
) -> isize {
    unsafe { call(221, path.as_ptr() as usize, argv as usize, envp as usize, 0) }
}

pub(super) unsafe fn _exit(status: c_int) -> ! {
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", "unimp", in("a7") 94usize, in("a0") status as isize,
             options(noreturn, nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", "break 0", in("$a7") 94usize, in("$a0") status as isize,
             options(noreturn, nostack));
    }
}
