//! Linux LP64 clock and system ABI, backed by the boot clock and scheduler.

use core::mem::{size_of, size_of_val};
use spin::Mutex;

use crate::{
    hal::clock::{self, SECOND},
    mm::{self, user::UserMemory},
};

use super::{SCHEDULER, Scheduler, Stop, Wait, interrupted, suspend, write_user};

pub(super) use crate::hal::clock::monotonic_ns;

const EINTR: isize = 4;
const EFAULT: isize = 14;
const EINVAL: isize = 22;
const ENOTSUP: isize = 95;
const OVERFLOW: isize = 75;
pub(super) const USER_HZ: u64 = 100;
pub(super) const LOAD_SHIFT: u32 = 16;

pub(super) const SYSNAME: &str = "Linux";
pub(super) const NODENAME: &str = "moonlitos";
pub(super) const RELEASE: &str = env!("CARGO_PKG_VERSION");
pub(super) const VERSION: &str = "#1 MoonlitOS";
pub(super) const MACHINE: &str = if cfg!(target_arch = "riscv64") {
    "riscv64"
} else {
    "loongarch64"
};

pub(super) fn ticks(ns: u64) -> u64 {
    ns / (SECOND / USER_HZ)
}

#[derive(Clone, Copy, Default)]
pub(super) struct CpuTimes {
    pub(super) user: u64,
    pub(super) system: u64,
}

impl CpuTimes {
    const ZERO: Self = Self { user: 0, system: 0 };

    fn sum(self, other: Self) -> Self {
        Self {
            user: self.user.saturating_add(other.user),
            system: self.system.saturating_add(other.system),
        }
    }

    fn elapsed(self) -> u64 {
        self.user.saturating_add(self.system)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ProcessInfo {
    comm: [u8; 16],
    pub(super) start_ns: u64,
    pub(super) own: CpuTimes,
    pub(super) children: CpuTimes,
}

impl ProcessInfo {
    pub(super) fn new(name: &str) -> Self {
        let mut info = Self {
            comm: [0; 16],
            start_ns: monotonic_ns(),
            own: CpuTimes::ZERO,
            children: CpuTimes::ZERO,
        };
        info.set_name(name);
        info
    }

    pub(super) fn from_fork(parent: Self) -> Self {
        Self::new(parent.name())
    }

    pub(super) fn set_name(&mut self, name: &str) {
        let mut len = name.len().min(self.comm.len() - 1);
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        self.comm = [0; 16];
        for (dst, byte) in self
            .comm
            .iter_mut()
            .zip(name.as_bytes()[..len].iter().copied())
        {
            *dst = if matches!(byte, b'\0' | b'\n' | b'\r' | b'\t') {
                b'?'
            } else {
                byte
            };
        }
    }

    pub(super) fn name(&self) -> &str {
        let len = self
            .comm
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.comm.len());
        core::str::from_utf8(&self.comm[..len]).unwrap()
    }

    pub(super) fn total_times(&self) -> CpuTimes {
        self.own.sum(self.children)
    }

    pub(super) fn reap(&mut self, times: CpuTimes) {
        self.children = self.children.sum(times);
    }
}

#[derive(Clone, Copy)]
enum Mode {
    User,
    Kernel,
    Idle,
}

struct Accounting {
    running: Option<(Mode, u64)>,
    idle_ns: u64,
    user_ns: u64,
    load: [u64; 3],
    load_sample_ns: u64,
    switches: u64,
    created: u64,
}

static ACCOUNTING: Mutex<Accounting> = Mutex::new(Accounting {
    running: None,
    user_ns: 0,
    idle_ns: 0,
    load: [0; 3],
    load_sample_ns: 0,
    switches: 0,
    created: 0,
});

impl Accounting {
    fn update_load(&mut self, now: u64, runnable: usize) {
        let interval = 5 * SECOND;
        let elapsed = (now - self.load_sample_ns) / interval;
        if elapsed == 0 {
            return;
        }
        self.load_sample_ns += elapsed * interval;
        // 16.16 scheduler load, EMA coefficients for 1, 5 and 15 minutes.
        let active = (runnable as u64) << LOAD_SHIFT;
        for (avg, decay) in self.load.iter_mut().zip([60_298, 64_453, 65_173]) {
            let retain = fixed_pow(decay, elapsed);
            *avg = ((u128::from(*avg) * u128::from(retain)
                + u128::from(active) * u128::from((1 << LOAD_SHIFT) - retain))
                >> LOAD_SHIFT) as u64;
        }
    }

