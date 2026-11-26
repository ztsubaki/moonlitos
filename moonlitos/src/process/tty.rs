//! Linux asm-generic terminal ABI and the console line discipline.

pub(super) const POLLIN: u16 = 0x001;
pub(super) const POLLOUT: u16 = 0x004;
pub(super) const POLLERR: u16 = 0x008;
pub(super) const POLLHUP: u16 = 0x010;
pub(super) const POLLNVAL: u16 = 0x020;
pub(super) const POLLRDNORM: u16 = 0x040;
pub(super) const POLLWRNORM: u16 = 0x100;

const ISTRIP: u32 = 0x020;
const INLCR: u32 = 0x040;
const IGNCR: u32 = 0x080;
const ICRNL: u32 = 0x100;
const IUTF8: u32 = 0x4000;

const OPOST: u32 = 0x01;
const ONLCR: u32 = 0x04;
const OCRNL: u32 = 0x08;
const ONOCR: u32 = 0x10;
const ONLRET: u32 = 0x20;

const ISIG: u32 = 0x001;
const ICANON: u32 = 0x002;
const ECHO: u32 = 0x008;
const ECHOE: u32 = 0x010;
const ECHOK: u32 = 0x020;
const ECHONL: u32 = 0x040;
const NOFLSH: u32 = 0x080;
const ECHOCTL: u32 = 0x200;
const ECHOKE: u32 = 0x800;
const IEXTEN: u32 = 0x8000;

const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VSUSP: usize = 10;
const VEOL: usize = 11;
const VREPRINT: usize = 12;
const VWERASE: usize = 14;
const VLNEXT: usize = 15;
const VEOL2: usize = 16;

const SIGINT: usize = 2;
const SIGQUIT: usize = 3;
const SIGTSTP: usize = 20;
pub(super) const SIGWINCH: usize = 28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SignalEvent {
    pub(super) pgid: usize,
    pub(super) signal: usize,
}

/// Scheduler identity of an ioctl caller. A terminal is shared by a session,
/// not by the open file description that issued the ioctl.
#[derive(Clone, Copy)]
pub(super) struct Caller {
    pub(super) pid: usize,
    pub(super) pgid: usize,
    pub(super) sid: usize,
}

/// Kept on the syscall stack across retries; distinct readers do not share a
/// read timeout. Readiness polling does not start a timer.
#[derive(Clone, Copy)]
pub(super) struct ReadWait {
    started_at: u64,
}

impl ReadWait {
    pub(super) fn new() -> Self {
        Self {
            started_at: super::system::monotonic_ns(),
        }
    }
}

/// The kernel's TCGETS/TCSETS format, not libc's larger `struct termios`.
/// Marshal explicitly so the ABI never depends on Rust layout or padding.
#[derive(Clone, Copy)]
pub(super) struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
}

impl Termios {
    pub(super) const SIZE: usize = 36;
    const DEFAULT: Self = Self {
        iflag: ICRNL,
        oflag: OPOST | ONLCR,
        cflag: 0x4bf, // B38400 | CS8 | CREAD | HUPCL
        lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
        line: 0, // N_TTY
        cc: [
            3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0, 0, 0,
        ],
    };

    pub(super) fn decode(bytes: [u8; Self::SIZE]) -> Self {
        Self {
            iflag: u32::from_ne_bytes(bytes[0..4].try_into().unwrap()),
            oflag: u32::from_ne_bytes(bytes[4..8].try_into().unwrap()),
            cflag: u32::from_ne_bytes(bytes[8..12].try_into().unwrap()),
            lflag: u32::from_ne_bytes(bytes[12..16].try_into().unwrap()),
            line: bytes[16],
            cc: bytes[17..].try_into().unwrap(),
        }
    }

    pub(super) fn encode(self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        bytes[0..4].copy_from_slice(&self.iflag.to_ne_bytes());
        bytes[4..8].copy_from_slice(&self.oflag.to_ne_bytes());
        bytes[8..12].copy_from_slice(&self.cflag.to_ne_bytes());
        bytes[12..16].copy_from_slice(&self.lflag.to_ne_bytes());
        bytes[16] = self.line;
        bytes[17..].copy_from_slice(&self.cc);
        bytes
    }

    fn local(self, flag: u32) -> bool {
        self.lflag & flag != 0
    }

    fn control(self, index: usize, byte: u8) -> bool {
        // _POSIX_VDISABLE is zero on both target architectures.
        self.cc[index] != 0 && self.cc[index] == byte
    }
}

