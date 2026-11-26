//! Single-core round robin of threads. Process resources live in the process
//! table; trap frames and saved kernel contexts live on their threads' stacks.

mod console;
mod elf;
mod exec;
mod fd;
mod fs_calls;
mod fsabi;
mod io;
mod job;
mod procfs;
mod signal;
mod signal_runtime;
mod syscall;
mod system;
mod tty;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use spin::Mutex;

use crate::{
    arch::{self, A0, A7, KernelContext, SP, Timer, TrapFrame},
    hal,
    mm::user::{KernelStack, SIGNAL_TRAMPOLINE, UserMemory, UserStack, activate_kernel},
    paging::MapFlags,
    vfs::{VFS, fs},
};

struct Pcb {
    pid: usize,
    pgid: usize,
    sid: usize,
    execed: bool,
    umask: u16,
    cmdline: alloc::sync::Arc<Vec<u8>>,
    info: system::ProcessInfo,
    stopped: bool,
    actions: signal::Actions,
    pending: signal::Pending,
    parent: Option<(usize, usize)>, // process slot, PID (guards against slot reuse)
    children: Vec<Child>,
    threads: Vec<ThreadRecord>,
    live_threads: usize,
    memory: UserMemory,
    files: fd::FdTable,
}

struct ThreadRecord {
    tid: usize,
    value: Option<usize>,
    joiner: Option<usize>,
    detached: bool,
}

impl ThreadRecord {
    fn new(tid: usize) -> Self {
        Self {
            tid,
            value: None,
            joiner: None,
            detached: false,
        }
    }
}

struct Tcb {
    tid: usize,
    process: usize,
    signals: signal::State,
    saved_poll_mask: Option<signal::Mask>,
    clear_tid: usize,
    cpu_times: system::CpuTimes,
    sp: usize,
    user_stack: UserStack,
    _kernel_stack: KernelStack,
}

impl Tcb {
    fn new(
        tid: usize,
        process: usize,
        user_stack: UserStack,
        kernel_stack: KernelStack,
        user: &TrapFrame,
    ) -> Self {
        // The initial switch restores a synthetic kernel frame, then returns
        // to the shared user-return stub with SP pointing at its trap frame.
        let sp = unsafe {
            let trap = (kernel_stack.top() as *mut TrapFrame).sub(1);
            trap.copy_from_nonoverlapping(user, 1);
            KernelContext::seed(trap as usize, arch::batch_first_user as *const () as usize)
        };
        Self {
            tid,
            process,
            signals: signal::State::new(),
            saved_poll_mask: None,
            clear_tid: 0,
            cpu_times: system::CpuTimes::default(),
            sp,
            user_stack,
            _kernel_stack: kernel_stack,
        }
    }
}

struct Child {
    pid: usize,
    pgid: usize,
    event: Option<i32>,
    exit_status: Option<i32>,
    times: system::CpuTimes,
    zombie: Option<procfs::Zombie>,
}

#[derive(Clone, Copy)]
enum Wait {
    Io(io::WaitIo),
    Poll(io::PollWait),
    Sleep(u64),
    Child(i32, usize),
    Join(usize),
}

fn matches_pid(request: i32, own_group: usize, child: &Child) -> bool {
    match request {
        -1 => true,
        0 => own_group == child.pgid,
        n if n < 0 => n.unsigned_abs() as usize == child.pgid,
        n => n as usize == child.pid,
    }
}

enum Stop {
    Yield,
    Preempt,
    Park,
    Signaled(u8),
    Block(Wait),
    Exit(i32),
    ExitThread {
        value: usize,
        status: i32,
    },
    Fault {
        pc: usize,
        cause: usize,
        address: usize,
    },
}

impl Stop {
    fn requeue(&self) -> bool {
        matches!(self, Self::Yield | Self::Preempt)
    }
}

struct IdleThread {
    sp: usize,
    _stack: KernelStack,
}

impl IdleThread {
    fn new() -> Self {
        let stack = KernelStack::new().expect("cannot allocate idle stack");
        let sp = unsafe { KernelContext::seed(stack.top(), idle_main as *const () as usize) };
        Self { sp, _stack: stack }
    }
}

struct ReadyQueue {
    users: VecDeque<Tcb>,
    // Permanent fallback, never popped, requeued, or counted as user work.
    idle: Option<IdleThread>,
}

