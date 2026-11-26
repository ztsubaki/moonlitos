//! Per-process descriptors for the RV64/LA64 asm-generic filesystem ABI.
//! Paths are UTF-8; relative paths start at a directory fd or the process cwd.

mod pipe;

use alloc::{borrow::Cow, string::String, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use spin::Mutex;

use crate::{
    mm::{PAGE_SIZE, user::UserMemory},
    paging::MapFlags,
    vfs::{
        file::{File, SeekFrom},
        fs::{Error, Metadata, NodeKind, NodeRef, PATH_MAX},
        path::{self, Target},
    },
};

use super::{
    console::ConsoleInput,
    fsabi::{self, EEXIST, EISDIR, ELOOP, ENAMETOOLONG, ENOENT, ENOTDIR, errno},
    tty::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, POLLRDNORM, POLLWRNORM, ReadWait},
};

const AT_FDCWD: i32 = -100;
const AT_REMOVEDIR: usize = 0x200;
const F_DUPFD: usize = 0;
const F_GETFD: usize = 1;
const F_SETFD: usize = 2;
const F_GETFL: usize = 3;
const F_SETFL: usize = 4;
const F_DUPFD_CLOEXEC: usize = 1030;
const FD_CLOEXEC: usize = 1;
const O_NONBLOCK: usize = 0o4000;
const O_ACCMODE: usize = 3;
const O_CREAT: usize = 0o100;
const O_EXCL: usize = 0o200;
const O_NOCTTY: usize = 0o400;
const O_TRUNC: usize = 0o1000;
const O_APPEND: usize = 0o2000;
const O_LARGEFILE: usize = 0o100000;
const O_DIRECTORY: usize = 0o200000;
const O_NOFOLLOW: usize = 0o400000;
const O_CLOEXEC: usize = 0o2000000;
const SETFL_MASK: usize = O_APPEND | O_NONBLOCK;
const MAX_FDS: usize = 256;
const IOV_MAX: usize = 1024;

const EBADF: isize = 9;
const EAGAIN: isize = 11;
const ENOMEM: isize = 12;
const EFAULT: isize = 14;
const ENODEV: isize = 19;
const EINVAL: isize = 22;
const EMFILE: isize = 24;
const ESPIPE: isize = 29;
pub(super) const EPIPE: isize = 32;

// The syscall dispatcher negates these positive errno values.
type Result<T = usize> = core::result::Result<T, isize>;

struct OpenDirectory {
    node: NodeRef,
    cursor: fsabi::DirCursor,
}

enum Descriptor {
    Tty(NodeRef),
    Null(NodeRef),
    Directory(Mutex<OpenDirectory>),
    File(Mutex<File>),
    Pipe(pipe::End),
}

/// Offset, status flags and pipe references belong to the open description,
/// whereas FD_CLOEXEC belongs to each slot that references it.
struct OpenDescription {
    descriptor: Descriptor,
    access: usize,
    status: AtomicUsize,
}

impl OpenDescription {
    fn readable(&self) -> bool {
        self.access != 1
    }

    fn writable(&self) -> bool {
        self.access != 0
    }

    fn nonblocking(&self) -> bool {
        self.status.load(Relaxed) & O_NONBLOCK != 0
    }
}

#[derive(Clone)]
struct Fd {
    open: Arc<OpenDescription>,
    close_on_exec: bool,
}

impl Fd {
    fn new(descriptor: Descriptor, flags: usize) -> Self {
        Self {
            open: Arc::new(OpenDescription {
                descriptor,
                access: flags & O_ACCMODE,
                status: AtomicUsize::new(
                    flags & (SETFL_MASK | O_DIRECTORY | O_NOFOLLOW | O_LARGEFILE),
                ),
            }),
            close_on_exec: flags & O_CLOEXEC != 0,
        }
    }
}

pub(super) struct FdTable {
    root: NodeRef,
    cwd: NodeRef,
    entries: Vec<Option<Fd>>,
}

impl FdTable {
    pub(super) fn new(root: NodeRef) -> Result<Self> {
        let mut entries = Vec::new();
        entries.try_reserve(3).map_err(|_| ENOMEM)?;
        let console = seed_devices(&root)?;
        // All three use the same terminal, with distinct open descriptions.
        for access in [0, 1, 1] {
            entries.push(Some(Fd::new(Descriptor::Tty(console.clone()), access)));
        }
        Ok(Self {
            cwd: root.clone(),
            root,
            entries,
        })
    }