const CAPACITY: usize = 4096;
const CONTINUE: u8 = 0;
const END_LINE: u8 = 1;
const END_FILE: u8 = 2;

/// `committed` counts readable slots, including EOF markers; `used` also
/// counts the unfinished canonical line. Bytes never move on the read path.
struct Input {
    bytes: [u8; CAPACITY],
    mark: [u8; CAPACITY],
    head: usize,
    used: usize,
    committed: usize,
}

impl Input {
    const fn new() -> Self {
        Self {
            bytes: [0; CAPACITY],
            mark: [CONTINUE; CAPACITY],
            head: 0,
            used: 0,
            committed: 0,
        }
    }

    fn index(&self, offset: usize) -> usize {
        (self.head + offset) % CAPACITY
    }

    fn push(&mut self, byte: u8, mark: u8, commit: bool) {
        debug_assert!(self.used < CAPACITY);
        let index = self.index(self.used);
        self.bytes[index] = byte;
        self.mark[index] = mark;
        self.used += 1;
        if commit {
            self.committed = self.used;
        }
    }

    fn discard(&mut self, count: usize) {
        self.head = self.index(count);
        self.committed -= count;
        self.used -= count;
    }

    fn flush(&mut self) {
        self.head = 0;
        self.used = 0;
        self.committed = 0;
    }

    fn change_mode(&mut self, canonical: bool) {
        if canonical {
            // Existing raw input is still readable, as one completed record.
            if self.used != 0 {
                let last = self.index(self.used - 1);
                self.mark[last] = END_LINE;
            }
        } else {
            // Preserve both finished and unfinished data, but drop synthetic
            // EOF markers so no canonical framing remains in the raw stream.
            let mut kept = 0;
            for offset in 0..self.used {
                let source = self.index(offset);
                if self.mark[source] != END_FILE {
                    let destination = self.index(kept);
                    self.bytes[destination] = self.bytes[source];
                    self.mark[destination] = CONTINUE;
                    kept += 1;
                }
            }
            self.used = kept;
        }
        self.committed = self.used;
    }

    fn read(&mut self, len: usize, canonical: bool, mut copy: impl FnMut(&[u8])) -> usize {
        let mut done = 0;
        while done < len && self.committed != 0 {
            let end = self.head + self.committed.min(len - done).min(CAPACITY - self.head);
            let marker = canonical
                .then(|| (self.head..end).find(|&index| self.mark[index] != CONTINUE))
                .flatten();
            if let Some(index) = marker {
                let end_file = self.mark[index] == END_FILE;
                let end = index + usize::from(!end_file);
                if end != self.head {
                    copy(&self.bytes[self.head..end]);
                }
                let bytes = end - self.head;
                self.discard(index + 1 - self.head);
                return done + bytes;
            }
            copy(&self.bytes[self.head..end]);
            let count = end - self.head;
            done += count;
            self.discard(count);
        }
        // If the caller's buffer ended exactly before VEOF, discard the
        // terminator now rather than manufacturing an EOF on the next read.
        if canonical && done != 0 && self.committed != 0 && self.mark[self.head] == END_FILE {
            self.discard(1);
        }
        done
    }

    fn readable_bytes(&self, canonical: bool) -> usize {
        if !canonical {
            return self.committed;
        }
        (0..self.committed)
            .filter(|&offset| self.mark[self.index(offset)] != END_FILE)
            .count()
    }
}

pub(super) struct Tty {
    termios: Termios,
    input: Input,
    literal: bool,
    column: usize,
    start_column: usize,
    last_input_at: u64,
}

impl Tty {
    pub(super) const fn new() -> Self {
        Self {
            termios: Termios::DEFAULT,
            input: Input::new(),
            literal: false,
            column: 0,
            start_column: 0,
            last_input_at: 0,
        }
    }

    fn canonical(&self) -> bool {
        self.termios.local(ICANON)
    }

    pub(super) fn termios(&self) -> Termios {
        self.termios
    }

    pub(super) fn set_termios(&mut self, termios: Termios) {
        let canonical = termios.local(ICANON);
        if self.canonical() != canonical {
            self.input.change_mode(canonical);
        }
        self.literal = false;
        self.termios = termios;
    }

    pub(super) fn flush_input(&mut self) {
        self.literal = false;
        self.input.flush();
    }