struct Scheduler {
    processes: Vec<Option<Pcb>>,
    ready: ReadyQueue,
    waiting: VecDeque<(Wait, Tcb)>,
    input: console::ConsoleInput,
    current: Option<Tcb>,
    stopped: Option<Stop>,
    sp: usize,
    timer: Option<Timer>,
    next_pid: usize,
}

static SCHEDULER: Mutex<Scheduler> = Mutex::new(Scheduler {
    processes: Vec::new(),
    ready: ReadyQueue {
        users: VecDeque::new(),
        idle: None,
    },
    waiting: VecDeque::new(),
    input: console::ConsoleInput::new(),
    current: None,
    stopped: None,
    sp: 0,
    timer: None,
    next_pid: 2,
});

impl Scheduler {
    fn process_slot(&mut self) -> Option<usize> {
        if let Some(slot) = self.processes.iter().position(Option::is_none) {
            return Some(slot);
        }
        self.processes.try_reserve(1).ok()?;
        let slot = self.processes.len();
        self.processes.push(None);
        Some(slot)
    }

    fn current_process(&mut self) -> &mut Pcb {
        let slot = self.current.as_ref().expect("no current thread").process;
        self.processes[slot]
            .as_mut()
            .expect("thread without a process")
    }

    fn reserve_thread(&mut self) -> Result<(), usize> {
        // A running thread already occupies a reserved slot; add one for
        // the new thread and retain room for every blocked thread to wake.
        self.ready
            .users
            .try_reserve(self.waiting.len() + 2)
            .map_err(|_| ENOMEM)
    }

    // Call only after dropping the old address space. Suspended syscall
    // stacks hold no locks or owned resources that need unwinding.
    fn remove_siblings(&mut self, slot: usize) {
        self.ready.users.retain(|task| task.process != slot);
        self.waiting.retain(|(_, task)| task.process != slot);
    }

    fn wake_waiters(&mut self) {
        let mut index = 0;
        self.pump_terminal();
        while let Some((reason, task)) = self.waiting.get(index) {
            let pcb = self.processes[task.process].as_mut().unwrap();
            let ready = signal_runtime::deliverable(task, pcb)
                || match *reason {
                    Wait::Io(io) => io.ready(pcb, &mut self.input),
                    Wait::Poll(poll) => poll.ready(pcb, &mut self.input),
                    Wait::Sleep(deadline) => system::monotonic_ns() >= deadline,
                    Wait::Child(pid, options) => {
                        let mut matches = pcb
                            .children
                            .iter()
                            .filter(|child| matches_pid(pid, pcb.pgid, child))
                            .peekable();
                        matches.peek().is_none()
                            || matches.any(|child| child_status(child, options).is_some())
                    }
                    Wait::Join(tid) => self.processes[task.process]
                        .as_ref()
                        .unwrap()
                        .threads
                        .iter()
                        .any(|thread| thread.tid == tid && thread.value.is_some()),
                };
            if ready {
                let (_, task) = self.waiting.remove(index).unwrap();
                self.ready.users.push_back(task);
            } else {
                index += 1;
            }
        }
    }

    fn pump_terminal(&mut self) {
        self.input.pump();
        while let Some(event) = self.input.take_signal() {
            self.signal_terminal(event.pgid, event.signal);
        }
    }

    fn child_exited(&mut self, process: &Pcb, status: i32) {
        self.child_changed(
            process.parent,
            process.pid,
            status,
            Some((process.info.total_times(), procfs::Zombie::new(process))),
        );
    }
}

const WNOHANG: usize = 1;
const WUNTRACED: usize = 2;
const WCONTINUED: usize = 8;

fn child_status(child: &Child, options: usize) -> Option<i32> {
    child.exit_status.or_else(|| {
        child.event.filter(|&event| {
            options
                & (if event == 0xffff {
                    WCONTINUED
                } else {
                    WUNTRACED
                })
                != 0
        })
    })
}
const ECHILD: usize = (-10isize) as usize;
const EFAULT: usize = (-14isize) as usize;

const ESRCH: usize = (-3isize) as usize;
const EDEADLK: usize = (-35isize) as usize;
const SIGCHLD: usize = 17;
const ENOMEM: usize = (-12isize) as usize;
const EAGAIN: usize = (-11isize) as usize;
const EINVAL: usize = (-22isize) as usize;