    pub(super) fn fork(&self) -> Result<Self> {
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(self.entries.len())
            .map_err(|_| ENOMEM)?;
        // The child inherits open descriptions, not descriptor slots.
        entries.extend(self.entries.iter().cloned());
        Ok(Self {
            root: self.root.clone(),
            cwd: self.cwd.clone(),
            entries,
        })
    }

    pub(super) fn exec_node(&self, path: &str) -> Result<NodeRef> {
        self.path_node(AT_FDCWD, path, true)
    }

    pub(super) fn close_on_exec(&mut self) {
        for slot in &mut self.entries {
            if slot.as_ref().is_some_and(|fd| fd.close_on_exec) {
                *slot = None;
            }
        }
    }

    pub(super) fn dup(&mut self, old: i32) -> Result {
        self.dup_from(old, 0, false)
    }

    pub(super) fn dup3(&mut self, old: i32, new: i32, flags: usize) -> Result {
        if flags & !O_CLOEXEC != 0 || old == new {
            return Err(EINVAL);
        }
        let new = new as usize;
        if new >= MAX_FDS {
            return Err(EBADF);
        }
        let open = self.entry(old)?.open.clone();
        self.ensure_slots(new + 1)?;
        self.entries[new] = Some(Fd {
            open,
            close_on_exec: flags & O_CLOEXEC != 0,
        });
        Ok(new)
    }