    fn settle_task(&mut self, scheduler: &mut Scheduler, now: u64) {
        let Some((mode, since)) = self.running.take() else {
            return;
        };
        let elapsed = now - since;
        let delta = match mode {
            Mode::User => CpuTimes {
                user: elapsed,
                system: 0,
            },
            Mode::Kernel => CpuTimes {
                user: 0,
                system: elapsed,
            },
            Mode::Idle => unreachable!("idle must be settled before scheduling a task"),
        };
        self.user_ns += delta.user;
        let thread = scheduler
            .current
            .as_mut()
            .expect("accounting without a current task");
        thread.cpu_times = thread.cpu_times.sum(delta);
        let process = scheduler.processes[thread.process].as_mut().unwrap();
        process.info.own = process.info.own.sum(delta);
    }
}

fn fixed_pow(mut factor: u64, mut n: u64) -> u64 {
    let mut value = 1 << LOAD_SHIFT;
    while n != 0 {
        if n & 1 != 0 {
            value = value * factor >> LOAD_SHIFT;
        }
        factor = factor * factor >> LOAD_SHIFT;
        n >>= 1;
    }
    value
}

fn runnable(scheduler: &Scheduler) -> usize {
    scheduler
        .ready
        .users
        .iter()
        .chain(scheduler.current.iter())
        .filter(|thread| {
            scheduler.processes[thread.process]
                .as_ref()
                .is_some_and(|process| !process.stopped)
        })
        .count()
}

/// Lock order: scheduler before accounting. Hooks execute on the only core
/// with interrupts masked, apart from the body of the idle thread itself.
pub(super) fn enter_task(scheduler: &mut Scheduler) {
    let mut accounting = ACCOUNTING.lock();
    let now = monotonic_ns();
    if now - accounting.load_sample_ns >= 5 * SECOND {
        accounting.update_load(now, runnable(scheduler));
    }
    accounting.switches += 1;
    accounting.running = Some((Mode::Kernel, now));
}

pub(super) fn enter_kernel(scheduler: &mut Scheduler) {
    let mut accounting = ACCOUNTING.lock();
    let now = monotonic_ns();
    accounting.settle_task(scheduler, now);
    accounting.running = Some((Mode::Kernel, now));
}

#[unsafe(no_mangle)]
extern "C" fn batch_account_user() {
    let mut scheduler = SCHEDULER.lock();
    let mut accounting = ACCOUNTING.lock();
    let now = monotonic_ns();
    accounting.settle_task(&mut scheduler, now);
    accounting.running = Some((Mode::User, now));
}

pub(super) fn leave_task(scheduler: &mut Scheduler) {
    ACCOUNTING.lock().settle_task(scheduler, monotonic_ns());
}

pub(super) fn enter_idle() {
    let mut accounting = ACCOUNTING.lock();
    let now = monotonic_ns();
    accounting.update_load(now, 0);
    accounting.switches += 1;
    accounting.running = Some((Mode::Idle, now));
}

pub(super) fn leave_idle() {
    let mut accounting = ACCOUNTING.lock();
    if let Some((Mode::Idle, since)) = accounting.running.take() {
        accounting.idle_ns += monotonic_ns() - since;
    }
}

pub(super) fn task_created() {
    ACCOUNTING.lock().created += 1;
}

pub(super) struct Stats {
    pub(super) uptime_ns: u64,
    pub(super) idle_ns: u64,
    pub(super) cpu: CpuTimes,
    pub(super) load: [u64; 3],
    pub(super) threads: usize,
    pub(super) runnable: usize,
    pub(super) switches: u64,
    pub(super) created: u64,
    pub(super) last_pid: usize,
}

pub(super) fn stats(scheduler: &Scheduler) -> Stats {
    let accounting = ACCOUNTING.lock();
    let now = monotonic_ns();
    let mut idle_ns = accounting.idle_ns;
    let mut user_ns = accounting.user_ns;
    if let Some((mode, since)) = accounting.running {
        match mode {
            Mode::User => user_ns += now - since,
            Mode::Kernel => (),
            Mode::Idle => idle_ns += now - since,
        }
    }
    // Unattributed boot and scheduler work is system CPU, not idle time.
    let cpu = CpuTimes {
        user: user_ns,
        system: now.saturating_sub(user_ns).saturating_sub(idle_ns),
    };
    let threads = scheduler
        .processes
        .iter()
        .flatten()
        .map(|pcb| {
            pcb.live_threads
                + pcb
                    .children
                    .iter()
                    .filter(|child| child.exit_status.is_some())
                    .count()
        })
        .sum();
    Stats {
        uptime_ns: now,
        idle_ns,
        cpu,
        load: accounting.load,
        threads,
        runnable: runnable(scheduler),
        switches: accounting.switches,
        created: accounting.created,
        last_pid: scheduler.next_pid.saturating_sub(1),
    }
}

const CLOCK_REALTIME: i32 = 0;
const CLOCK_MONOTONIC: i32 = 1;
const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
const CLOCK_MONOTONIC_RAW: i32 = 4;
const CLOCK_REALTIME_COARSE: i32 = 5;
const CLOCK_MONOTONIC_COARSE: i32 = 6;
const CLOCK_BOOTTIME: i32 = 7;
const COARSE_NS: u64 = SECOND / USER_HZ;

fn clock_value(id: i32) -> Result<i128, isize> {
    Ok(match id {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE => clock::realtime_ns().ok_or(ENOTSUP)?,
        CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE | CLOCK_BOOTTIME => {
            i128::from(monotonic_ns())
        }
        CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID => {
            let mut scheduler = SCHEDULER.lock();
            i128::from(cpu_times(&mut scheduler, id == CLOCK_THREAD_CPUTIME_ID).elapsed())
        }
        _ => return Err(EINVAL),
    })
}

fn cpu_times(scheduler: &mut Scheduler, thread: bool) -> CpuTimes {
    let accounting = ACCOUNTING.lock();
    let mut times = if thread {
        scheduler.current.as_ref().unwrap().cpu_times
    } else {
        scheduler.current_process().info.own
    };
    if let Some((Mode::Kernel, since)) = accounting.running {
        times.system += monotonic_ns() - since;
    }
    times
}

fn parts(ns: i128) -> Result<(i64, i64), isize> {
    let denominator = i128::from(SECOND);
    Ok((
        i64::try_from(ns.div_euclid(denominator)).map_err(|_| OVERFLOW)?,
        ns.rem_euclid(denominator) as i64,
    ))
}

fn write_words(memory: &mut UserMemory, addr: usize, words: &[i64]) -> bool {
    // All callers pass statically bounded arrays of native-endian integers.
    write_user(memory, addr, unsafe {
        core::slice::from_raw_parts(words.as_ptr().cast::<u8>(), size_of_val(words))
    })
}

fn copy_out(addr: usize, words: &[i64]) -> Result<usize, isize> {
    write_words(&mut SCHEDULER.lock().current_process().memory, addr, words)
        .then_some(0)
        .ok_or(EFAULT)
}

fn clock_gettime(id: i32, addr: usize) -> Result<usize, isize> {
    let mut ns = clock_value(id)?;
    if matches!(id, CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE) {
        ns -= ns.rem_euclid(i128::from(COARSE_NS));
    }
    let (sec, nsec) = parts(ns)?;
    copy_out(addr, &[sec, nsec])
}

fn clock_getres(id: i32, addr: usize) -> Result<usize, isize> {
    let ns = match id {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE if clock::boot_realtime_ns().is_none() => {
            return Err(ENOTSUP);
        }
        CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE => COARSE_NS,
        CLOCK_REALTIME
        | CLOCK_MONOTONIC
        | CLOCK_MONOTONIC_RAW
        | CLOCK_BOOTTIME
        | CLOCK_PROCESS_CPUTIME_ID
        | CLOCK_THREAD_CPUTIME_ID => clock::resolution_ns(),
        _ => return Err(EINVAL),
    };
    if addr == 0 {
        Ok(0)
    } else {
        copy_out(addr, &[(ns / SECOND) as i64, (ns % SECOND) as i64])
    }
}

fn gettimeofday(tv: usize, tz: usize) -> Result<usize, isize> {
    let time = if tv != 0 {
        Some(parts(clock::realtime_ns().ok_or(ENOTSUP)?)?)
    } else {
        None
    };
    let mut scheduler = SCHEDULER.lock();
    let memory = &mut scheduler.current_process().memory;
    if let Some((sec, ns)) = time
        && !write_words(memory, tv, &[sec, ns / 1_000])
    {
        return Err(EFAULT);
    }
    if tz != 0 && !write_user(memory, tz, &[0; 8]) {
        return Err(EFAULT);
    }
    Ok(0)
}

fn read_timespec(addr: usize) -> Result<u128, isize> {
    let mut bytes = [0; 16];
    let mut scheduler = SCHEDULER.lock();
    let memory = &scheduler.current_process().memory;
    let mut copied = 0;
    while copied < bytes.len() {
        let at = addr.checked_add(copied).ok_or(EFAULT)?;
        let chunk = memory.readable_chunk(at).ok_or(EFAULT)?;
        let len = chunk.len().min(bytes.len() - copied);
        bytes[copied..copied + len].copy_from_slice(&chunk[..len]);
        copied += len;
    }
    let sec = i64::from_ne_bytes(bytes[..8].try_into().unwrap());
    let ns = i64::from_ne_bytes(bytes[8..].try_into().unwrap());
    if sec < 0 || !(0..SECOND as i64).contains(&ns) {
        return Err(EINVAL);
    }
    Ok(sec as u128 * u128::from(SECOND) + ns as u128)
}

fn nanosleep(id: i32, flags: usize, request: usize, remainder: usize) -> Result<usize, isize> {
    if flags & !1 != 0 || !matches!(id, CLOCK_REALTIME | CLOCK_MONOTONIC | CLOCK_BOOTTIME) {
        return Err(EINVAL);
    }
    let request = read_timespec(request)?;
    let deadline = match (id, flags) {
        (_, 0) => request.saturating_add(u128::from(monotonic_ns())),
        (CLOCK_REALTIME, _) => {
            let epoch = clock::boot_realtime_ns().ok_or(ENOTSUP)?;
            (request as i128 - epoch).max(0) as u128
        }
        _ => request,
    }
    .min(u128::from(u64::MAX)) as u64;
    loop {
        let now = monotonic_ns();
        if now >= deadline {
            return Ok(0);
        }
        if interrupted() {
            if remainder != 0 && flags == 0 {
                let (sec, ns) = parts(i128::from(deadline - now))?;
                copy_out(remainder, &[sec, ns])?;
            }
            return Err(EINTR);
        }
        suspend(Stop::Block(Wait::Sleep(deadline))).map_err(|error| -(error as isize))?;
    }
}

fn times(addr: usize) -> Result<usize, isize> {
    let mut scheduler = SCHEDULER.lock();
    let own = cpu_times(&mut scheduler, false);
    let process = scheduler.current_process();
    let children = process.info.children;
    if addr != 0
        && !write_words(
            &mut process.memory,
            addr,
            &[
                ticks(own.user) as i64,
                ticks(own.system) as i64,
                ticks(children.user) as i64,
                ticks(children.system) as i64,
            ],
        )
    {
        return Err(EFAULT);
    }
    Ok(ticks(monotonic_ns()) as usize)
}

pub(super) fn write_rusage(memory: &mut UserMemory, addr: usize, times: CpuTimes) -> bool {
    let mut fields = [0; 18]; // two struct timeval, then fourteen long counters
    for (index, ns) in [(0, times.user), (2, times.system)] {
        fields[index] = (ns / SECOND) as i64;
        fields[index + 1] = (ns % SECOND / 1_000) as i64;
    }
    write_words(memory, addr, &fields)
}

fn getrusage(who: i32, addr: usize) -> Result<usize, isize> {
    let mut scheduler = SCHEDULER.lock();
    let times = match who {
        -1 => scheduler.current_process().info.children,
        0 | 1 => cpu_times(&mut scheduler, who == 1),
        _ => return Err(EINVAL),
    };
    write_rusage(&mut scheduler.current_process().memory, addr, times)
        .then_some(0)
        .ok_or(EFAULT)
}

#[repr(C)]
struct UtsName {
    fields: [[u8; 65]; 6],
}

#[repr(C)]
struct SysInfo {
    uptime: i64,
    loads: [u64; 3],
    totalram: u64,
    freeram: u64,
    sharedram: u64,
    bufferram: u64,
    totalswap: u64,
    freeswap: u64,
    procs: u16,
    pad: [u8; 6],
    totalhigh: u64,
    freehigh: u64,
    mem_unit: u32,
    end_pad: [u8; 4],
}

const _: () = {
    assert!(size_of::<UtsName>() == 390);
    assert!(size_of::<SysInfo>() == 112);
    assert!(core::mem::offset_of!(SysInfo, totalhigh) == 88);
    assert!(core::mem::offset_of!(SysInfo, mem_unit) == 104);
};

fn uname(addr: usize) -> Result<usize, isize> {
    let mut uts = UtsName {
        fields: [[0; 65]; 6],
    };
    for (field, text) in uts
        .fields
        .iter_mut()
        .zip([SYSNAME, NODENAME, RELEASE, VERSION, MACHINE, "(none)"])
    {
        assert!(text.len() < field.len());
        field[..text.len()].copy_from_slice(text.as_bytes());
    }
    write_user(
        &mut SCHEDULER.lock().current_process().memory,
        addr,
        uts.fields.as_flattened(),
    )
    .then_some(0)
    .ok_or(EFAULT)
}

fn sysinfo(addr: usize) -> Result<usize, isize> {
    let mut scheduler = SCHEDULER.lock();
    let stats = stats(&scheduler);
    let (total, free) = mm::memory_bytes();
    let info = SysInfo {
        uptime: stats.uptime_ns.div_ceil(SECOND) as i64,
        loads: stats.load,
        totalram: total as u64,
        freeram: free as u64,
        sharedram: 0,
        bufferram: 0,
        totalswap: 0,
        freeswap: 0,
        procs: stats.threads.min(u16::MAX as usize) as u16,
        pad: [0; 6],
        totalhigh: 0,
        freehigh: 0,
        mem_unit: 1,
        end_pad: [0; 4],
    };
    // repr(C), explicit interior and tail padding, all bytes initialized.
    let bytes = unsafe {
        core::slice::from_raw_parts((&raw const info).cast::<u8>(), size_of::<SysInfo>())
    };
    write_user(&mut scheduler.current_process().memory, addr, bytes)
        .then_some(0)
        .ok_or(EFAULT)
}

/// Linux asm-generic numbers (both RV64 and LA64 use the LP64 time ABI).
pub(super) fn dispatch(nr: usize, args: [usize; 6]) -> Option<Result<usize, isize>> {
    let [a, b, c, d, _, _] = args;
    Some(match nr {
        101 => nanosleep(CLOCK_MONOTONIC, 0, a, b),
        113 => clock_gettime(a as i32, b),
        114 => clock_getres(a as i32, b),
        115 => nanosleep(a as i32, b, c, d),
        153 => times(a),
        160 => uname(a),
        165 => getrusage(a as i32, b),
        169 => gettimeofday(a, b),
        179 => sysinfo(a),
        _ => return None,
    })
}