pub(crate) fn boot(timer: Timer) -> ! {
    // Install the timer trap path before entering any thread, including idle.
    let status = unsafe { arch::batch_init() };
    {
        let mut scheduler = SCHEDULER.lock();
        scheduler.timer = Some(timer);
        scheduler.ready.idle = Some(IdleThread::new());
    }
    // Boot registers all filesystem objects before this point. Select the
    // first usable /init without allowing a missing or rejected one to mask
    // another filesystem's candidate. Drop the VFS lock before user entry.
    let boot_image = VFS.lock().filesystems().iter().find_map(|filesystem| {
        let root = filesystem.root();
        match root.lookup("init") {
            Ok(node) => match exec::boot_image(node.as_ref()) {
                Ok(image) => Some((root, image)),
                Err(error) => {
                    log::warn!("Rejected /init: {error:?}");
                    None
                }
            },
            Err(fs::Error::NotFound) => None,
            Err(error) => {
                log::warn!("Cannot look up /init: {error:?}");
                None
            }
        }
    });
    if let Some((root, image)) = boot_image {
        #[cfg(feature = "boot-checks")]
        fsabi::run_tests();
        let files = {
            let mut vfs = VFS.lock();
            vfs.mount_root(procfs::overlay(root));
            fd::FdTable::new(vfs.root().expect("rootfs just mounted").clone())
        };
        let Ok(files) = files else {
            log::warn!("Cannot allocate /init fd table");
            drop(image);
            schedule();
        };
        log::info!("Mounted rootfs at /");
        let frame = TrapFrame::user_entry(image.entry, image.stack, status);
        if SCHEDULER.lock().ready.users.try_reserve(1).is_err() {
            log::warn!("Cannot allocate run queue");
            drop(image);
            drop(files);
            schedule();
        }
        let mut scheduler = SCHEDULER.lock();
        if let Some(slot) = scheduler.process_slot()
            && let Ok(kernel_stack) = KernelStack::new()
        {
            let mut threads = Vec::new();
            if threads.try_reserve(1).is_ok() {
                threads.push(ThreadRecord::new(1));
                scheduler.input.attach(1, 1);
                scheduler.processes[slot] = Some(Pcb {
                    pid: 1,
                    pgid: 1,
                    sid: 1,
                    execed: false,
                    umask: 0o022,
                    cmdline: image.cmdline,
                    info: system::ProcessInfo::new("init"),
                    stopped: false,
                    actions: signal::Actions::new(),
                    pending: signal::Pending::new(),
                    parent: None,
                    children: Vec::new(),
                    threads,
                    live_threads: 1,
                    memory: image.memory,
                    files,
                });
                system::task_created();
                scheduler.ready.users.push_back(Tcb::new(
                    1,
                    slot,
                    image.user_stack,
                    kernel_stack,
                    &frame,
                ));
                log::info!(
                    "Queued /init as PID 1: pc={:#x} sp={:#x}",
                    frame.pc,
                    frame.gpr[SP]
                );
            } else {
                log::warn!("Cannot allocate /init thread record");
            }
        } else {
            log::warn!("Cannot allocate /init process or kernel stack");
        }
    } else {
        log::warn!("No usable /init");
    }
    schedule()
}

extern "C" fn idle_main() -> ! {
    loop {
        // Dispatch armed the one-shot timer. Only this thread halts in kernel mode.
        unsafe { arch::batch_idle() };
        let (save_sp, scheduler_sp) = {
            let mut scheduler = SCHEDULER.lock();
            let sp = scheduler.sp;
            let idle = scheduler.ready.idle.as_mut().expect("missing idle thread");
            (&raw mut idle.sp, sp)
        };
        unsafe { arch::batch_switch(save_sp, scheduler_sp) };
    }
}