    pub(super) fn pipe2(&mut self, memory: &mut UserMemory, out: usize, flags: usize) -> Result {
        if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
            return Err(EINVAL);
        }
        check_buffer(memory, out, 8, MapFlags::WRITE)?;
        let read = self.next_slot(0)?;
        let write = self.next_slot(read + 1)?;
        self.ensure_slots(write + 1)?;
        let (reader, writer) = pipe::End::pair();
        self.entries[read] = Some(Fd::new(Descriptor::Pipe(reader), flags));
        self.entries[write] = Some(Fd::new(Descriptor::Pipe(writer), flags | 1));
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&(read as i32).to_ne_bytes());
        bytes[4..].copy_from_slice(&(write as i32).to_ne_bytes());
        copy_out(memory, out, &bytes);
        Ok(0)
    }

    pub(super) fn fcntl(
        &mut self,
        _input: &mut ConsoleInput,
        fd: i32,
        cmd: usize,
        arg: usize,
    ) -> Result {
        let entry = self
            .entries
            .get_mut(fd as usize)
            .and_then(Option::as_mut)
            .ok_or(EBADF)?;
        match cmd {
            F_DUPFD | F_DUPFD_CLOEXEC => {
                if arg >= MAX_FDS {
                    return Err(EINVAL);
                }
                self.dup_from(fd, arg, cmd == F_DUPFD_CLOEXEC)
            }
            F_GETFD => Ok(if entry.close_on_exec { FD_CLOEXEC } else { 0 }),
            F_SETFD => {
                entry.close_on_exec = arg & FD_CLOEXEC != 0;
                Ok(0)
            }
            F_GETFL => Ok(entry.open.access | entry.open.status.load(Relaxed)),
            F_SETFL => {
                let status = entry.open.status.load(Relaxed);
                entry
                    .open
                    .status
                    .store((status & !SETFL_MASK) | (arg & SETFL_MASK), Relaxed);
                Ok(0)
            }
            _ => Err(EINVAL),
        }
    }

    pub(super) fn is_tty(&self, fd: i32) -> Result<bool> {
        Ok(matches!(
            self.entry(fd)?.open.descriptor,
            Descriptor::Tty(_)
        ))
    }

    fn entry(&self, fd: i32) -> Result<&Fd> {
        self.entries
            .get(fd as usize)
            .and_then(Option::as_ref)
            .ok_or(EBADF)
    }

    fn dup_from(&mut self, old: i32, min: usize, close_on_exec: bool) -> Result {
        let open = self.entry(old)?.open.clone();
        let slot = self.next_slot(min)?;
        self.ensure_slots(slot + 1)?;
        self.entries[slot] = Some(Fd {
            open,
            close_on_exec,
        });
        Ok(slot)
    }

    fn next_slot(&self, min: usize) -> Result {
        (min..MAX_FDS)
            .find(|&index| self.entries.get(index).is_none_or(Option::is_none))
            .ok_or(EMFILE)
    }

    fn ensure_slots(&mut self, end: usize) -> Result<()> {
        if end > self.entries.len() {
            self.entries
                .try_reserve(end - self.entries.len())
                .map_err(|_| ENOMEM)?;
            self.entries.resize_with(end, || None);
        }
        Ok(())
    }

    fn slot(&mut self) -> Result {
        let index = self.next_slot(0)?;
        self.ensure_slots(index + 1)?;
        Ok(index)
    }

    fn target<'a>(&self, fd: i32, path: &'a str, follow: bool) -> Result<Target<'a>> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        let directory;
        let start = if path.starts_with('/') {
            &self.root
        } else if fd == AT_FDCWD {
            &self.cwd
        } else {
            directory = self.dir_node(fd)?;
            &directory
        };
        if follow {
            path::resolve_follow(&self.root, start, path)
        } else {
            path::resolve(&self.root, start, path)
        }
        .map_err(errno)
    }

    pub(super) fn node(&self, fd: i32) -> Result<NodeRef> {
        match &self.entry(fd)?.open.descriptor {
            Descriptor::Directory(dir) => Ok(dir.lock().node.clone()),
            Descriptor::File(file) => Ok(file.lock().node().clone()),
            Descriptor::Tty(node) | Descriptor::Null(node) => Ok(node.clone()),
            Descriptor::Pipe(_) => Err(EBADF),
        }
    }

    pub(super) fn metadata(&self, fd: i32) -> Result<Metadata> {
        match &self.entry(fd)?.open.descriptor {
            Descriptor::Pipe(end) => Ok(Metadata::new(NodeKind::Fifo, end.ino(), 0o600, 0)),
            _ => self.node(fd).map(|node| node.metadata()),
        }
    }

    pub(super) fn path_node(&self, fd: i32, path: &str, follow: bool) -> Result<NodeRef> {
        self.target(fd, path, follow || path.ends_with('/'))?
            .lookup()
            .map_err(errno)
    }

    fn dir_node(&self, fd: i32) -> Result<NodeRef> {
        match &self.entry(fd)?.open.descriptor {
            Descriptor::Directory(dir) => Ok(dir.lock().node.clone()),
            _ => Err(ENOTDIR),
        }
    }

    pub(super) fn chdir(&mut self, path: &str) -> Result {
        let node = self.path_node(AT_FDCWD, path, true)?;
        if node.metadata().kind != NodeKind::Directory {
            return Err(ENOTDIR);
        }
        self.cwd = node;
        Ok(0)
    }

    pub(super) fn fchdir(&mut self, fd: i32) -> Result {
        self.cwd = self.dir_node(fd)?;
        Ok(0)
    }

    pub(super) fn getcwd(&self, memory: &mut UserMemory, addr: usize, len: usize) -> Result {
        fsabi::getcwd(memory, addr, len, &self.root, &self.cwd)
    }

    pub(super) fn getdents64(
        &mut self,
        memory: &mut UserMemory,
        fd: i32,
        addr: usize,
        len: usize,
    ) -> Result {
        let Descriptor::Directory(dir) = &self.entry(fd)?.open.descriptor else {
            return Err(ENOTDIR);
        };
        let mut dir = dir.lock();
        let OpenDirectory { node, cursor } = &mut *dir;
        fsabi::getdents64(memory, addr, len, node, cursor)
    }

    pub(super) fn open(&mut self, fd: i32, path: &str, flags: usize, mode: u16) -> Result {
        let access = flags & O_ACCMODE;
        let writable = access != 0;
        let create = flags & O_CREAT != 0;
        let truncate = flags & O_TRUNC != 0;
        let exclusive = create && flags & O_EXCL != 0;
        if access == O_ACCMODE
            || flags
                & !(O_ACCMODE
                    | O_CREAT
                    | O_EXCL
                    | O_NOCTTY
                    | O_TRUNC
                    | O_APPEND
                    | O_NONBLOCK
                    | O_LARGEFILE
                    | O_DIRECTORY
                    | O_NOFOLLOW
                    | O_CLOEXEC)
                != 0
            || create && flags & O_DIRECTORY != 0
            || truncate && !writable
        {
            return Err(EINVAL);
        }
        let target = self.target(fd, path, !exclusive && flags & O_NOFOLLOW == 0)?;
        // Reserve a descriptor before creating or truncating any file.
        let slot = self.slot()?;
        let node = match target.lookup() {
            Ok(_) if exclusive => return Err(EEXIST),
            Ok(node) => node,
            Err(Error::NotFound) if create => match target {
                Target::Entry {
                    parent,
                    name,
                    trailing_slash: false,
                } => parent
                    .create_with_mode(name.as_ref(), NodeKind::File, mode & 0o7777)
                    .map_err(errno)?,
                _ => return Err(ENOENT),
            },
            Err(error) => return Err(errno(error)),
        };
        let metadata = node.metadata();
        if flags & O_DIRECTORY != 0 && metadata.kind != NodeKind::Directory {
            return Err(ENOTDIR);
        }
        let descriptor = match metadata.kind {
            NodeKind::Directory if writable || create => return Err(EISDIR),
            NodeKind::Directory => Descriptor::Directory(Mutex::new(OpenDirectory {
                node,
                cursor: fsabi::DirCursor::default(),
            })),
            NodeKind::File => {
                let node = match node.snapshot() {
                    Some(snapshot) => snapshot.map_err(errno)?,
                    None => node,
                };
                let file = File::new(node).map_err(errno)?;
                if truncate {
                    file.truncate(0).map_err(errno)?;
                }
                Descriptor::File(Mutex::new(file))
            }
            NodeKind::Symlink => return Err(ELOOP),
            NodeKind::CharacterDevice => match (metadata.rdev_major, metadata.rdev_minor) {
                (5, 0 | 1) => Descriptor::Tty(node),
                (1, 3) => Descriptor::Null(node),
                _ => return Err(ENODEV),
            },
            NodeKind::Fifo => return Err(ENODEV),
        };
        self.entries[slot] = Some(Fd::new(descriptor, flags));
        Ok(slot)
    }

    pub(super) fn close(&mut self, fd: i32) -> Result {
        self.entries
            .get_mut(fd as usize)
            .and_then(Option::take)
            .ok_or(EBADF)?;
        Ok(0)
    }

    pub(super) fn mkdir(&self, fd: i32, path: &str, mode: u16) -> Result {
        match self.target(fd, path, false)? {
            Target::Entry { parent, name, .. } => {
                parent
                    .create_with_mode(name.as_ref(), NodeKind::Directory, mode & 0o7777)
                    .map_err(errno)?;
                Ok(0)
            }
            Target::Node(_) => Err(EEXIST),
        }
    }

    pub(super) fn unlink(&self, fd: i32, path: &str, flags: usize) -> Result {
        let kind = match flags {
            0 => NodeKind::File,
            AT_REMOVEDIR => NodeKind::Directory,
            _ => return Err(EINVAL),
        };
        match self.target(fd, path, false)? {
            Target::Entry {
                parent,
                name,
                trailing_slash,
            } => {
                if trailing_slash && kind == NodeKind::File {
                    // A trailing slash requires a directory even for unlinkat.
                    let node = parent.lookup(name.as_ref()).map_err(errno)?;
                    return Err(if node.metadata().kind == NodeKind::Directory {
                        EISDIR
                    } else {
                        ENOTDIR
                    });
                }
                parent.unlink(name.as_ref(), kind).map_err(errno)?;
                Ok(0)
            }
            Target::Node(_) => Err(EINVAL),
        }
    }

    pub(super) fn symlink(&self, fd: i32, path: &str, target: &str) -> Result {
        match self.target(fd, path, false)? {
            Target::Entry {
                parent,
                name,
                trailing_slash: false,
            } => {
                parent.symlink(name.as_ref(), target).map_err(errno)?;
                Ok(0)
            }
            Target::Entry { .. } => Err(ENOENT),
            Target::Node(_) => Err(EEXIST),
        }
    }

    pub(super) fn readlink(&self, fd: i32, path: &str) -> Result<NodeRef> {
        let node = self.path_node(fd, path, false)?;
        if node.metadata().kind == NodeKind::Symlink {
            Ok(node)
        } else {
            Err(EINVAL)
        }
    }

    pub(super) fn seek(&mut self, fd: i32, offset: isize, whence: usize) -> Result {
        let file = match &self.entry(fd)?.open.descriptor {
            Descriptor::File(file) => file,
            Descriptor::Null(_) => return if whence <= 2 { Ok(0) } else { Err(EINVAL) },
            _ => return Err(ESPIPE),
        };
        let mut file = file.lock();
        let base = match whence {
            0 => 0,
            1 => file.offset(),
            2 => file.metadata().size,
            _ => return Err(EINVAL),
        };
        let offset = base
            .checked_add_signed(offset)
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or(EINVAL)?;
        file.seek(SeekFrom::Start(offset)).map_err(errno)
    }

    pub(super) fn truncate(&mut self, fd: i32, size: isize) -> Result {
        let open = &self.entry(fd)?.open;
        match &open.descriptor {
            Descriptor::File(file) => {
                if !open.writable() {
                    return Err(EBADF);
                }
                let size = usize::try_from(size).map_err(|_| EINVAL)?;
                file.lock().truncate(size).map_err(errno)?;
                Ok(0)
            }
            Descriptor::Directory(_) => Err(EISDIR),
            _ => Err(EBADF),
        }
    }

    pub(super) fn ready(&mut self, input: &mut ConsoleInput, fd: i32, events: u16) -> u16 {
        let Ok(entry) = self.entry(fd) else {
            return POLLNVAL;
        };
        let open = &entry.open;
        let ready = match &open.descriptor {
            Descriptor::Tty(_) => input.poll(events, open.readable(), open.writable()),
            Descriptor::Pipe(end) => end.ready(),
            _ => POLLIN | POLLRDNORM | POLLOUT | POLLWRNORM,
        };
        ready & (events | POLLERR | POLLHUP | POLLNVAL)
    }

    pub(super) fn read_wait_ready(
        &mut self,
        input: &mut ConsoleInput,
        memory: &UserMemory,
        fd: i32,
        addr: usize,
        len: usize,
        vectored: bool,
        timing: ReadWait,
    ) -> bool {
        let Ok(entry) = self.entry(fd) else {
            return true;
        };
        let open = &entry.open;
        if !open.readable() || open.nonblocking() {
            return true;
        }
        if matches!(open.descriptor, Descriptor::Tty(_)) {
            let len = if vectored {
                let Ok(len) = iov_total(memory, addr, len) else {
                    return true;
                };
                len
            } else {
                len
            };
            return input.ready_for(len, timing);
        }
        self.ready(input, fd, POLLIN) != 0
    }

    pub(super) fn write_wait_ready(
        &mut self,
        input: &mut ConsoleInput,
        memory: &UserMemory,
        fd: i32,
        addr: usize,
        len: usize,
        vectored: bool,
    ) -> bool {
        let Ok(entry) = self.entry(fd) else {
            return true;
        };
        let open = &entry.open;
        if !open.writable() || open.nonblocking() {
            return true;
        }
        if let Descriptor::Pipe(end) = &open.descriptor {
            let len = if vectored {
                let Ok(len) = iov_total(memory, addr, len) else {
                    return true;
                };
                len
            } else {
                len
            };
            // POLLOUT can be set even if this particular atomic write needs
            // more space than is free at the moment.
            return !matches!(end.lock().write_count(len, 0, false), Ok(None));
        }
        self.ready(input, fd, POLLOUT) != 0
    }

    fn check_open(&self, fd: i32, write: bool) -> Result<&OpenDescription> {
        let open = &self.entry(fd)?.open;
        if matches!(open.descriptor, Descriptor::Directory(_)) {
            return Err(EISDIR);
        }
        if if write {
            !open.writable()
        } else {
            !open.readable()
        } {
            return Err(EBADF);
        }
        Ok(open)
    }

    /// `None` means the descriptor would block before transferring any bytes.
    pub(super) fn read(
        &mut self,
        memory: &mut UserMemory,
        input: &mut ConsoleInput,
        fd: i32,
        addr: usize,
        len: usize,
        timing: ReadWait,
    ) -> Result<Option<usize>> {
        let open = self.check_open(fd, false)?;
        check_buffer(memory, addr, len, MapFlags::WRITE)?;
        open.read_into(memory, input, &[UserSlice { addr, len }], len, timing)
    }

    pub(super) fn readv(
        &mut self,
        memory: &mut UserMemory,
        input: &mut ConsoleInput,
        fd: i32,
        addr: usize,
        count: usize,
        timing: ReadWait,
    ) -> Result<Option<usize>> {
        let open = self.check_open(fd, false)?;
        let (iov, len) = IoVecs::read(memory, addr, count, MapFlags::WRITE)?;
        open.read_into(memory, input, iov.as_slice(), len, timing)
    }

    pub(super) fn write(
        &mut self,
        memory: &UserMemory,
        input: &mut ConsoleInput,
        fd: i32,
        addr: usize,
        len: usize,
    ) -> Result<Option<usize>> {
        let open = self.check_open(fd, true)?;
        check_buffer(memory, addr, len, MapFlags::READ)?;
        open.write_from(memory, input, &[UserSlice { addr, len }], len)
    }

    pub(super) fn writev(
        &mut self,
        memory: &UserMemory,
        input: &mut ConsoleInput,
        fd: i32,
        addr: usize,
        count: usize,
    ) -> Result<Option<usize>> {
        let open = self.check_open(fd, true)?;
        let (iov, len) = IoVecs::read(memory, addr, count, MapFlags::READ)?;
        open.write_from(memory, input, iov.as_slice(), len)
    }

    /// Resume a blocking pipe write at `done`; no iovec or descriptor is
    /// held on the suspended stack. The flag signals an unfinished request.
    pub(super) fn write_progress(
        &mut self,
        memory: &UserMemory,
        input: &mut ConsoleInput,
        fd: i32,
        addr: usize,
        len: usize,
        vectored: bool,
        done: usize,
    ) -> Result<Option<(usize, bool)>> {
        let open = self.check_open(fd, true)?;
        if let Descriptor::Pipe(end) = &open.descriptor {
            let nonblocking = open.nonblocking();
            if vectored {
                let (iov, total) = IoVecs::read(memory, addr, len, MapFlags::READ)?;
                return write_pipe(end, memory, iov.as_slice(), total, done, nonblocking);
            }
            check_buffer(memory, addr, len, MapFlags::READ)?;
            return write_pipe(
                end,
                memory,
                &[UserSlice { addr, len }],
                len,
                done,
                nonblocking,
            );
        }
        if done != 0 {
            return Err(EBADF);
        }
        let result = if vectored {
            self.writev(memory, input, fd, addr, len)
        } else {
            self.write(memory, input, fd, addr, len)
        }?;
        Ok(result.map(|count| (count, false)))
    }
}

