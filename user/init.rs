#![no_std]
#![no_main]

use core::ffi::c_int;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn write(fd: c_int, buf: *const core::ffi::c_void, count: usize) -> isize;
    fn _exit(status: c_int) -> !;
}

#[cfg(target_os = "none")]
mod pthread;
#[cfg(target_os = "none")]
mod syscall;
#[cfg(target_os = "none")]
use syscall::{_exit, write};

// Volatile accesses exercise both ELF data loading and BSS zeroing in QEMU.
static mut DATA: usize = 42;
static mut BSS: usize = 0;

#[cfg(target_os = "none")]
unsafe extern "C" {
    fn _start();
}

#[cfg(target_os = "none")]
core::arch::global_asm!(
    ".pushsection .tdata,\"awT\",@progbits",
    ".balign 16",
    ".byte 0x54, 0x4c, 0x53",
    ".popsection",
    ".pushsection .tbss,\"awT\",@nobits",
    ".zero 29",
    ".popsection",
);

#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(".globl _start", "_start:", "mv a0, sp", "tail init_entry");
#[cfg(target_arch = "loongarch64")]
core::arch::global_asm!(".globl _start", "_start:", "move $a0, $sp", "b init_entry");

#[cfg(target_os = "macos")]
#[unsafe(export_name = "main")]
pub extern "C" fn entry() -> ! {
    run_init()
}

#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
extern "C" fn init_entry(stack: *const usize) -> ! {
    // The kernel provides an aligned initial stack with argc first.
    let argc = unsafe { stack.read() };
    if argc == 2 {
        check_exec_entry(stack);
    }
    require(argc == 1, 12);
    require(stack as usize & 15 == 0, 12);
    let words = unsafe { core::slice::from_raw_parts(stack, 4) };
    require(words[2..] == [0, 0], 12);
    check_cstring(words[1], c"/init");
    check_auxv(unsafe { stack.add(4) });
    run_init()
}

fn run_init() -> ! {
    unsafe {
        if (&raw const DATA).read_volatile() != 42 || (&raw const BSS).read_volatile() != 0 {
            _exit(2);
        }
        (&raw mut BSS).write_volatile(42);
    }
    #[cfg(target_os = "none")]
    if !check_rootfs() {
        unsafe { _exit(3) };
    }
    #[cfg(target_os = "none")]
    {
        #[cfg(target_arch = "riscv64")]
        check_fp();
        #[cfg(target_arch = "loongarch64")]
        check_la64_fp();
        check_heap();
        check_fork();
        check_threads();
        check_exec();
    }
    #[cfg(target_os = "macos")]
    hello()
}

fn hello() -> ! {
    let message = b"Hello from MoonlitOS!\n";
    let written = unsafe { write(1, message.as_ptr().cast(), message.len()) };
    unsafe { _exit(c_int::from(written != message.len() as isize)) }
}

#[cfg(target_arch = "loongarch64")]
fn check_la64_fp() {
    fn check(nr: usize, mut result: isize, bits: u64, csr: usize, cc: usize) -> isize {
        let (actual_bits, actual_csr, actual_cc): (u64, usize, usize);
        unsafe {
            core::arch::asm!(
                "movgr2fr.d $f0, {bits}",
                "movgr2fcsr $fcsr0, {csr}",
                "movgr2cf $fcc7, {cc}",
                "syscall 0",
                "movfr2gr.d {actual_bits}, $f0",
                "movfcsr2gr {actual_csr}, $fcsr0",
                "movcf2gr {actual_cc}, $fcc7",
                "movgr2fcsr $fcsr0, $zero",
                "movgr2cf $fcc7, $zero",
                bits = in(reg) bits, csr = in(reg) csr, cc = in(reg) cc,
                actual_bits = lateout(reg) actual_bits,
                actual_csr = lateout(reg) actual_csr,
                actual_cc = lateout(reg) actual_cc,
                inlateout("$a0") result,
                in("$a1") 0usize, in("$a2") 0usize, in("$a3") 0usize, in("$a4") 0usize,
                in("$a7") nr, lateout("$f0") _,
                options(nostack),
            );
        }
        require((actual_bits, actual_csr, actual_cc) == (bits, csr, cc), 14);
        result
    }

    let child = check(220, 17, 0x3ff0_0000_0000_0000, 0x100, 1);
    require(child >= 0, 14);
    if child == 0 {
        require(check(124, 0, 0x4000_0000_0000_0000, 0x200, 0) == 0, 14);
        unsafe { _exit(0) }
    }
    require(check(124, 0, 0x4008_0000_0000_0000, 0x300, 1) == 0, 14);
    let mut status = -1;
    require(
        syscall::waitpid(child as c_int, &mut status, 0) == child && status == 0,
        14,
    );
    note(b"fp: LA64 register, fcsr and fcc isolation PASS\n");
}