fn schedule() -> ! {
    let mut active_process = None;
    loop {
        let (save_sp, next_sp, timer, idle) = {
            let mut scheduler = SCHEDULER.lock();
            scheduler.wake_waiters();
            let timer = scheduler.timer.expect("scheduler timer not initialized");
            let position = scheduler
                .ready
                .users
                .iter()
                .position(|task| !scheduler.processes[task.process].as_ref().unwrap().stopped);
            let (next_sp, idle) =
                if let Some(next) = position.and_then(|i| scheduler.ready.users.remove(i)) {
                    if active_process != Some(next.process) {
                        let process = scheduler.processes[next.process]
                            .as_ref()
                            .expect("thread without a process");
                        unsafe { process.memory.activate() };
                        active_process = Some(next.process);
                    }
                    let sp = next.sp;
                    scheduler.current = Some(next);
                    system::enter_task(&mut scheduler);
                    (sp, false)
                } else {
                    if scheduler.waiting.is_empty() && scheduler.ready.users.is_empty() {
                        break; // Retain batch shutdown once all user work is gone.
                    }
                    if active_process.take().is_some() {
                        activate_kernel();
                    }
                    (
                        scheduler
                            .ready
                            .idle
                            .as_ref()
                            .expect("missing idle thread")
                            .sp,
                        true,
                    )
                };
            (&raw mut scheduler.sp, next_sp, timer, idle)
        };
        // The assembly stores the old SP before loading the new one. No
        // guard or borrow of the scheduler crosses either direction.
        timer.arm();
        if idle {
            system::enter_idle();
        }
        unsafe { arch::batch_switch(save_sp, next_sp) };
        if idle {
            system::leave_idle();
            continue; // Idle has no user PCB or stop reason; poll waiters again.
        }

        let (stopped, thread, process) = {
            let mut scheduler = SCHEDULER.lock();
            let stopped = scheduler
                .stopped
                .take()
                .expect("task switched without a reason");
            let thread = scheduler
                .current
                .take()
                .expect("task switched without a TCB");
            if stopped.requeue() || matches!(stopped, Stop::Park) {
                // The slot vacated by this thread is reserved while it runs.
                scheduler.ready.users.push_back(thread);
                continue;
            }
            if let Stop::Block(reason) = stopped {
                scheduler.waiting.push_back((reason, thread));
                continue;
            }
            let stopped = if let Stop::ExitThread { value, status } = stopped {
                let process = scheduler.processes[thread.process].as_mut().unwrap();
                if thread.clear_tid != 0 {
                    write_user(&mut process.memory, thread.clear_tid, &0u32.to_ne_bytes());
                }
                process.live_threads -= 1;
                if process.live_threads != 0 {
                    thread.user_stack.unmap(&mut process.memory);
                    let index = process
                        .threads
                        .iter()
                        .position(|record| record.tid == thread.tid)
                        .unwrap();
                    if process.threads[index].detached {
                        process.threads.swap_remove(index);
                    } else {
                        process.threads[index].value = Some(value);
                    }
                    continue; // TCB drops on the scheduler stack; PCB stays live.
                }
                Stop::Exit(status)
            } else {
                stopped
            };
            let mut process = scheduler.processes[thread.process]
                .take()
                .expect("thread without a process");
            let status = match stopped {
                Stop::Exit(status) => (status & 0xff) << 8,
                Stop::Signaled(signal) => i32::from(signal),
                Stop::Fault { cause, .. } => i32::from(job::fault_signal(cause)),
                _ => unreachable!(),
            };
            scheduler.child_exited(&process, status);
            if process.sid == process.pid {
                scheduler.input.detach(process.sid);
            }
            scheduler.adopt(&mut process);
            (stopped, thread, process)
        };
        // Neither a live kernel SP nor an active root may be freed.
        activate_kernel();
        active_process = None;
        let pid = process.pid;
        drop(process);
        // The root is gone: no sibling can access any of these stacks.
        {
            let mut scheduler = SCHEDULER.lock();
            scheduler.remove_siblings(thread.process);
        }
        drop(thread);
        match stopped {
            Stop::Exit(status) => log::info!("Process {pid} exited with status {status}"),
            Stop::Signaled(signal) => log::info!("Process {pid} killed by signal {signal}"),
            Stop::Fault { pc, cause, address } => {
                log::error!(
                    "Fatal user exception in PID {pid}: pc={pc:#x} cause={cause:#x} badaddr={address:#x}"
                );
            }
            Stop::Yield | Stop::Preempt | Stop::Park | Stop::Block(_) | Stop::ExitThread { .. } => {
                unreachable!()
            }
        }
    }
    log::info!("No runnable or waiting process; shutting down");
    hal::shutdown()
}

fn suspend(reason: Stop) -> Result<(), usize> {
    let (save_sp, scheduler_sp) = {
        let mut scheduler = SCHEDULER.lock();
        if reason.requeue() && scheduler.ready.users.is_empty() && scheduler.waiting.is_empty() {
            if matches!(reason, Stop::Preempt) {
                scheduler
                    .timer
                    .expect("scheduler timer not initialized")
                    .arm();
            }
            return Ok(());
        }
        if matches!(reason, Stop::Block(_)) && scheduler.waiting.try_reserve(1).is_err() {
            return Err(ENOMEM);
        }
        scheduler.stopped = Some(reason);
        let sp = scheduler.sp;
        system::leave_task(&mut scheduler);
        let current = scheduler.current.as_mut().expect("suspend without a TCB");
        (&raw mut current.sp, sp)
    };
    // The scheduler cannot move the current TCB until its SP is saved.
    unsafe { arch::batch_switch(save_sp, scheduler_sp) };
    Ok(())
}