impl OpenDescription {
    fn read_into(
        &self,
        memory: &mut UserMemory,
        input: &mut ConsoleInput,
        iov: &[UserSlice],
        len: usize,
        timing: ReadWait,
    ) -> Result<Option<usize>> {
        if len == 0 {
            return Ok(Some(0));
        }
        match &self.descriptor {
            Descriptor::Tty(_) => {
                let mut scatter = Scatter { iov, offset: 0 };
                input.read_into(len, self.nonblocking(), timing, |bytes| {
                    scatter.copy(memory, bytes)
                })
            }
            Descriptor::Null(_) => Ok(Some(0)),
            Descriptor::File(file) => {
                let mut file = file.lock();
                transfer(iov, len, |addr, count| {
                    file.read(output(memory, addr, count)).map_err(errno)
                })
                .map(Some)
            }
            Descriptor::Pipe(end) => {
                let mut pipe = end.lock();
                let Some(count) = pipe.read_count(len, self.nonblocking())? else {
                    return Ok(None);
                };
                transfer(iov, count, |addr, count| {
                    pipe.read(output(memory, addr, count));
                    Ok(count)
                })
                .map(Some)
            }
            Descriptor::Directory(_) => Err(EISDIR),
        }
    }

    fn write_from(
        &self,
        memory: &UserMemory,
        input: &mut ConsoleInput,
        iov: &[UserSlice],
        len: usize,
    ) -> Result<Option<usize>> {
        if len == 0 {
            return Ok(Some(0));
        }
        match &self.descriptor {
            Descriptor::Tty(_) => transfer(iov, len, |addr, count| {
                input.write(source(memory, addr, count));
                Ok(count)
            })
            .map(Some),
            Descriptor::Null(_) => Ok(Some(len)),
            Descriptor::File(file) => {
                let mut file = file.lock();
                if self.status.load(Relaxed) & O_APPEND != 0 {
                    file.seek(SeekFrom::End(0)).map_err(errno)?;
                }
                transfer(iov, len, |addr, count| {
                    file.write(source(memory, addr, count)).map_err(errno)
                })
                .map(Some)
            }
            Descriptor::Pipe(end) => write_pipe(end, memory, iov, len, 0, self.nonblocking())
                .map(|result| result.map(|(count, _)| count)),
            Descriptor::Directory(_) => Err(EISDIR),
        }
    }
}

