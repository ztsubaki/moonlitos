//! Shared console device. Status flags such as O_NONBLOCK belong to the fd's
//! open description; the scheduler owns this device and its line discipline.

use crate::{hal, mm::user::UserMemory, paging::MapFlags};

use super::{
    system::monotonic_ns,
    tty::{
        Caller, POLLERR, POLLIN, POLLOUT, POLLRDNORM, POLLWRNORM, ReadWait, SIGWINCH, SignalEvent,
        Termios, Tty,
    },
};

const EPERM: isize = 1;
const ESRCH: isize = 3;
const EIO: isize = 5;
const EAGAIN: isize = 11;
const EFAULT: isize = 14;
const EINVAL: isize = 22;
const ENOTTY: isize = 25;

const TCGETS: usize = 0x5401;
const TCSETS: usize = 0x5402;
const TCSETSW: usize = 0x5403;
const TCSETSF: usize = 0x5404;
const TCFLSH: usize = 0x540b;
const TIOCSCTTY: usize = 0x540e;
const TIOCGPGRP: usize = 0x540f;
const TIOCSPGRP: usize = 0x5410;
const TIOCGWINSZ: usize = 0x5413;
const TIOCSWINSZ: usize = 0x5414;
const FIONREAD: usize = 0x541b; // Also TIOCINQ.
const TIOCGSID: usize = 0x5429;

const PUMP_BUDGET: usize = 256;
const SIGNAL_SLOTS: usize = 16;

struct Foreground {
    sid: usize,
    pgid: usize,
}

pub(super) struct ConsoleInput {
    tty: Tty,
    winsize: [u8; 8], // struct winsize: rows, columns, x pixels, y pixels
    foreground: Option<Foreground>,
    signals: [Option<SignalEvent>; SIGNAL_SLOTS],
    read_error: bool,
}

impl ConsoleInput {
    pub(super) const fn new() -> Self {
        // The firmware does not advertise the serial terminal's geometry.
        let rows = 24u16.to_ne_bytes();
        let columns = 80u16.to_ne_bytes();
        Self {
            tty: Tty::new(),
            winsize: [rows[0], rows[1], columns[0], columns[1], 0, 0, 0, 0],
            foreground: None,
            signals: [None; SIGNAL_SLOTS],
            read_error: false,
        }
    }

    pub(super) fn attach(&mut self, sid: usize, pgid: usize) {
        self.foreground = Some(Foreground { sid, pgid });
    }

    pub(super) fn detach(&mut self, sid: usize) {
        if self.has_session(sid) {
            self.foreground = None;
        }
    }

    pub(super) fn has_session(&self, sid: usize) -> bool {
        self.foreground
            .as_ref()
            .is_some_and(|group| group.sid == sid)
    }

    pub(super) fn foreground_pgid(&self, sid: usize) -> Option<usize> {
        self.foreground
            .as_ref()
            .filter(|group| group.sid == sid)
            .map(|group| group.pgid)
    }

    pub(super) fn take_signal(&mut self) -> Option<SignalEvent> {
        let event = self.signals[0].take()?;
        self.signals.rotate_left(1);
        Some(event)
    }

    fn queue_signal(&mut self, signal: usize) -> Result<(), isize> {
        let Some(group) = &self.foreground else {
            return Ok(());
        };
        let event = Some(SignalEvent {
            pgid: group.pgid,
            signal,
        });
        for pending in &mut self.signals {
            if *pending == event {
                return Ok(()); // Standard signals coalesce.
            }
            if pending.is_none() {
                *pending = event;
                return Ok(());
            }
        }
        Err(EAGAIN)
    }

    /// Consume a bounded batch even when nobody is reading, so that editing,
    /// echo and foreground signals work while a process is running.
    pub(super) fn pump(&mut self) {
        // A batch can generate at most three distinct signals for the
        // current foreground group. Leave room before touching the hardware.
        if self.read_error || self.signals[SIGNAL_SLOTS - 3].is_some() {
            return;
        }
        let mut remaining = PUMP_BUDGET;
        let mut bytes = [0; 64];
        while remaining != 0 {
            let count = remaining.min(bytes.len()).min(self.tty.input_room());
            if count == 0 {
                break;
            }
            let read = match hal::console_read(&mut bytes[..count]) {
                Ok(0) => break,
                Ok(read) => read,
                Err(()) => {
                    self.read_error = true;
                    break;
                }
            };
            let now = monotonic_ns();
            for &byte in &bytes[..read] {
                if let Some(signal) = self.tty.receive(byte, now, hal::console_putchar) {
                    self.queue_signal(signal)
                        .expect("reserved terminal signal slot");
                }
            }
            remaining -= read;
            if read < count {
                break;
            }
        }
    }

    pub(super) fn poll(&self, events: u16, readable: bool, writable: bool) -> u16 {
        let mut ready = if self.read_error { POLLERR } else { 0 };
        if readable && self.tty.poll_readable() {
            ready |= events & (POLLIN | POLLRDNORM);
        }
        if writable {
            ready |= events & (POLLOUT | POLLWRNORM);
        }
        ready
    }

    pub(super) fn ready_for(&self, len: usize, timing: ReadWait) -> bool {
        self.read_error || self.tty.read_ready(len, false, timing, monotonic_ns())
    }