fn fork(frame: &TrapFrame) -> usize {
    // With no clone flags, the parent-TID, TLS and child-TID operands are ignored.
    if frame.gpr[A0] != SIGCHLD || frame.gpr[A0 + 1] != 0 {
        return EINVAL;
    }
    let mut scheduler = SCHEDULER.lock();
    let pid = scheduler.next_pid;
    if pid > i32::MAX as usize {
        return EAGAIN;
    }
    if scheduler.reserve_thread().is_err() {
        return ENOMEM;
    }
    let Some(slot) = scheduler.process_slot() else {
        return ENOMEM;
    };
    let parent_slot = scheduler.current.as_ref().unwrap().process;
    if scheduler.reserve_reaper(parent_slot).is_err() {
        return ENOMEM;
    }
    let inherited_signals = scheduler.current.as_ref().unwrap().signals.fork();
    let parent = scheduler.current_process();
    if parent.children.try_reserve(1).is_err() {
        return ENOMEM;
    }
    let parent_key = (parent_slot, parent.pid);
    let (pgid, sid, umask) = (parent.pgid, parent.sid, parent.umask);
    let cmdline = parent.cmdline.clone();
    let Ok(actions) = parent.actions.fork() else {
        return ENOMEM;
    };
    let info = system::ProcessInfo::from_fork(parent.info);
    let Ok(files) = parent.files.fork() else {
        return ENOMEM;
    };
    let Ok(mut memory) = parent.memory.fork() else {
        return ENOMEM;
    };
    // Fork preserves the virtual address space, but only the calling thread
    // gets a TCB in the child. Sibling stacks become ordinary pages.
    for sibling in scheduler
        .ready
        .users
        .iter()
        .chain(scheduler.waiting.iter().map(|(_, task)| task))
    {
        if sibling.process == parent_slot && sibling.user_stack.copy_as_data(&mut memory).is_err() {
            return ENOMEM;
        }
    }
    let Ok(kernel_stack) = KernelStack::new() else {
        return ENOMEM;
    };
    let mut threads = Vec::new();
    if threads.try_reserve(1).is_err() {
        return ENOMEM;
    }
    let Ok(user_stack) = scheduler.current.as_ref().unwrap().user_stack.fork() else {
        return ENOMEM;
    };
    // The new TCB owns the successful mapping until this root is removed.
    if unsafe { user_stack.map(&mut memory) }.is_err() {
        return ENOMEM;
    }
    threads.push(ThreadRecord::new(pid));
    let mut child_frame = *frame;
    child_frame.gpr[A0] = 0;
    scheduler.current_process().children.push(Child {
        pid,
        pgid,
        event: None,
        times: system::CpuTimes::default(),
        zombie: None,
        exit_status: None,
    });
    scheduler.processes[slot] = Some(Pcb {
        pid,
        pgid,
        sid,
        execed: false,
        umask,
        cmdline,
        info,
        stopped: false,
        actions,
        pending: signal::Pending::new(),
        parent: Some(parent_key),
        children: Vec::new(),
        threads,
        live_threads: 1,
        memory,
        files,
    });
    let mut child = Tcb::new(pid, slot, user_stack, kernel_stack, &child_frame);
    child.signals = inherited_signals;
    scheduler.ready.users.push_back(child);
    scheduler.next_pid += 1;
    system::task_created();
    pid
}