fn seed_devices(root: &NodeRef) -> Result<NodeRef> {
    let dev = match root.lookup("dev") {
        Ok(dev) => dev,
        Err(Error::NotFound) => root
            .create_with_mode("dev", NodeKind::Directory, 0o755)
            .map_err(errno)?,
        Err(error) => return Err(errno(error)),
    };
    let device = |name, mode, major, minor| match dev.lookup(name) {
        Ok(node) => {
            let metadata = node.metadata();
            if metadata.kind == NodeKind::CharacterDevice
                && (metadata.rdev_major, metadata.rdev_minor) == (major, minor)
            {
                Ok(node)
            } else {
                Err(ENODEV)
            }
        }
        Err(Error::NotFound) => dev.mknod(name, mode, major, minor).map_err(errno),
        Err(error) => Err(errno(error)),
    };
    let console = device("console", 0o600, 5, 1)?;
    device("tty", 0o666, 5, 0)?;
    device("null", 0o666, 1, 3)?;
    Ok(console)
}

#[derive(Clone, Copy, Default)]
struct UserSlice {
    addr: usize,
    len: usize,
}

const WORD: usize = size_of::<usize>();
const IOV_SIZE: usize = 2 * WORD;
const IOV_INLINE: usize = 8;

enum IoVecs {
    Inline([UserSlice; IOV_INLINE], usize),
    Heap(Vec<UserSlice>),
}

