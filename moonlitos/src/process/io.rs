//! Descriptor waits, Linux pollfd arrays and console ioctl dispatch.

use super::{
    Pcb, SCHEDULER, Scheduler, Stop, Wait, console::ConsoleInput, interrupted, read_user, signal,
    suspend, system, tty, write_user,
};
use crate::paging::MapFlags;

type Result = core::result::Result<usize, isize>;
const EFAULT: isize = 14;
const EINTR: isize = 4;
const EINVAL: isize = 22;
const POLLFD: usize = 8;

#[derive(Clone, Copy)]
pub(super) struct WaitIo {
    fd: i32,
    addr: usize,
    len: usize,
    write: bool,
    vectored: bool,
    timing: tty::ReadWait,
}

impl WaitIo {
    pub(super) fn ready(self, pcb: &mut Pcb, input: &mut ConsoleInput) -> bool {
        if self.write {
            pcb.files.write_wait_ready(
                input,
                &pcb.memory,
                self.fd,
                self.addr,
                self.len,
                self.vectored,
            )
        } else {
            pcb.files.read_wait_ready(
                input,
                &pcb.memory,
                self.fd,
                self.addr,
                self.len,
                self.vectored,
                self.timing,
            )
        }
    }
}

pub(super) fn transfer(nr: usize, fd: i32, addr: usize, len: usize) -> Result {
    let wait = WaitIo {
        fd,
        addr,
        len,
        write: nr == 64 || nr == 66,
        vectored: nr >= 65,
        timing: tty::ReadWait::new(),
    };
    let mut done = 0;
    loop {
        let result = {
            let mut scheduler = SCHEDULER.lock();
            let Scheduler {
                current,
                processes,
                input,
                ..
            } = &mut *scheduler;
            let pcb = processes[current.as_ref().unwrap().process]
                .as_mut()
                .unwrap();
            if wait.write {
                pcb.files
                    .write_progress(&pcb.memory, input, fd, addr, len, wait.vectored, done)
            } else {
                let result = if wait.vectored {
                    pcb.files
                        .readv(&mut pcb.memory, input, fd, addr, len, wait.timing)
                } else {
                    pcb.files
                        .read(&mut pcb.memory, input, fd, addr, len, wait.timing)
                };
                result.map(|value| value.map(|n| (n, false)))
            }
        };
        match result {
            Ok(Some((n, more))) => {
                done += n;
                if !more {
                    return Ok(done);
                }
            }
            Err(error) => {
                if error == 32 {
                    SCHEDULER.lock().broken_pipe();
                }
                return if done == 0 { Err(error) } else { Ok(done) };
            }
            Ok(None) => (),
        }
        if interrupted() {
            return if done == 0 { Err(EINTR) } else { Ok(done) };
        }
        if let Err(err) = suspend(Stop::Block(Wait::Io(wait))) {
            return if done == 0 {
                Err(-(err as isize))
            } else {
                Ok(done)
            };
        }
    }
}

pub(super) fn ioctl(fd: i32, request: usize, arg: usize) -> Result {
    let mut scheduler = SCHEDULER.lock();
    if !scheduler.current_process().files.is_tty(fd)? {
        return Err(25);
    }
    let session = if request == 0x5410 {
        // TIOCSPGRP
        let mut bytes = [0; 4];
        if !read_user(&scheduler.current_process().memory, arg, &mut bytes) {
            return Err(EFAULT);
        }
        let group = i32::from_ne_bytes(bytes) as usize;
        scheduler
            .processes
            .iter()
            .flatten()
            .find(|pcb| pcb.pgid == group)
            .map(|pcb| pcb.sid)
    } else {
        None
    };
    let Scheduler {
        input,
        processes,
        current,
        ..
    } = &mut *scheduler;
    let pcb = processes[current.as_ref().unwrap().process]
        .as_mut()
        .unwrap();
    input.ioctl(
        &mut pcb.memory,
        request,
        arg,
        tty::Caller {
            pid: pcb.pid,
            pgid: pcb.pgid,
            sid: pcb.sid,
        },
        |_| session,
    )
}

#[derive(Clone, Copy)]
pub(super) struct PollWait {
    addr: usize,
    count: usize,
    deadline: Option<u64>,
}

impl PollWait {
    pub(super) fn ready(self, pcb: &mut Pcb, input: &mut ConsoleInput) -> bool {
        self.expired() || (0..self.count).any(|i| self.events(pcb, input, i) != Ok(0))
    }

