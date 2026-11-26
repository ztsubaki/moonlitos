//! User syscall ABI. The scheduler and descriptor table do not dispatch syscall numbers.

use crate::{
    mm::PAGE_SIZE,
    paging::{MapFlags, PagingError},
};

use super::{
    A0, A7, SCHEDULER, Scheduler, Stop, TrapFrame, create_thread, detach_thread, execve, fork,
    fs_calls, io, job, join_thread, signal_runtime, suspend, system, wait4,
};

const SYS_FCNTL: usize = 25;
const SYS_WAIT4: usize = 260;
const SYS_CLONE: usize = 220;
const SYS_EXECVE: usize = 221;
const SYS_SCHED_YIELD: usize = 124;
const SYS_MUNMAP: usize = 215;
const SYS_MMAP: usize = 222;
const SYS_MPROTECT: usize = 226;
const SYS_EXIT: usize = 93;
const SYS_EXIT_GROUP: usize = 94;
const SYS_THREAD_CREATE: usize = 0x1000;
const SYS_THREAD_EXIT: usize = 0x1001;
const SYS_THREAD_JOIN: usize = 0x1002;
const SYS_THREAD_DETACH: usize = 0x1003;
const SYS_GETTID: usize = 178;

pub(super) fn dispatch(frame: &mut TrapFrame) {
    // Ordinary syscalls resume immediately after the trap instruction.
    frame.pc += 4;
    let args @ [arg0, arg1, arg2, arg3, arg4, arg5] = frame.gpr[A0..A0 + 6].try_into().unwrap();
    let result = match frame.gpr[A7] {
        SYS_EXIT_GROUP | SYS_EXIT | SYS_THREAD_EXIT => {
            let reason = match frame.gpr[A7] {
                SYS_EXIT_GROUP => Stop::Exit(arg0 as i32),
                SYS_EXIT => Stop::ExitThread {
                    value: 0,
                    status: arg0 as i32,
                },
                _ => Stop::ExitThread {
                    value: arg0,
                    status: 0,
                },
            };
            suspend(reason).expect("exit cannot block");
            unreachable!("exited task resumed");
        }
        SYS_THREAD_CREATE => create_thread(frame),
        SYS_THREAD_JOIN => join_thread(arg0, arg1),
        SYS_THREAD_DETACH => detach_thread(arg0),
        SYS_GETTID => SCHEDULER.lock().current.as_ref().unwrap().tid,
        96 => {
            let mut scheduler = SCHEDULER.lock();
            let task = scheduler.current.as_mut().unwrap();
            task.clear_tid = arg0;
            task.tid
        }
        129..=132 | 134..=136 => result(signal_runtime::call(
            frame.gpr[A7],
            [arg0, arg1, arg2, arg3],
            frame,
        )),
        139 => {
            signal_runtime::sigreturn(frame);
            return;
        }
        154..=157 | 172 | 173 => result(job::call(frame.gpr[A7], arg0 as i32, arg1 as i32)),
        174..=177 => 0, // All tasks currently share root credentials.
        SYS_CLONE => fork(frame),
        SYS_EXECVE => match execve(frame) {
            Ok(()) => return,
            Err(error) => (-error) as usize,
        },
        SYS_SCHED_YIELD => {
            suspend(Stop::Yield).expect("yield cannot block");
            0
        }
        29 => result(io::ioctl(arg0 as i32, arg1, arg2)),
        63..=66 => result(io::transfer(frame.gpr[A7], arg0 as i32, arg1, arg2)),
        73 => result(io::ppoll(arg0, arg1, arg2, arg3, arg4)),
        SYS_WAIT4 => wait4(arg0 as i32, arg1, arg2, arg3),
        SYS_MMAP | SYS_MUNMAP | SYS_MPROTECT => {
            result(heap_call(frame.gpr[A7], arg0, arg1, arg2, arg3, arg5))
        }
        SYS_FCNTL => {
            let mut scheduler = SCHEDULER.lock();
            let Scheduler {
                current,
                processes,
                input,
                ..
            } = &mut *scheduler;
            let task = processes[current.as_ref().unwrap().process]
                .as_mut()
                .unwrap();
            result(task.files.fcntl(input, arg0 as i32, arg1, arg2))
        }
        nr @ (17
        | 23
        | 24
        | 34..=36
        | 46
        | 48..=50
        | 56
        | 57
        | 59
        | 61
        | 62
        | 78..=80
        | 166
        | 291
        | 439) => result(fs_calls::call(nr, args)),
        nr => result(system::dispatch(nr, args).unwrap_or(Err(38))),
    };
    frame.gpr[A0] = result;
}

fn result(value: Result<usize, isize>) -> usize {
    value.unwrap_or_else(|error| (-error) as usize)
}

fn heap_call(
    nr: usize,
    addr: usize,
    len: usize,
    prot: usize,
    flags: usize,
    offset: usize,
) -> Result<usize, isize> {
    const PROT_READ: usize = 1;
    const PROT_WRITE: usize = 2;
    const PROT_EXEC: usize = 4;
    const MAP_PRIVATE: usize = 0x02;
    const MAP_ANONYMOUS: usize = 0x20;
    const ENOMEM: isize = 12;
    const EACCES: isize = 13;
    const EINVAL: isize = 22;

    let protection = if nr == SYS_MUNMAP {
        MapFlags(0)
    } else {
        if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
            return Err(EINVAL);
        }
        if prot & PROT_EXEC != 0 {
            return Err(EACCES); // The heap is never executable.
        }
        // RISC-V cannot represent write-only leaves. Linux permits read access too.
        if prot & PROT_WRITE != 0 {
            MapFlags::READ | MapFlags::WRITE
        } else if prot & PROT_READ != 0 {
            MapFlags::READ
        } else {
            MapFlags(0)
        }
    };
    let mut scheduler = SCHEDULER.lock();
    let memory = &mut scheduler.current_process().memory;
    match nr {
        SYS_MMAP => {
            // Linux ignores fd for anonymous mappings but still requires a page-aligned offset.
            if flags != (MAP_PRIVATE | MAP_ANONYMOUS) || offset % PAGE_SIZE != 0 {
                return Err(EINVAL);
            }
            memory.map_heap(addr, len, protection)
        }
        SYS_MPROTECT => memory.protect_heap(addr, len, protection).map(|()| 0),
        SYS_MUNMAP => memory.unmap_heap(addr, len).map(|()| 0),
        _ => unreachable!(),
    }
    .map_err(|error| match error {
        PagingError::OutOfMemory | PagingError::NotMapped => ENOMEM,
        _ => EINVAL,
    })
}