impl IoVecs {
    fn read(
        memory: &UserMemory,
        addr: usize,
        count: usize,
        access: MapFlags,
    ) -> Result<(Self, usize)> {
        let iov = iov_range(memory, addr, count)?;
        let mut spans = if count <= IOV_INLINE {
            Self::Inline([UserSlice::default(); IOV_INLINE], count)
        } else {
            let mut spans = Vec::new();
            spans.try_reserve_exact(count).map_err(|_| ENOMEM)?;
            Self::Heap(spans)
        };
        let mut total = 0;
        for (index, addr) in iov.enumerate() {
            let span = read_span(memory, addr);
            total = sum_iov(total, span.len)?;
            check_buffer(memory, span.addr, span.len, access)?;
            match &mut spans {
                Self::Inline(array, _) => array[index] = span,
                Self::Heap(vec) => vec.push(span),
            }
        }
        Ok((spans, total))
    }

    fn as_slice(&self) -> &[UserSlice] {
        match self {
            Self::Inline(array, count) => &array[..*count],
            Self::Heap(vec) => vec,
        }
    }
}

fn iov_range(
    memory: &UserMemory,
    addr: usize,
    count: usize,
) -> Result<impl Iterator<Item = usize>> {
    if count > IOV_MAX {
        return Err(EINVAL);
    }
    let len = count * IOV_SIZE;
    check_buffer(memory, addr, len, MapFlags::READ)?;
    Ok((addr..addr + len).step_by(IOV_SIZE))
}