    pub(super) fn input_room(&self) -> usize {
        let room = CAPACITY - self.input.used;
        if self.canonical() {
            // Reserve room to terminate the line. If only the current line
            // is buffered, keep accepting editing keys, signals and EOL.
            room.saturating_sub(1)
                .max(usize::from(self.input.committed == 0))
        } else {
            room
        }
    }

    pub(super) fn readable_bytes(&self) -> usize {
        self.input.readable_bytes(self.canonical())
    }

    pub(super) fn has_input(&self) -> bool {
        self.input.committed != 0
    }

    pub(super) fn poll_readable(&self) -> bool {
        let minimum = if self.canonical() || self.termios.cc[VTIME] != 0 {
            1
        } else {
            usize::from(self.termios.cc[VMIN]).max(1)
        };
        self.input.committed >= minimum
    }

    pub(super) fn read_ready(
        &self,
        len: usize,
        nonblocking: bool,
        wait: ReadWait,
        now: u64,
    ) -> bool {
        let available = self.input.committed;
        if len == 0 {
            return true;
        }
        if self.canonical() || nonblocking {
            return available != 0;
        }
        let minimum = len.min(usize::from(self.termios.cc[VMIN]));
        let timeout = u64::from(self.termios.cc[VTIME]) * 100_000_000;
        let deadline_from = if minimum == 0 {
            if timeout == 0 || available != 0 {
                return true;
            }
            wait.started_at
        } else if available >= minimum {
            return true;
        } else if available == 0 || timeout == 0 {
            return false;
        } else {
            wait.started_at.max(self.last_input_at)
        };
        now.saturating_sub(deadline_from) >= timeout
    }

    pub(super) fn read(&mut self, len: usize, copy: impl FnMut(&[u8])) -> usize {
        let canonical = self.canonical();
        self.input.read(len, canonical, copy)
    }

    pub(super) fn output(&mut self, mut byte: u8, mut emit: impl FnMut(u8)) {
        let flags = self.termios.oflag;
        if flags & OPOST != 0 {
            match byte {
                b'\n' if flags & ONLCR != 0 => {
                    emit(b'\r');
                    self.column = 0;
                }
                b'\r' if flags & ONOCR != 0 && self.column == 0 => return,
                b'\r' if flags & OCRNL != 0 => byte = b'\n',
                _ => {}
            }
        }
        match byte {
            b'\r' => self.column = 0,
            b'\n' if flags & (OPOST | ONLRET) == (OPOST | ONLRET) => self.column = 0,
            b'\t' => self.column = self.column.saturating_add(8 - (self.column % 8)),
            b'\x08' => self.column = self.column.saturating_sub(1),
            byte if byte >= b' ' && byte != 127 && !self.continuation(byte) => {
                self.column = self.column.saturating_add(1);
            }
            _ => {}
        }
        emit(byte);
    }

    fn continuation(&self, byte: u8) -> bool {
        self.termios.iflag & IUTF8 != 0 && byte & 0xc0 == 0x80
    }

    fn caret(&self, byte: u8, newline: bool) -> bool {
        self.termios.local(ECHOCTL)
            && byte != b'\t'
            && !(byte == b'\n' && newline)
            && (byte < b' ' || byte == 127)
    }

    fn echo(&mut self, byte: u8, newline: bool, emit: &mut impl FnMut(u8)) {
        if self.termios.local(ECHO) {
            if self.caret(byte, newline) {
                self.output(b'^', &mut *emit);
                self.output(byte ^ 0x40, &mut *emit);
            } else {
                self.output(byte, emit);
            }
        } else if byte == b'\n' && newline && self.canonical() && self.termios.local(ECHONL) {
            self.output(byte, emit);
        }
    }

    fn last_byte(&self) -> Option<u8> {
        (self.input.used > self.input.committed)
            .then(|| self.input.bytes[self.input.index(self.input.used - 1)])
    }

    fn erase(&mut self, visual: bool, emit: &mut impl FnMut(u8)) {
        let Some(mut byte) = self.last_byte() else {
            return;
        };
        self.input.used -= 1;
        while self.continuation(byte) {
            let Some(previous) = self.last_byte() else {
                break;
            };
            byte = previous;
            self.input.used -= 1;
        }
        if !visual {
            return;
        }
        let width = if byte == b'\t' {
            // A previous tab ends at an aligned column; only characters
            // after that tab can affect the width of the one being erased.
            let mut tail = 0;
            let mut base = self.start_column;
            for offset in (self.input.committed..self.input.used).rev() {
                let byte = self.input.bytes[self.input.index(offset)];
                if byte == b'\t' {
                    base = 0;
                    break;
                }
                tail += self.echo_width(byte);
            }
            8 - ((base % 8 + tail) % 8)
        } else {
            self.echo_width(byte)
        };
        for _ in 0..width {
            for byte in b"\x08 \x08" {
                self.output(*byte, &mut *emit);
            }
        }
    }