    /// `None` means suspend and retry. The fd layer validates every buffer
    /// before the callback can copy any bytes.
    pub(super) fn read_into(
        &mut self,
        len: usize,
        nonblocking: bool,
        timing: ReadWait,
        copy: impl FnMut(&[u8]),
    ) -> Result<Option<usize>, isize> {
        if len == 0 {
            return Ok(Some(0));
        }
        self.pump();
        let ready = self
            .tty
            .read_ready(len, nonblocking, timing, monotonic_ns());
        if self.read_error && !self.tty.has_input() {
            self.read_error = false;
            return Err(EIO);
        }
        if ready || self.read_error {
            Ok(Some(self.tty.read(len, copy)))
        } else if nonblocking {
            Err(EAGAIN)
        } else {
            Ok(None)
        }
    }

    pub(super) fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.tty.output(byte, hal::console_putchar);
        }
    }

    fn flush_input(&mut self) {
        self.tty.flush_input();
        // Discard input still queued by the firmware, without echoing it or
        // generating signals. Bound the drain under a continuous sender.
        let mut bytes = [0; 64];
        for _ in 0..PUMP_BUDGET / bytes.len() {
            match hal::console_read(&mut bytes) {
                Ok(n) if n == bytes.len() => {}
                Ok(_) => break,
                Err(()) => {
                    self.read_error = true;
                    break;
                }
            }
        }
    }

    pub(super) fn ioctl(
        &mut self,
        memory: &mut UserMemory,
        request: usize,
        arg: usize,
        caller: Caller,
        group_session: impl FnOnce(usize) -> Option<usize>,
    ) -> Result<usize, isize> {
        match request {
            TCGETS => write_arg(memory, arg, &self.tty.termios().encode())?,
            TCSETS | TCSETSW | TCSETSF => {
                let termios = Termios::decode(read_arg(memory, arg)?);
                // Writes go directly to the hardware; there is no software
                // output queue to drain before TCSETSW/TCSETSF.
                if request == TCSETSF {
                    self.flush_input();
                }
                self.tty.set_termios(termios);
            }
            TCFLSH => match arg {
                0 | 2 => self.flush_input(), // TCIFLUSH / TCIOFLUSH
                1 => {}                      // TCOFLUSH: no queued output
                _ => return Err(EINVAL),
            },
            TIOCSCTTY => {
                if caller.pid != caller.sid
                    || (self.foreground.is_some() && !self.has_session(caller.sid))
                {
                    return Err(EPERM);
                }
                if self.foreground.is_none() {
                    self.attach(caller.sid, caller.pgid);
                }
            }
            TIOCGPGRP | TIOCGSID => {
                let group = self
                    .foreground
                    .as_ref()
                    .filter(|g| g.sid == caller.sid)
                    .ok_or(ENOTTY)?;
                let id = if request == TIOCGPGRP {
                    group.pgid
                } else {
                    group.sid
                };
                write_arg(memory, arg, &(id as i32).to_ne_bytes())?;
            }
            TIOCSPGRP => {
                let group = self
                    .foreground
                    .as_mut()
                    .filter(|g| g.sid == caller.sid)
                    .ok_or(ENOTTY)?;
                let pgid = i32::from_ne_bytes(read_arg(memory, arg)?);
                if pgid < 0 {
                    return Err(EINVAL);
                }
                let pgid = pgid as usize;
                if group_session(pgid).ok_or(ESRCH)? != caller.sid {
                    return Err(EPERM);
                }
                group.pgid = pgid;
            }
            TIOCGWINSZ => write_arg(memory, arg, &self.winsize)?,
            TIOCSWINSZ => {
                let size = read_arg(memory, arg)?;
                if self.winsize != size {
                    self.queue_signal(SIGWINCH)?;
                    self.winsize = size;
                }
            }
            FIONREAD => write_arg(
                memory,
                arg,
                &(self.tty.readable_bytes() as i32).to_ne_bytes(),
            )?,
            _ => return Err(ENOTTY),
        }
        Ok(0)
    }
}

fn read_arg<const N: usize>(memory: &UserMemory, addr: usize) -> Result<[u8; N], isize> {
    if !memory.permits(addr, N, MapFlags::READ) {
        return Err(EFAULT);
    }
    let mut bytes = [0; N];
    let mut done = 0;
    while done < N {
        let chunk = memory
            .readable_chunk(addr + done)
            .expect("validated ioctl argument");
        let count = chunk.len().min(N - done);
        bytes[done..done + count].copy_from_slice(&chunk[..count]);
        done += count;
    }
    Ok(bytes)
}

fn write_arg(memory: &mut UserMemory, addr: usize, bytes: &[u8]) -> Result<(), isize> {
    if !memory.permits(addr, bytes.len(), MapFlags::WRITE) {
        return Err(EFAULT);
    }
    let mut done = 0;
    while done < bytes.len() {
        let chunk = memory
            .writable_chunk(addr + done)
            .expect("validated ioctl argument");
        let count = chunk.len().min(bytes.len() - done);
        chunk[..count].copy_from_slice(&bytes[done..done + count]);
        done += count;
    }
    Ok(())
}