fn read_span(memory: &UserMemory, addr: usize) -> UserSlice {
    let first = memory.readable_chunk(addr).expect("validated iovec");
    let mut split = [0; IOV_SIZE];
    let bytes = if first.len() >= IOV_SIZE {
        &first[..IOV_SIZE]
    } else {
        split[..first.len()].copy_from_slice(first);
        split[first.len()..].copy_from_slice(source(
            memory,
            addr + first.len(),
            IOV_SIZE - first.len(),
        ));
        &split
    };
    UserSlice {
        addr: usize::from_ne_bytes(bytes[..WORD].try_into().unwrap()),
        len: usize::from_ne_bytes(bytes[WORD..].try_into().unwrap()),
    }
}

fn iov_total(memory: &UserMemory, addr: usize, count: usize) -> Result {
    iov_range(memory, addr, count)?
        .try_fold(0, |total, addr| sum_iov(total, read_span(memory, addr).len))
}

fn sum_iov(total: usize, len: usize) -> Result {
    total
        .checked_add(len)
        .filter(|&len| len <= isize::MAX as usize)
        .ok_or(EINVAL)
}

fn page_tail(addr: usize) -> usize {
    PAGE_SIZE - (addr & (PAGE_SIZE - 1))
}

fn output(memory: &mut UserMemory, addr: usize, count: usize) -> &mut [u8] {
    &mut memory.writable_chunk(addr).expect("validated user page")[..count]
}