    fn echo_width(&self, byte: u8) -> usize {
        if self.caret(byte, false) {
            2
        } else {
            usize::from(byte >= b' ' && byte != 127 && !self.continuation(byte))
        }
    }

    pub(super) fn receive(
        &mut self,
        mut byte: u8,
        now: u64,
        mut emit: impl FnMut(u8),
    ) -> Option<usize> {
        let termios = self.termios;
        if termios.iflag & ISTRIP != 0 {
            byte &= 0x7f;
        }
        let canonical = self.canonical();
        let literal = core::mem::take(&mut self.literal);
        let mut delimiter = false;
        if !literal {
            if termios.local(ISIG) {
                let signal = [(VINTR, SIGINT), (VQUIT, SIGQUIT), (VSUSP, SIGTSTP)]
                    .into_iter()
                    .find_map(|(index, signal)| termios.control(index, byte).then_some(signal));
                if signal.is_some() {
                    if !termios.local(NOFLSH) {
                        self.flush_input();
                    }
                    self.echo(byte, false, &mut emit);
                    return signal;
                }
            }
            if byte == b'\r' {
                if termios.iflag & IGNCR != 0 {
                    return None;
                }
                if termios.iflag & ICRNL != 0 {
                    byte = b'\n';
                }
            } else if byte == b'\n' && termios.iflag & INLCR != 0 {
                byte = b'\r';
            }
            let extended = termios.local(IEXTEN);
            if canonical && extended && termios.control(VLNEXT, byte) {
                self.literal = true;
                if termios.local(ECHO) && termios.local(ECHOCTL) {
                    self.output(b'^', &mut emit);
                    self.output(b'\x08', &mut emit);
                }
                return None;
            }
            if canonical {
                if self.edit(byte, extended, &mut emit) {
                    return None;
                }
                if termios.control(VEOF, byte) {
                    self.input.push(0, END_FILE, true);
                    return None;
                }
                delimiter = byte == b'\n'
                    || termios.control(VEOL, byte)
                    || (extended && termios.control(VEOL2, byte));
            }
        }
        if self.input.used == self.input.committed {
            self.start_column = self.column;
        }
        let limit = CAPACITY - usize::from(canonical && !delimiter);
        if self.input.used < limit {
            self.input.push(
                byte,
                if delimiter { END_LINE } else { CONTINUE },
                !canonical || delimiter,
            );
            self.last_input_at = now;
            self.echo(byte, delimiter, &mut emit);
        }
        None
    }

    fn edit(&mut self, byte: u8, extended: bool, emit: &mut impl FnMut(u8)) -> bool {
        let termios = self.termios;
        let visual = termios.local(ECHO) && termios.local(ECHOE);
        if termios.control(VERASE, byte) {
            if self.last_byte().is_some() {
                self.erase(visual, emit);
                if !visual {
                    self.echo(byte, false, emit);
                }
            }
        } else if termios.control(VKILL, byte) {
            if visual && termios.local(ECHOKE) {
                while self.last_byte().is_some() {
                    self.erase(true, emit);
                }
            } else {
                self.input.used = self.input.committed;
                self.echo(byte, false, emit);
                if termios.local(ECHO) && termios.local(ECHOK) {
                    self.output(b'\n', emit);
                }
            }
        } else if extended && termios.control(VWERASE, byte) {
            while self.last_byte().is_some_and(word_space) {
                self.erase(visual, emit);
            }
            while self.last_byte().is_some_and(|byte| !word_space(byte)) {
                self.erase(visual, emit);
            }
        } else if extended && termios.control(VREPRINT, byte) {
            if termios.local(ECHO) {
                self.echo(byte, false, emit);
                self.output(b'\n', &mut *emit);
                self.start_column = self.column;
                for offset in self.input.committed..self.input.used {
                    let byte = self.input.bytes[self.input.index(offset)];
                    self.echo(byte, false, emit);
                }
            }
        } else {
            return false;
        }
        true
    }
}

fn word_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}
