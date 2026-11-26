//! A bounded byte stream shared by two open file descriptions.

use alloc::{collections::VecDeque, sync::Arc};
use spin::{Mutex, MutexGuard};

use crate::vfs::fs;

use super::{
    EAGAIN, ENOMEM, EPIPE, POLLERR, POLLHUP, POLLIN, POLLOUT, POLLRDNORM, POLLWRNORM, Result,
};

const PIPE_BUF: usize = 4096;
const CAPACITY: usize = 16 * PIPE_BUF;

pub(super) struct End {
    pipe: Arc<Pipe>,
    reader: bool,
}

struct Pipe {
    ino: u64,
    state: Mutex<State>,
}

pub(super) struct State {
    bytes: VecDeque<u8>,
    reader_open: bool,
    writer_open: bool,
}

impl End {
    pub(super) fn pair() -> (Self, Self) {
        let pipe = Arc::new(Pipe {
            ino: fs::allocate_ino(),
            state: Mutex::new(State {
                bytes: VecDeque::new(),
                reader_open: true,
                writer_open: true,
            }),
        });
        (
            Self {
                pipe: pipe.clone(),
                reader: true,
            },
            Self {
                pipe,
                reader: false,
            },
        )
    }

    pub(super) fn ino(&self) -> u64 {
        self.pipe.ino
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.pipe.state.lock()
    }

    pub(super) fn ready(&self) -> u16 {
        let state = self.lock();
        if self.reader {
            (if state.bytes.is_empty() {
                0
            } else {
                POLLIN | POLLRDNORM
            }) | if state.writer_open { 0 } else { POLLHUP }
        } else {
            (if state.free() == 0 {
                0
            } else {
                POLLOUT | POLLWRNORM
            }) | if state.reader_open { 0 } else { POLLERR }
        }
    }
}

impl Drop for End {
    fn drop(&mut self) {
        // An End belongs to one open description: dup/fork cannot close it
        // until the last referring descriptor goes away.
        let mut state = self.lock();
        if self.reader {
            state.reader_open = false;
        } else {
            state.writer_open = false;
        }
    }
}

impl State {
    fn free(&self) -> usize {
        CAPACITY - self.bytes.len()
    }

    pub(super) fn read_count(&self, len: usize, nonblocking: bool) -> Result<Option<usize>> {
        if len != 0 && self.bytes.is_empty() && self.writer_open {
            return unavailable(nonblocking);
        }
        Ok(Some(len.min(self.bytes.len())))
    }

    pub(super) fn write_count(
        &self,
        len: usize,
        done: usize,
        nonblocking: bool,
    ) -> Result<Option<usize>> {
        let remaining = len.checked_sub(done).ok_or(super::EINVAL)?;
        if remaining == 0 {
            return Ok(Some(0));
        }
        if !self.reader_open {
            return Err(EPIPE);
        }
        let free = self.free();
        // Atomicity applies to the original request, not to the remaining
        // portion of a long blocking write or the individual iovecs.
        if free == 0 || (len <= PIPE_BUF && free < remaining) {
            return unavailable(nonblocking);
        }
        Ok(Some(remaining.min(free)))
    }

    /// Reserve for the whole accepted write before copying any of its bytes.
    pub(super) fn reserve_write(&mut self, count: usize) -> Result<()> {
        let len = self.bytes.len();
        let needed = len + count;
        if needed > self.bytes.capacity() {
            self.bytes
                .try_reserve_exact(needed.next_power_of_two() - len)
                .map_err(|_| ENOMEM)?;
        }
        Ok(())
    }

    pub(super) fn read(&mut self, bytes: &mut [u8]) {
        let (first, second) = self.bytes.as_slices();
        let (head, tail) = bytes.split_at_mut(bytes.len().min(first.len()));
        head.copy_from_slice(&first[..head.len()]);
        tail.copy_from_slice(&second[..tail.len()]);
        self.bytes.drain(..bytes.len());
    }

    pub(super) fn write(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.len() <= self.free());
        self.bytes.extend(bytes);
    }
}

fn unavailable(nonblocking: bool) -> Result<Option<usize>> {
    if nonblocking { Err(EAGAIN) } else { Ok(None) }
}