fn execve(frame: &mut TrapFrame) -> Result<(), isize> {
    let mut scheduler = SCHEDULER.lock();
    procfs::capture(&scheduler);
    let slot = scheduler.current.as_ref().unwrap().process;
    let pcb = scheduler.current_process();
    let image = exec::load(
        &pcb.files,
        &pcb.memory,
        frame.gpr[A0],
        frame.gpr[A0 + 1],
        frame.gpr[A0 + 2],
    )?;
    // All fallible work is complete. The kernel stack and PID are unchanged.
    pcb.info.set_name(image.name());
    pcb.cmdline = image.cmdline;
    let old = core::mem::replace(&mut pcb.memory, image.memory);
    // SAFETY: both roots share the supervisor mappings and the PCB owns the
    // new one until the scheduler switches away from it.
    unsafe { pcb.memory.activate() };
    arch::sync_user_text();
    *frame = TrapFrame::user_entry(image.entry, image.stack, frame.status);
    pcb.files.close_on_exec();
    pcb.execed = true;
    pcb.actions.reset_for_exec();
    pcb.threads.clear();
    pcb.threads.push(ThreadRecord::new(pcb.pid));
    pcb.live_threads = 1;
    let pid = pcb.pid;
    drop(old);
    let current = scheduler.current.as_mut().unwrap();
    current.tid = pid;
    current.clear_tid = 0;
    current.saved_poll_mask = None;
    current.signals.reset_for_exec();
    current.user_stack = image.user_stack;
    scheduler.remove_siblings(slot);
    Ok(())
}

fn wait4(pid: i32, status: usize, options: usize, rusage: usize) -> usize {
    if options & !(WNOHANG | WUNTRACED | WCONTINUED) != 0 {
        return EINVAL;
    }
    loop {
        {
            let mut scheduler = SCHEDULER.lock();
            let task = scheduler.current_process();
            let mut has_child = false;
            let exited = task.children.iter().position(|child| {
                if matches_pid(pid, task.pgid, child) {
                    has_child = true;
                    child_status(child, options).is_some()
                } else {
                    false
                }
            });
            if let Some(index) = exited {
                let code = child_status(&task.children[index], options).unwrap();
                if rusage != 0
                    && !system::write_rusage(&mut task.memory, rusage, task.children[index].times)
                {
                    return EFAULT;
                }
                if status != 0 && !write_user(&mut task.memory, status, &code.to_ne_bytes()) {
                    return EFAULT;
                }
                if task.children[index].exit_status.is_some() {
                    let child = task.children.swap_remove(index);
                    task.info.reap(child.times);
                    return child.pid;
                }
                task.children[index].event = None;
                return task.children[index].pid;
            }
            if !has_child {
                return ECHILD;
            }
            if options == WNOHANG {
                return 0;
            }
        }
        if interrupted() {
            return (-4isize) as usize;
        }
        if let Err(error) = suspend(Stop::Block(Wait::Child(pid, options))) {
            return error;
        }
    }
}

fn write_user(memory: &mut UserMemory, addr: usize, mut bytes: &[u8]) -> bool {
    if !memory.permits(addr, bytes.len(), MapFlags::WRITE) {
        return false;
    }
    let mut cursor = addr;
    while !bytes.is_empty() {
        let page = memory
            .writable_chunk(cursor)
            .expect("validated user destination");
        let count = page.len().min(bytes.len());
        page[..count].copy_from_slice(&bytes[..count]);
        bytes = &bytes[count..];
        cursor += count;
    }
    true
}

fn read_user(memory: &UserMemory, addr: usize, mut bytes: &mut [u8]) -> bool {
    if !memory.permits(addr, bytes.len(), MapFlags::READ) {
        return false;
    }
    let mut cursor = addr;
    while !bytes.is_empty() {
        let page = memory
            .readable_chunk(cursor)
            .expect("validated user source");
        let count = page.len().min(bytes.len());
        bytes[..count].copy_from_slice(&page[..count]);
        bytes = &mut bytes[count..];
        cursor += count;
    }
    true
}

fn interrupted() -> bool {
    let scheduler = SCHEDULER.lock();
    let task = scheduler.current.as_ref().unwrap();
    signal_runtime::deliverable(task, scheduler.processes[task.process].as_ref().unwrap())
}