#[cfg(target_arch = "riscv64")]
fn check_fp() {
    fn check_call(nr: usize, mut result: isize, bits: u64, fcsr: usize) -> isize {
        let (caller_saved, callee_saved, actual_csr): (u64, u64, usize);
        unsafe {
            core::arch::asm!(
                "fmv.d.x ft0, {bits}",
                "fmv.d.x fs0, {inverse}",
                "fscsr {fcsr}",
                "ecall",
                "fmv.x.d {caller_saved}, ft0",
                "fmv.x.d {callee_saved}, fs0",
                "frcsr {actual_csr}",
                "fscsr zero",
                bits = in(reg) bits,
                inverse = in(reg) !bits,
                fcsr = in(reg) fcsr,
                caller_saved = lateout(reg) caller_saved,
                callee_saved = lateout(reg) callee_saved,
                actual_csr = lateout(reg) actual_csr,
                inlateout("a0") result,
                in("a1") 0usize, in("a2") 0usize, in("a3") 0usize, in("a4") 0usize,
                in("a7") nr, lateout("ft0") _, lateout("fs0") _,
                options(nostack),
            );
        }
        require(
            caller_saved == bits && callee_saved == !bits && actual_csr == fcsr,
            14,
        );
        result
    }

    // Both sides of clone must see the original state. Then let each
    // process suspend in a syscall with a different live FP context.
    let child = check_call(220, 17, 0x3ff0_0000_0000_0000, 0x21);
    require(child >= 0, 14);
    if child == 0 {
        require(check_call(124, 0, 0x4000_0000_0000_0000, 0x62) == 0, 14);
        unsafe { _exit(0) }
    }
    require(check_call(124, 0, 0x4008_0000_0000_0000, 0x45) == 0, 14);
    let mut status = -1;
    require(
        syscall::waitpid(child as c_int, &mut status, 0) == child && status == 0,
        14,
    );
    note(b"fp: RV64 register and fcsr isolation PASS\n");
}

#[cfg(target_os = "none")]
fn check_heap() {
    use syscall::*;

    const PAGE: usize = 4096;
    const R: usize = 1;
    const RW: usize = 3;
    const STATUS: c_int = 13;
    let base = mmap_anon(0, 2 * PAGE + 1, 0);
    require(base > 0 && base as usize % PAGE == 0, STATUS);
    let base = base as usize;
    require(
        mmap_anon(base, PAGE, 0) == (base + 3 * PAGE) as isize,
        STATUS,
    );
    let data = (base + PAGE) as *mut u8;
    require(mprotect(base + PAGE, 1, RW) == 0, STATUS);
    require(unsafe { data.read_volatile() } == 0, STATUS);
    unsafe { data.write_volatile(42) };
    require(mprotect(base + PAGE, PAGE, R) == 0, STATUS);
    // The kernel must reject writes to a read-only destination before reading stdin.
    require(unsafe { call(63, 0, data as usize, 1, 0) } == -14, STATUS);
    require(mprotect(base + PAGE, PAGE, 0) == 0, STATUS);
    require(unsafe { write(1, data.cast(), 1) } == -14, STATUS);

    let child = fork();
    require(child >= 0, STATUS);
    if child == 0 {
        require(mprotect(base, 2 * PAGE, RW) == 0, STATUS);
        require(unsafe { (base as *const u8).read_volatile() } == 0, STATUS);
        require(unsafe { data.read_volatile() } == 42, STATUS);
        unsafe {
            data.write_volatile(99);
            _exit(0)
        }
    }
    let mut status = -1;
    require(
        waitpid(child as c_int, &mut status, 0) == child && status == 0,
        STATUS,
    );
    require(unsafe { write(1, data.cast(), 1) } == -14, STATUS);
    require(munmap(base, 1) == 0, STATUS);
    require(mprotect(base, 2 * PAGE, RW) == -12, STATUS);
    require(unsafe { write(1, data.cast(), 1) } == -14, STATUS);
    require(mprotect(base + PAGE, PAGE, R) == 0, STATUS);
    require(unsafe { data.read_volatile() } == 42, STATUS);
    require(munmap(base, 4 * PAGE) == 0, STATUS);
    require(mmap_anon(base, 2 * PAGE, RW) == base as isize, STATUS);
    require(unsafe { data.read_volatile() } == 0, STATUS);
    require(munmap(base, 2 * PAGE) == 0, STATUS);
    note(b"heap: anonymous mmap, protection, fork and munmap PASS\n");
}