    fn expired(self) -> bool {
        self.deadline
            .is_some_and(|deadline| system::monotonic_ns() >= deadline)
    }

    fn events(
        self,
        pcb: &mut Pcb,
        input: &mut ConsoleInput,
        i: usize,
    ) -> core::result::Result<u16, isize> {
        let mut data = [0; POLLFD];
        if !read_user(&pcb.memory, self.addr + i * POLLFD, &mut data) {
            return Err(EFAULT);
        }
        let fd = i32::from_ne_bytes(data[..4].try_into().unwrap());
        Ok(if fd < 0 {
            0
        } else {
            pcb.files
                .ready(input, fd, u16::from_ne_bytes([data[4], data[5]]))
        })
    }

    fn scan(self, pcb: &mut Pcb, input: &mut ConsoleInput) -> Result {
        if !pcb.memory.permits(
            self.addr,
            self.count * POLLFD,
            MapFlags::READ | MapFlags::WRITE,
        ) {
            return Err(EFAULT);
        }
        let mut count = 0;
        for i in 0..self.count {
            let events = self.events(pcb, input, i)?;
            count += usize::from(events != 0);
            if !write_user(
                &mut pcb.memory,
                self.addr + i * POLLFD + 6,
                &events.to_ne_bytes(),
            ) {
                return Err(EFAULT);
            }
        }
        Ok(count)
    }
}

pub(super) fn ppoll(
    addr: usize,
    count: usize,
    timeout: usize,
    mask_ptr: usize,
    mask_size: usize,
) -> Result {
    if count > 256 || (mask_ptr != 0 && mask_size != 8) {
        return Err(EINVAL);
    }
    let wait = {
        let mut scheduler = SCHEDULER.lock();
        let mem = &scheduler.current_process().memory;
        let deadline = if timeout != 0 {
            let mut data = [0; 16];
            if !read_user(mem, timeout, &mut data) {
                return Err(EFAULT);
            }
            let sec = i64::from_ne_bytes(data[..8].try_into().unwrap());
            let ns = i64::from_ne_bytes(data[8..].try_into().unwrap());
            if sec < 0 || !(0..1_000_000_000).contains(&ns) {
                return Err(EINVAL);
            }
            Some(
                system::monotonic_ns().saturating_add(
                    (sec as u64)
                        .saturating_mul(1_000_000_000)
                        .saturating_add(ns as u64),
                ),
            )
        } else {
            None
        };
        if mask_ptr != 0 {
            let mut data = [0; 8];
            if !read_user(mem, mask_ptr, &mut data) {
                return Err(EFAULT);
            }
            let current = scheduler.current.as_mut().unwrap();
            current.saved_poll_mask = Some(current.signals.mask);
            let mut mask = signal::Mask::from_bits(u64::from_ne_bytes(data));
            for n in [9, 19] {
                mask.remove(signal::Signal::new(n).unwrap());
            }
            current.signals.mask = mask;
        }
        PollWait {
            addr,
            count,
            deadline,
        }
    };
    let result = loop {
        let result = {
            let mut scheduler = SCHEDULER.lock();
            let Scheduler {
                current,
                processes,
                input,
                ..
            } = &mut *scheduler;
            wait.scan(
                processes[current.as_ref().unwrap().process]
                    .as_mut()
                    .unwrap(),
                input,
            )
        };
        match result {
            Ok(0) if !wait.expired() => (),
            other => break other,
        }
        if interrupted() {
            break Err(EINTR);
        }
        if let Err(err) = suspend(Stop::Block(Wait::Poll(wait))) {
            break Err(-(err as isize));
        }
    };
    if let Some(deadline) = wait.deadline {
        let left = deadline.saturating_sub(system::monotonic_ns());
        let mut data = [0; 16];
        data[..8].copy_from_slice(&(left / 1_000_000_000).to_ne_bytes());
        data[8..].copy_from_slice(&(left % 1_000_000_000).to_ne_bytes());
        write_user(
            &mut SCHEDULER.lock().current_process().memory,
            timeout,
            &data,
        );
    }
    if result != Err(EINTR) {
        let mut scheduler = SCHEDULER.lock();
        let current = scheduler.current.as_mut().unwrap();
        if let Some(mask) = current.saved_poll_mask.take() {
            current.signals.mask = mask
        }
    }
    result
}