fn source(memory: &UserMemory, addr: usize, count: usize) -> &[u8] {
    &memory.readable_chunk(addr).expect("validated user page")[..count]
}

/// A short operation ends the transfer; after any progress, return the bytes
/// already transferred rather than retrying or reporting a subsequent error.
fn transfer(iov: &[UserSlice], limit: usize, step: impl FnMut(usize, usize) -> Result) -> Result {
    transfer_from(iov, 0, limit, step)
}

fn transfer_from(
    iov: &[UserSlice],
    mut skip: usize,
    limit: usize,
    mut step: impl FnMut(usize, usize) -> Result,
) -> Result {
    let mut done = 0;
    for &UserSlice { addr, len } in iov {
        if skip >= len {
            skip -= len;
            continue;
        }
        let mut offset = core::mem::take(&mut skip);
        while done < limit && offset < len {
            let addr = addr + offset;
            let count = page_tail(addr).min(len - offset).min(limit - done);
            let transferred = match step(addr, count) {
                Ok(transferred) => transferred,
                Err(_) if done != 0 => return Ok(done),
                Err(error) => return Err(error),
            };
            done += transferred;
            if transferred != count {
                return Ok(done);
            }
            offset += transferred;
        }
        if done == limit {
            break;
        }
    }
    Ok(done)
}

fn write_pipe(
    end: &pipe::End,
    memory: &UserMemory,
    iov: &[UserSlice],
    len: usize,
    done: usize,
    nonblocking: bool,
) -> Result<Option<(usize, bool)>> {
    let mut pipe = end.lock();
    let Some(count) = pipe.write_count(len, done, nonblocking)? else {
        return Ok(None);
    };
    pipe.reserve_write(count)?;
    let written = transfer_from(iov, done, count, |addr, count| {
        pipe.write(source(memory, addr, count));
        Ok(count)
    })?;
    Ok(Some((written, !nonblocking && written < len - done)))
}

fn copy_out(memory: &mut UserMemory, mut addr: usize, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let count = page_tail(addr).min(bytes.len());
        output(memory, addr, count).copy_from_slice(&bytes[..count]);
        addr += count;
        bytes = &bytes[count..];
    }
}

struct Scatter<'a> {
    iov: &'a [UserSlice],
    offset: usize,
}

impl Scatter<'_> {
    fn copy(&mut self, memory: &mut UserMemory, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let &UserSlice { addr, len } = &self.iov[0];
            let count = (len - self.offset).min(bytes.len());
            copy_out(memory, addr + self.offset, &bytes[..count]);
            self.offset += count;
            bytes = &bytes[count..];
            if self.offset == len {
                self.iov = &self.iov[1..];
                self.offset = 0;
            }
        }
    }
}

fn check_buffer(memory: &UserMemory, addr: usize, len: usize, access: MapFlags) -> Result<()> {
    if len > isize::MAX as usize {
        return Err(EINVAL);
    }
    if !memory.permits(addr, len, access) {
        return Err(EFAULT);
    }
    Ok(())
}

pub(super) fn user_path(memory: &UserMemory, addr: usize) -> Result<Cow<'_, str>> {
    let first = memory.readable_chunk(addr).ok_or(EFAULT)?;
    if let Some(end) = first.iter().position(|&byte| byte == 0) {
        return core::str::from_utf8(&first[..end])
            .map(Cow::Borrowed)
            .map_err(|_| EINVAL);
    }
    // PATH_MAX is one page, so a noncontiguous pathname spans at most two.
    if first.len() == PATH_MAX {
        return Err(ENAMETOOLONG);
    }
    let next = addr.checked_add(first.len()).ok_or(EFAULT)?;
    let second = memory.readable_chunk(next).ok_or(EFAULT)?;
    let second = &second[..PATH_MAX - first.len()];
    let end = second
        .iter()
        .position(|&byte| byte == 0)
        .ok_or(ENAMETOOLONG)?;
    let mut path = Vec::new();
    path.try_reserve_exact(first.len() + end)
        .map_err(|_| ENOMEM)?;
    path.extend_from_slice(first);
    path.extend_from_slice(&second[..end]);
    String::from_utf8(path).map(Cow::Owned).map_err(|_| EINVAL)
}