#[cfg(target_os = "none")]
fn check_threads() {
    use crate::{pthread::*, syscall::sched_yield};
    use core::{
        ffi::c_void,
        ptr,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static SHARED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn worker(arg: *mut c_void) -> *mut c_void {
        let mut marker = arg as usize;
        unsafe { (&raw mut marker).write_volatile(arg as usize) };
        SHARED.store(pthread_self(), Ordering::Release);
        require(sched_yield() == 0, 13);
        unsafe { (&raw const marker).read_volatile() as *mut c_void }
    }

    let mut tid = 0;
    let mut value = ptr::null_mut();
    require(
        unsafe { pthread_create(&mut tid, ptr::null(), Some(worker), 42 as *mut c_void) } == 0,
        13,
    );
    require(tid != pthread_self(), 13);
    require(
        unsafe { pthread_join(pthread_self(), ptr::null_mut()) } == 35,
        13,
    );
    require(
        unsafe { pthread_join(tid, &mut value) } == 0 && value as usize == 42,
        13,
    );
    require(SHARED.load(Ordering::Acquire) == tid, 13);
    require(unsafe { pthread_join(tid, ptr::null_mut()) } == 3, 13);

    require(
        unsafe { pthread_create(&mut tid, ptr::null(), Some(worker), ptr::null_mut()) } == 0,
        13,
    );
    require(pthread_detach(tid) == 0, 13);
    while SHARED.load(Ordering::Acquire) != tid {
        require(sched_yield() == 0, 13);
    }
    note(b"pthread: shared memory, join and detach PASS\n");
}

#[cfg(target_os = "none")]
fn check_rootfs() -> bool {
    use syscall::*;

    // Confirm /init is in the mounted root, not just in a boot-time registry.
    let init = openat(AT_FDCWD, c"/init", O_RDONLY, 0) as c_int;
    let mut magic = [0; 4];
    if init < 0 || read(init, &mut magic) != 4 || magic != *b"\x7fELF" || close(init) != 0 {
        return false;
    }
    let path = c"/moonlit-fd-check";
    if mkdirat(AT_FDCWD, path, 0o700) != 0 {
        return false;
    }
    let dir = openat(AT_FDCWD, path, O_DIRECTORY, 0) as c_int;
    let name = c"entry";
    let file = openat(dir, name, O_RDWR | O_CREAT | O_EXCL, 0o600) as c_int;
    let other = openat(dir, name, O_RDONLY, 0) as c_int;
    if dir < 0 || file < 0 || other < 0 || unsafe { write(file, b"ok".as_ptr().cast(), 2) } != 2 {
        return false;
    }

    // Separate opens have separate offsets. Unlink must not invalidate them.
    let mut bytes = [0; 2];
    if unlinkat(dir, name, 0) != 0
        || openat(dir, name, O_RDONLY, 0) != -2
        || read(other, &mut bytes) != 2
        || bytes != *b"ok"
        || lseek(file, 0, SEEK_SET) != 0
        || ftruncate(file, 1) != 0
        || read(file, &mut bytes) != 1
        || bytes[0] != b'o'
        || close(file) != 0
        || close(file) != -9
        || close(other) != 0
        || close(dir) != 0
        || unlinkat(AT_FDCWD, path, AT_REMOVEDIR) != 0
    {
        return false;
    }
    let message = b"Rootfs/fd checks PASS\n";
    unsafe { write(1, message.as_ptr().cast(), message.len()) == message.len() as isize }
}

#[cfg(target_os = "none")]
fn check_fork() {
    use syscall::*;

    let path = c"/moonlit-fork-check";
    let fd = openat(AT_FDCWD, path, O_RDWR | O_CREAT | O_EXCL, 0o600) as c_int;
    require(fd >= 0, 4);
    require(unlinkat(AT_FDCWD, path, 0) == 0, 4);
    require(unsafe { write(fd, b"abc".as_ptr().cast(), 3) } == 3, 4);
    require(lseek(fd, 0, SEEK_SET) == 0, 4);

    let mut local = 71usize;
    let first = fork();
    require(first >= 0, 5);
    if first == 0 {
        require(unsafe { (&raw const BSS).read_volatile() == 42 }, 6);
        require(unsafe { (&raw const local).read_volatile() == 71 }, 6);
        unsafe {
            (&raw mut BSS).write_volatile(100);
            (&raw mut local).write_volatile(101);
        }
        let mut byte = [0];
        require(read(fd, &mut byte) == 1 && byte[0] == b'a', 6);
        note(b"fork: first child yielded\n");
        require(sched_yield() == 0, 6);
        require(unsafe { (&raw const BSS).read_volatile() == 100 }, 6);
        require(unsafe { (&raw const local).read_volatile() == 101 }, 6);
        require(close(fd) == 0, 6);
        note(b"fork: first child resumed\n");
        unsafe { _exit(0) }
    }
    wait_offset(fd, 1);

    let second = fork();
    require(second >= 0, 5);
    if second == 0 {
        require(unsafe { (&raw const BSS).read_volatile() == 42 }, 7);
        require(unsafe { (&raw const local).read_volatile() == 71 }, 7);
        let mut byte = [0];
        require(
            read(fd, &mut byte) == 1 && byte[0] == b'b' && close(fd) == 0,
            7,
        );
        note(b"fork: second child exited\n");
        unsafe { _exit(0) }
    }

    require(first > 0 && second > first, 8);
    unsafe {
        (&raw mut BSS).write_volatile(80);
        (&raw mut local).write_volatile(81);
    }
    note(b"fork: parent yielded\n");
    require(sched_yield() == 0, 8);
    require(unsafe { (&raw const BSS).read_volatile() == 80 }, 8);
    require(unsafe { (&raw const local).read_volatile() == 81 }, 8);
    wait_offset(fd, 2);
    let mut byte = [0];
    require(
        read(fd, &mut byte) == 1 && byte[0] == b'c' && close(fd) == 0,
        8,
    );
    let mut status = -1;
    require(
        waitpid(first as c_int, &mut status, 0) == first && status == 0,
        8,
    );
    require(
        waitpid(second as c_int, &mut status, 0) == second && status == 0,
        8,
    );
    note(b"fork: parent resumed\n");
}

#[cfg(target_os = "none")]
fn wait_offset(fd: c_int, expected: isize) {
    // Order shared-offset assertions explicitly rather than relying on when
    // a timer tick happens relative to fork, yield or exit.
    for _ in 0..64 {
        let offset = syscall::lseek(fd, 0, syscall::SEEK_CUR);
        if offset == expected {
            return;
        }
        require(
            offset >= 0 && offset < expected && syscall::sched_yield() == 0,
            8,
        );
    }
    require(false, 8);
}

#[cfg(target_os = "none")]
fn check_exec() -> ! {
    use syscall::*;

    let path = c"/init";
    let keep = openat(AT_FDCWD, path, O_RDONLY, 0) as c_int;
    let close_me = openat(AT_FDCWD, path, O_RDONLY | O_CLOEXEC, 0) as c_int;
    require(keep == 3 && close_me == 4, 10);
    let argv = [
        c"moonlit-init".as_ptr(),
        c"exec-check".as_ptr(),
        core::ptr::null(),
    ];
    let envp = [c"MOONLIT_EXEC=ok".as_ptr(), core::ptr::null()];
    let args = argv.as_ptr();
    let env = envp.as_ptr();
    require(unsafe { execve(c"/missing-exec", args, env) } == -2, 10);
    require(unsafe { execve(path, 1 as *const _, env) } == -14, 10);

    let bad = c"/not-an-elf";
    let fd = openat(AT_FDCWD, bad, O_RDWR | O_CREAT | O_EXCL, 0) as c_int;
    require(fd >= 0 && close(fd) == 0, 10);
    require(unsafe { execve(bad, args, env) } == -8, 10);
    require(unlinkat(AT_FDCWD, bad, 0) == 0, 10);
    let mut byte = [0];
    require(read(keep, &mut byte) == 1 && byte[0] == 0x7f, 10);
    require(read(close_me, &mut byte) == 1 && byte[0] == 0x7f, 10);
    require(unsafe { (&raw const BSS).read_volatile() } == 80, 10);
    note(b"exec: failed calls preserved the image and fds\n");
    unsafe {
        execve(path, args, env);
        _exit(11);
    }
}

#[cfg(target_os = "none")]
fn check_exec_entry(stack: *const usize) -> ! {
    use syscall::*;

    require(stack as usize & 15 == 0, 12);
    let words = unsafe { core::slice::from_raw_parts(stack, 6) };
    require(words[0] == 2 && words[3] == 0 && words[5] == 0, 12);
    for (index, expected) in [
        (1, c"moonlit-init"),
        (2, c"exec-check"),
        (4, c"MOONLIT_EXEC=ok"),
    ] {
        check_cstring(words[index], expected);
    }
    check_auxv(unsafe { stack.add(words.len()) });
    require(unsafe { (&raw const BSS).read_volatile() } == 0, 12);
    let mut magic = [0; 3];
    require(read(3, &mut magic) == 3 && magic == *b"ELF", 12);
    require(read(4, &mut magic) == -9 && close(3) == 0, 12);
    note(b"exec: new image, argv/envp, auxv, TLS and CLOEXEC PASS\n");
    hello()
}

#[cfg(target_os = "none")]
fn check_cstring(addr: usize, expected: &core::ffi::CStr) {
    let bytes = expected.to_bytes_with_nul();
    let actual = unsafe { core::slice::from_raw_parts(addr as *const u8, bytes.len()) };
    require(actual == bytes, 12);
}

#[cfg(target_os = "none")]
fn check_auxv(mut auxv: *const usize) {
    const REQUIRED: u32 =
        (1 << 0) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 9) | (1 << 31);
    let (mut phdr, mut phent, mut phnum) = (0, 0, 0);
    let mut tags = 0u32;
    for _ in 0..16 {
        let (tag, value) = unsafe { (auxv.read(), auxv.add(1).read()) };
        tags |= 1u32.checked_shl(tag as u32).unwrap_or(0);
        match tag {
            0 => break,
            3 => phdr = value,
            4 => phent = value,
            5 => phnum = value,
            6 => require(value == 4096, 12),
            7 => require(value == 0, 12),
            9 => require(value == _start as *const () as usize, 12),
            31 => check_cstring(value, c"/init"),
            _ => (),
        }
        auxv = unsafe { auxv.add(2) };
    }
    require(tags & REQUIRED == REQUIRED, 12);
    require(phdr != 0 && phent == 56 && (1..=64).contains(&phnum), 12);
    for index in 0..phnum {
        let header = (phdr + index * phent) as *const u8;
        if unsafe { header.cast::<u32>().read_unaligned() } != 7 {
            continue;
        }
        let word = |offset| unsafe { header.add(offset).cast::<usize>().read_unaligned() };
        require(word(32) == 3 && word(40) == 32 && word(48) == 16, 12);
        let template = unsafe { core::slice::from_raw_parts(word(16) as *const u8, 3) };
        require(template == b"TLS", 12);
        return;
    }
    require(false, 12);
}

#[cfg(target_os = "none")]
fn note(message: &[u8]) {
    syscall::print(message);
}

#[cfg(target_os = "none")]
fn require(condition: bool, status: c_int) {
    if !condition {
        unsafe { _exit(status) }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    unsafe { _exit(1) }
}
