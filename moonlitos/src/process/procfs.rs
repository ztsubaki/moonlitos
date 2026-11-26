//! A boot-installed /proc overlay. Capture copies scheduler data before a
//! descriptor operation takes a mutable PCB borrow; proc nodes never acquire
//! the scheduler lock. Each open of a generated file freezes its bytes.

use alloc::{
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::fmt::{self, Write};
use spin::Mutex;

use crate::{
    hal::clock::{self, SECOND},
    mm::{self, PAGE_SIZE},
    vfs::fs::{self, DirEntry, Error, Metadata, Node, NodeKind, NodeRef, Result},
};

use super::{
    Pcb, Scheduler,
    system::{self, LOAD_SHIFT, ProcessInfo, Stats, ticks},
};

pub(super) struct Zombie {
    info: ProcessInfo,
    sid: usize,
    umask: u16,
}

impl Zombie {
    pub(super) fn new(process: &Pcb) -> Self {
        Self {
            info: process.info,
            sid: process.sid,
            umask: process.umask,
        }
    }
}

struct Task {
    pid: usize,
    parent: usize,
    pgid: usize,
    sid: usize,
    foreground_pgid: Option<usize>,
    info: ProcessInfo,
    state: char,
    umask: u16,
    exit_code: i32,
    threads: usize,
    virtual_pages: usize,
    resident_pages: usize,
    cmdline: Option<Arc<Vec<u8>>>,
}

struct Capture {
    system: Option<Stats>,
    pid: Option<usize>,
    tasks: Vec<Task>,
    tasks_valid: bool,
}

static CAPTURE: Mutex<Capture> = Mutex::new(Capture {
    system: None,
    pid: None,
    tasks: Vec::new(),
    tasks_valid: false,
});

pub(super) fn capture(scheduler: &Scheduler) {
    let mut data = CAPTURE.lock();
    data.system = Some(system::stats(scheduler));
    let current = scheduler.current.as_ref().map(|thread| thread.process);
    data.pid = current.and_then(|slot| scheduler.processes[slot].as_ref().map(|pcb| pcb.pid));
    data.tasks.clear();
    let n = scheduler
        .processes
        .iter()
        .flatten()
        .map(|pcb| {
            1 + pcb
                .children
                .iter()
                .filter(|child| child.zombie.is_some())
                .count()
        })
        .sum();
    data.tasks_valid = data.tasks.try_reserve(n).is_ok();
    if !data.tasks_valid {
        return;
    }
    for (slot, process) in scheduler.processes.iter().enumerate() {
        let Some(process) = process else { continue };
        let parent = process
            .parent
            .and_then(|(slot, pid)| {
                scheduler
                    .processes
                    .get(slot)?
                    .as_ref()
                    .filter(|pcb| pcb.pid == pid)
                    .map(|pcb| pcb.pid)
            })
            .unwrap_or(0);
        let state = if process.stopped {
            'T'
        } else if current == Some(slot) {
            'R'
        } else {
            'S'
        };
        let (virt, resident) = process.memory.page_counts();
        data.tasks.push(Task {
            pid: process.pid,
            parent,
            pgid: process.pgid,
            sid: process.sid,
            foreground_pgid: scheduler.input.foreground_pgid(process.sid),
            info: process.info,
            state,
            umask: process.umask,
            exit_code: 0,
            threads: process.live_threads,
            virtual_pages: virt + process.live_threads,
            resident_pages: resident + process.live_threads,
            cmdline: Some(process.cmdline.clone()),
        });
        for child in &process.children {
            if let Some(zombie) = &child.zombie {
                data.tasks.push(Task {
                    pid: child.pid,
                    parent: process.pid,
                    pgid: child.pgid,
                    sid: zombie.sid,
                    foreground_pgid: scheduler.input.foreground_pgid(zombie.sid),
                    info: zombie.info,
                    state: 'Z',
                    umask: zombie.umask,
                    exit_code: child.exit_status.unwrap_or_default(),
                    threads: 1,
                    virtual_pages: 0,
                    resident_pages: 0,
                    cmdline: None,
                });
            }
        }
    }
    data.tasks.sort_unstable_by_key(|task| task.pid);
    for thread in &scheduler.ready.users {
        let pid = scheduler.processes[thread.process].as_ref().unwrap().pid;
        let index = data
            .tasks
            .binary_search_by_key(&pid, |task| task.pid)
            .unwrap();
        if data.tasks[index].state == 'S' {
            data.tasks[index].state = 'R';
        }
    }
}

impl Capture {
    fn tasks(&self) -> Result<&[Task]> {
        self.tasks_valid
            .then_some(self.tasks.as_slice())
            .ok_or(Error::OutOfMemory)
    }

    fn task(&self, pid: usize) -> Result<&Task> {
        let tasks = self.tasks()?;
        tasks
            .binary_search_by_key(&pid, |task| task.pid)
            .map(|i| &tasks[i])
            .map_err(|_| Error::NotFound)
    }
}

#[derive(Clone, Copy)]
enum SystemFile {
    Uptime,
    Loadavg,
    Meminfo,
    Stat,
    Version,
    Cpuinfo,
    Mounts,
    Filesystems,
}
#[derive(Clone, Copy)]
enum TaskFile {
    Stat,
    Status,
    Statm,
    Comm,
    Cmdline,
}
#[derive(Clone, Copy)]
enum Report {
    System(SystemFile),
    Task(usize, TaskFile),
}

const SYSTEM_FILES: [(&str, SystemFile); 8] = [
    ("uptime", SystemFile::Uptime),
    ("loadavg", SystemFile::Loadavg),
    ("meminfo", SystemFile::Meminfo),
    ("stat", SystemFile::Stat),
    ("version", SystemFile::Version),
    ("cpuinfo", SystemFile::Cpuinfo),
    ("mounts", SystemFile::Mounts),
    ("filesystems", SystemFile::Filesystems),
];
const TASK_FILES: [(&str, TaskFile); 5] = [
    ("stat", TaskFile::Stat),
    ("status", TaskFile::Status),
    ("statm", TaskFile::Statm),
    ("comm", TaskFile::Comm),
    ("cmdline", TaskFile::Cmdline),
];

/// Named process inodes occupy the upper half; decimal PIDs never get reused
/// by the scheduler. Assigning inode IDs does not allocate per listed PID.
fn pid_ino(pid: usize, offset: usize) -> u64 {
    (1 << 63) | ((pid as u64) << 3) | offset as u64
}

struct PidText {
    bytes: [u8; 20],
    start: usize,
}

impl PidText {
    fn new(mut pid: usize) -> Self {
        let mut text = Self {
            bytes: [0; 20],
            start: 20,
        };
        loop {
            text.start -= 1;
            text.bytes[text.start] = b'0' + (pid % 10) as u8;
            pid /= 10;
            if pid == 0 {
                return text;
            }
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[self.start..]).unwrap()
    }
}

struct CachedPid {
    pid: usize,
    dir: NodeRef,
    self_link: NodeRef,
}

struct ProcRoot {
    fixed: [NodeRef; SYSTEM_FILES.len()],
    self_ino: u64,
    pid_nodes: Mutex<Vec<CachedPid>>,
    own: Weak<ProcNode>,
}

struct PidDir {
    pid: usize,
    files: [NodeRef; TASK_FILES.len()],
}

enum Content {
    Root(ProcRoot),
    Pid(PidDir),
    Report(Report),
    Open(Vec<u8>),
    SelfLink(PidText),
}

struct ProcNode {
    meta: Metadata,
    parent: Weak<dyn Node>,
    content: Content,
}

impl ProcNode {
    fn file(parent: Weak<dyn Node>, ino: u64, report: Report) -> NodeRef {
        Arc::new(Self {
            meta: Metadata::new(NodeKind::File, ino, 0o444, 0),
            parent,
            content: Content::Report(report),
        })
    }
}

impl ProcRoot {
    fn lookup(&self, name: &str) -> Result<NodeRef> {
        if let Some(index) = SYSTEM_FILES.iter().position(|(part, _)| *part == name) {
            return Ok(self.fixed[index].clone());
        }
        let state = CAPTURE.lock();
        let pid = if name == "self" {
            state.pid.ok_or(Error::NotFound)?
        } else {
            let pid = name.parse::<usize>().map_err(|_| Error::NotFound)?;
            if PidText::new(pid).as_str() != name {
                return Err(Error::NotFound);
            }
            pid
        };
        state.task(pid)?;
        let mut nodes = self.pid_nodes.lock();
        nodes.retain(|node| state.task(node.pid).is_ok());
        let index = if let Some(index) = nodes.iter().position(|node| node.pid == pid) {
            index
        } else {
            nodes.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            let root: Weak<dyn Node> = self.own.clone();
            let dir = Arc::<ProcNode>::new_cyclic(|this| ProcNode {
                meta: Metadata::new(NodeKind::Directory, pid_ino(pid, 0), 0o555, 0),
                parent: root.clone(),
                content: Content::Pid(PidDir {
                    pid,
                    files: core::array::from_fn(|i| {
                        ProcNode::file(
                            this.clone(),
                            pid_ino(pid, i + 1),
                            Report::Task(pid, TASK_FILES[i].1),
                        )
                    }),
                }),
            });
            let text = PidText::new(pid);
            let self_link = Arc::new(ProcNode {
                meta: Metadata::new(NodeKind::Symlink, self.self_ino, 0o777, text.as_str().len()),
                parent: root,
                content: Content::SelfLink(text),
            });
            nodes.push(CachedPid {
                pid,
                dir,
                self_link,
            });
            nodes.len() - 1
        };
        let node = &nodes[index];
        Ok(if name == "self" {
            node.self_link.clone()
        } else {
            node.dir.clone()
        })
    }
}

fn dirent(name: &str, meta: Metadata) -> Result<DirEntry> {
    Ok(DirEntry {
        name: fs::copy_name(name)?,
        ino: meta.ino,
        kind: meta.kind,
    })
}

impl Node for ProcNode {
    fn metadata(&self) -> Metadata {
        self.meta
    }

    fn parent(&self) -> Option<NodeRef> {
        self.parent.upgrade()
    }

    fn snapshot(&self) -> Option<Result<NodeRef>> {
        let Content::Report(report) = self.content else {
            return None;
        };
        Some(render(report).map(|bytes| {
            Arc::new(Self {
                // Like Linux procfs, generated files report zero st_size.
                meta: self.meta,
                parent: self.parent.clone(),
                content: Content::Open(bytes),
            }) as NodeRef
        }))
    }

    fn lookup(&self, name: &str) -> Result<NodeRef> {
        match &self.content {
            Content::Root(root) => root.lookup(name),
            Content::Pid(dir) => {
                CAPTURE.lock().task(dir.pid)?;
                let index = TASK_FILES
                    .iter()
                    .position(|(part, _)| *part == name)
                    .ok_or(Error::NotFound)?;
                Ok(dir.files[index].clone())
            }
            _ => Err(Error::NotDirectory),
        }
    }

    fn read_link(&self) -> Result<&str> {
        match &self.content {
            Content::SelfLink(text) => Ok(text.as_str()),
            _ => Err(Error::InvalidPath),
        }
    }

    fn create(&self, _name: &str, _kind: NodeKind) -> Result<NodeRef> {
        Err(Error::ReadOnly)
    }

    fn unlink(&self, _name: &str, _kind: NodeKind) -> Result<()> {
        Err(Error::ReadOnly)
    }

    fn read_dir(&self) -> Result<Vec<DirEntry>> {
        let mut entries = Vec::new();
        match &self.content {
            Content::Root(root) => {
                let state = CAPTURE.lock();
                let tasks = state.tasks()?;
                root.pid_nodes
                    .lock()
                    .retain(|node| state.task(node.pid).is_ok());
                entries
                    .try_reserve(tasks.len() + 1 + SYSTEM_FILES.len())
                    .map_err(|_| Error::OutOfMemory)?;
                for ((name, _), node) in SYSTEM_FILES.iter().zip(&root.fixed) {
                    entries.push(dirent(name, node.metadata())?);
                }
                entries.push(dirent(
                    "self",
                    Metadata::new(NodeKind::Symlink, root.self_ino, 0o777, 0),
                )?);
                for task in tasks {
                    let meta = Metadata::new(NodeKind::Directory, pid_ino(task.pid, 0), 0o555, 0);
                    entries.push(dirent(PidText::new(task.pid).as_str(), meta)?);
                }
            }
            Content::Pid(dir) => {
                CAPTURE.lock().task(dir.pid)?;
                entries
                    .try_reserve(TASK_FILES.len())
                    .map_err(|_| Error::OutOfMemory)?;
                for ((name, _), node) in TASK_FILES.iter().zip(&dir.files) {
                    entries.push(dirent(name, node.metadata())?);
                }
            }
            _ => return Err(Error::NotDirectory),
        }
        Ok(entries)
    }

    fn read_at(&self, offset: usize, buffer: &mut [u8]) -> Result<usize> {
        let render_buffer;
        let bytes = match &self.content {
            Content::Root(_) | Content::Pid(_) => return Err(Error::IsDirectory),
            Content::SelfLink(_) => return Err(Error::InvalidPath),
            Content::Open(bytes) => bytes,
            Content::Report(report) => {
                render_buffer = render(*report)?;
                &render_buffer
            }
        };
        let src = bytes.get(offset..).unwrap_or_default();
        let len = src.len().min(buffer.len());
        buffer[..len].copy_from_slice(&src[..len]);
        Ok(len)
    }

    fn write_at(&self, _offset: usize, _buffer: &[u8]) -> Result<usize> {
        Err(Error::ReadOnly)
    }

    fn truncate(&self, _size: usize) -> Result<()> {
        Err(Error::ReadOnly)
    }
}

struct RootOverlay {
    base: NodeRef,
    proc: NodeRef,
}

/// Mount proc at the real root with no mount syscall or disk dependency. A
/// placeholder archive /proc is shadowed; other entries remain writable.
pub(super) fn overlay(base: NodeRef) -> NodeRef {
    Arc::<RootOverlay>::new_cyclic(|root| RootOverlay {
        base,
        proc: Arc::<ProcNode>::new_cyclic(|this| ProcNode {
            meta: Metadata::new(NodeKind::Directory, fs::allocate_ino(), 0o555, 0),
            parent: root.clone(),
            content: Content::Root(ProcRoot {
                fixed: core::array::from_fn(|i| {
                    ProcNode::file(
                        this.clone(),
                        fs::allocate_ino(),
                        Report::System(SYSTEM_FILES[i].1),
                    )
                }),
                self_ino: fs::allocate_ino(),
                pid_nodes: Mutex::new(Vec::new()),
                own: this.clone(),
            }),
        }),
    })
}

impl Node for RootOverlay {
    fn metadata(&self) -> Metadata {
        self.base.metadata()
    }

    fn parent(&self) -> Option<NodeRef> {
        None
    }

    fn lookup(&self, name: &str) -> Result<NodeRef> {
        if name == "proc" {
            Ok(self.proc.clone())
        } else {
            self.base.lookup(name)
        }
    }

    fn create(&self, name: &str, kind: NodeKind) -> Result<NodeRef> {
        if name == "proc" {
            Err(Error::AlreadyExists)
        } else {
            self.base.create(name, kind)
        }
    }

    fn create_with_mode(&self, name: &str, kind: NodeKind, mode: u16) -> Result<NodeRef> {
        if name == "proc" {
            Err(Error::AlreadyExists)
        } else {
            self.base.create_with_mode(name, kind, mode)
        }
    }

    fn symlink(&self, name: &str, target: &str) -> Result<NodeRef> {
        if name == "proc" {
            Err(Error::AlreadyExists)
        } else {
            self.base.symlink(name, target)
        }
    }

    fn mknod(&self, name: &str, mode: u16, major: u32, minor: u32) -> Result<NodeRef> {
        if name == "proc" {
            Err(Error::AlreadyExists)
        } else {
            self.base.mknod(name, mode, major, minor)
        }
    }

    fn unlink(&self, name: &str, kind: NodeKind) -> Result<()> {
        if name == "proc" {
            Err(Error::ReadOnly)
        } else {
            self.base.unlink(name, kind)
        }
    }

    fn read_dir(&self) -> Result<Vec<DirEntry>> {
        let mut entries = self.base.read_dir()?;
        if let Some(entry) = entries.iter_mut().find(|entry| entry.name == "proc") {
            entry.ino = self.proc.metadata().ino;
            entry.kind = NodeKind::Directory;
        } else {
            entries.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            entries.push(dirent("proc", self.proc.metadata())?);
        }
        Ok(entries)
    }

    fn entry_name(&self, child: &NodeRef) -> Result<String> {
        if Arc::ptr_eq(child, &self.proc) {
            return fs::copy_name("proc");
        }
        let name = self.base.entry_name(child)?;
        if name == "proc" {
            Err(Error::NotFound)
        } else {
            Ok(name)
        }
    }

    fn read_at(&self, offset: usize, buffer: &mut [u8]) -> Result<usize> {
        self.base.read_at(offset, buffer)
    }

    fn write_at(&self, offset: usize, buffer: &[u8]) -> Result<usize> {
        self.base.write_at(offset, buffer)
    }

    fn truncate(&self, size: usize) -> Result<()> {
        self.base.truncate(size)
    }
}

#[derive(Default)]
struct Bytes(Vec<u8>);

impl Write for Bytes {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0.try_reserve(text.len()).map_err(|_| fmt::Error)?;
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

fn render(report: Report) -> Result<Vec<u8>> {
    let mut out = Bytes::default();
    let state = CAPTURE.lock();
    match report {
        Report::System(which) => system_file(
            which,
            state.system.as_ref().ok_or(Error::NotFound)?,
            &mut out,
        ),
        Report::Task(pid, which) => task_file(which, state.task(pid)?, &mut out),
    }
    .map_err(|_| Error::OutOfMemory)?;
    Ok(out.0)
}

fn system_file(file: SystemFile, s: &Stats, out: &mut Bytes) -> fmt::Result {
    match file {
        SystemFile::Uptime => writeln!(
            out,
            "{}.{:02} {}.{:02}",
            s.uptime_ns / SECOND,
            ticks(s.uptime_ns) % 100,
            s.idle_ns / SECOND,
            ticks(s.idle_ns) % 100
        ),
        SystemFile::Loadavg => {
            for load in s.load {
                let hundredths = (load * 100 + (1 << (LOAD_SHIFT - 1))) >> LOAD_SHIFT;
                write!(out, "{}.{:02} ", hundredths / 100, hundredths % 100)?;
            }
            writeln!(out, "{}/{} {}", s.runnable, s.threads, s.last_pid)
        }
        SystemFile::Meminfo => {
            let (total, free) = mm::memory_bytes();
            writeln!(
                out,
                "MemTotal:       {:8} kB\nMemFree:        {:8} kB\nMemAvailable:   {:8} kB\nBuffers:               0 kB\nCached:                0 kB\nSwapCached:            0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\nShmem:                 0 kB",
                total / 1024,
                free / 1024,
                free / 1024
            )
        }
        SystemFile::Stat => {
            for name in ["cpu ", "cpu0"] {
                writeln!(
                    out,
                    "{name} {} 0 {} {} 0 0 0 0 0 0",
                    ticks(s.cpu.user),
                    ticks(s.cpu.system),
                    ticks(s.idle_ns)
                )?;
            }
            if let Some(epoch) = clock::boot_realtime_ns() {
                writeln!(out, "btime {}", epoch.div_euclid(i128::from(SECOND)))?;
            }
            writeln!(
                out,
                "ctxt {}\nprocesses {}\nprocs_running {}\nprocs_blocked 0",
                s.switches, s.created, s.runnable
            )
        }
        SystemFile::Version => writeln!(
            out,
            "{} version {} ({}) {}",
            system::SYSNAME,
            system::RELEASE,
            system::NODENAME,
            system::VERSION
        ),
        SystemFile::Cpuinfo => writeln!(out, "processor\t: 0\narchitecture\t: {}", system::MACHINE),
        SystemFile::Mounts => out.write_str("rootfs / rootfs rw 0 0\nproc /proc proc ro 0 0\n"),
        SystemFile::Filesystems => out.write_str("nodev\trootfs\nnodev\tramfs\nnodev\tproc\n"),
    }
}

fn task_file(file: TaskFile, task: &Task, out: &mut Bytes) -> fmt::Result {
    let info = &task.info;
    match file {
        TaskFile::Comm => writeln!(out, "{}", info.name()),
        TaskFile::Cmdline => {
            if let Some(args) = &task.cmdline {
                out.0
                    .try_reserve_exact(args.len())
                    .map_err(|_| fmt::Error)?;
                out.0.extend_from_slice(args);
            }
            Ok(())
        }
        TaskFile::Statm => writeln!(
            out,
            "{} {} 0 0 0 0 0",
            task.virtual_pages, task.resident_pages
        ),
        TaskFile::Status => {
            let state = match task.state {
                'R' => "running",
                'S' => "sleeping",
                'T' => "stopped",
                _ => "zombie",
            };
            writeln!(
                out,
                "Name:\t{}\nUmask:\t{:04o}\nState:\t{} ({state})\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\nTracerPid:\t0\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nGroups:\t0\nVmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t{}",
                info.name(),
                task.umask,
                task.state,
                task.pid,
                task.pid,
                task.parent,
                task.virtual_pages * (PAGE_SIZE / 1024),
                task.resident_pages * (PAGE_SIZE / 1024),
                task.threads
            )
        }
        TaskFile::Stat => {
            // Fields 1-24 follow proc_pid_stat(5). The console is /dev/console
            // (5:1); an unattached process has tty_nr=0 and tpgid=-1.
            let tty_nr = if task.foreground_pgid.is_some() {
                (5 << 8) | 1
            } else {
                0
            };
            let tpgid = task.foreground_pgid.map_or(-1, |pgid| pgid as i64);
            write!(
                out,
                "{} ({}) {} {} {} {} {tty_nr} {tpgid} 0 0 0 0 0 {} {} {} {} 20 0 {} 0 {} {} {}",
                task.pid,
                info.name(),
                task.state,
                task.parent,
                task.pgid,
                task.sid,
                ticks(info.own.user),
                ticks(info.own.system),
                ticks(info.children.user),
                ticks(info.children.system),
                task.threads,
                ticks(info.start_ns),
                task.virtual_pages * PAGE_SIZE,
                task.resident_pages
            )?;
            // Address ranges, signal bitsets, and accounting fields 25-52.
            for field in 25..=52 {
                let value = match field {
                    25 => u64::MAX,
                    38 => 17,
                    52 => task.exit_code as u64,
                    _ => 0,
                };
                write!(out, " {value}")?;
            }
            out.write_char('\n')
        }
    }
}