fn create_thread(frame: &TrapFrame) -> usize {
    let mut scheduler = SCHEDULER.lock();
    let tid = scheduler.next_pid;
    if tid > i32::MAX as usize {
        return EAGAIN;
    }
    let slot = scheduler.current.as_ref().unwrap().process;
    let inherited = scheduler.current.as_ref().unwrap().signals.for_thread();
    let start = frame.gpr[A0];
    let trampoline = frame.gpr[A0 + 2];
    let align = if cfg!(target_arch = "riscv64") { 2 } else { 4 };
    let process = scheduler.current_process();
    if [start, trampoline]
        .into_iter()
        .any(|pc| pc % align != 0 || !process.memory.executable(pc))
    {
        return EINVAL;
    }
    let Some(base) = process.memory.free_stack_slot() else {
        return EAGAIN;
    };
    if process.threads.try_reserve(1).is_err() || scheduler.reserve_thread().is_err() {
        return ENOMEM;
    }
    let Ok(kernel_stack) = KernelStack::new() else {
        return ENOMEM;
    };
    let Ok(user_stack) = UserStack::new(base) else {
        return ENOMEM;
    };
    let process = scheduler.current_process();
    // After the map succeeds, the published TCB owns it until exit or exec.
    if unsafe { user_stack.map(&mut process.memory) }.is_err() {
        return ENOMEM;
    }
    process.memory.flush_pending();
    let mut user = TrapFrame::user_entry(trampoline, user_stack.top(), frame.status);
    user.gpr[A0] = start;
    user.gpr[A0 + 1] = frame.gpr[A0 + 1];
    process.threads.push(ThreadRecord::new(tid));
    process.live_threads += 1;
    let mut task = Tcb::new(tid, slot, user_stack, kernel_stack, &user);
    task.signals = inherited;
    scheduler.ready.users.push_back(task);
    system::task_created();
    scheduler.next_pid += 1;
    tid
}

fn join_thread(tid: usize, result: usize) -> usize {
    loop {
        {
            let mut scheduler = SCHEDULER.lock();
            let own_tid = scheduler.current.as_ref().unwrap().tid;
            if tid == own_tid {
                return EDEADLK;
            }
            let process = scheduler.current_process();
            let Some(index) = process.threads.iter().position(|entry| entry.tid == tid) else {
                return ESRCH;
            };
            let record = &mut process.threads[index];
            if record.detached || record.joiner.is_some_and(|joiner| joiner != own_tid) {
                return EINVAL;
            }
            if let Some(value) = record.value {
                if result != 0 && !write_user(&mut process.memory, result, &value.to_ne_bytes()) {
                    record.joiner = None;
                    return EFAULT;
                }
                process.threads.swap_remove(index);
                return 0;
            }
            record.joiner = Some(own_tid);
        }
        let result = if interrupted() {
            Err((-4isize) as usize)
        } else {
            suspend(Stop::Block(Wait::Join(tid)))
        };
        if let Err(error) = result {
            SCHEDULER
                .lock()
                .current_process()
                .threads
                .iter_mut()
                .find(|entry| entry.tid == tid)
                .unwrap()
                .joiner = None;
            return error;
        }
    }
}

fn detach_thread(tid: usize) -> usize {
    let mut scheduler = SCHEDULER.lock();
    let process = scheduler.current_process();
    let Some(index) = process.threads.iter().position(|entry| entry.tid == tid) else {
        return ESRCH;
    };
    let record = &mut process.threads[index];
    if record.detached || record.joiner.is_some() {
        return EINVAL;
    }
    if record.value.is_some() {
        process.threads.swap_remove(index);
    } else {
        record.detached = true;
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn batch_trap(frame: &mut TrapFrame) {
    system::enter_kernel(&mut SCHEDULER.lock());
    if Timer::is_irq(frame.cause) {
        SCHEDULER.lock().pump_terminal();
        // Leave the interrupted PC and all user registers unchanged.
        suspend(Stop::Preempt).expect("preemption cannot block");
    } else if !frame.is_syscall() {
        let signo = signal::Signal::new(job::fault_signal(frame.cause) as usize).unwrap();
        let address = if matches!(signo.number(), 4 | 5) {
            frame.pc
        } else {
            frame.bad_addr
        };
        if signal_runtime::deliver_fault(frame, signo, signal::Info::fault(1, address)) {
            return;
        }
        suspend(Stop::Fault {
            pc: frame.pc,
            cause: frame.cause,
            address: frame.bad_addr,
        })
        .expect("fault cannot block");
        unreachable!("faulting task resumed");
    } else {
        let nr = frame.gpr[A7];
        let original_a0 = frame.gpr[A0];
        syscall::dispatch(frame);
        signal_runtime::return_to_user(frame, Some((nr, original_a0)));
        return;
    }
    signal_runtime::return_to_user(frame, None);
}

#[unsafe(no_mangle)]
extern "C" fn batch_kernel_trap(pc: usize, cause: usize, bad_addr: usize) -> ! {
    log::error!("Kernel trap during batch: pc={pc:#x} cause={cause:#x} address={bad_addr:#x}");
    hal::shutdown()
}
