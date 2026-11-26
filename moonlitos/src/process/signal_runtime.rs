//! Process-directed signal delivery and Linux syscall restart policy.

use super::{
    A0, Pcb, SCHEDULER, SIGNAL_TRAMPOLINE, SP, Scheduler, Stop, Tcb, TrapFrame, signal, suspend,
};
use signal::{DefaultAction, Info, Signal};

type Result = core::result::Result<usize, isize>;

pub(super) fn deliverable(task: &Tcb, pcb: &Pcb) -> bool {
    task.signals.has_deliverable(&pcb.pending)
}

impl Scheduler {
    fn queue_signal(
        &mut self,
        slot: usize,
        signo: Signal,
        info: Info,
    ) -> core::result::Result<(), isize> {
        let pcb = self.processes[slot].as_mut().unwrap();
        let n = signo.number();
        if signo.is_stop() || n == 18 {
            let remove = |pending: &mut signal::Pending| {
                if n == 18 {
                    for s in 19..=22 {
                        pending.remove(Signal::new(s).unwrap());
                    }
                } else {
                    pending.remove(Signal::new(18).unwrap());
                }
            };
            remove(&mut pcb.pending);
            for task in self
                .current
                .iter_mut()
                .chain(self.ready.users.iter_mut())
                .chain(self.waiting.iter_mut().map(|(_, task)| task))
            {
                if task.process == slot {
                    remove(&mut task.signals.pending);
                }
            }
        }
        let continued = n == 18 && pcb.stopped;
        if n == 18 || n == 9 {
            pcb.stopped = false;
        }
        let (pid, parent) = (pcb.pid, pcb.parent);
        let action = pcb.actions.get(signo);
        let queued = if action.is_ignored()
            || (action.is_default()
                && matches!(
                    signo.default_action(),
                    DefaultAction::Ignore | DefaultAction::Continue
                )) {
            Ok(())
        } else {
            pcb.pending.enqueue(signo, info)
        };
        if continued {
            self.child_changed(parent, pid, 0xffff, None);
        }
        queued
    }

    pub(super) fn signal_terminal(&mut self, pgid: usize, number: usize) {
        let Some(signo) = Signal::new(number) else {
            return;
        };
        for slot in 0..self.processes.len() {
            if self.processes[slot]
                .as_ref()
                .is_some_and(|pcb| pcb.pgid == pgid)
            {
                let _ = self.queue_signal(slot, signo, Info::kernel());
            }
        }
    }

    pub(super) fn child_changed(
        &mut self,
        parent: Option<(usize, usize)>,
        pid: usize,
        status: i32,
        exit: Option<(super::system::CpuTimes, super::procfs::Zombie)>,
    ) {
        let Some(pcb) = self.parent_mut(parent) else {
            return;
        };
        let Some(index) = pcb.children.iter().position(|child| child.pid == pid) else {
            return;
        };
        let signo = Signal::new(17).unwrap();
        let action = pcb.actions.get(signo);
        let (code, value) = if let Some((times, zombie)) = exit {
            if action.no_child_wait() || action.is_ignored() {
                pcb.children.swap_remove(index);
            } else {
                let child = &mut pcb.children[index];
                child.exit_status = Some(status);
                child.event = None;
                child.times = times;
                child.zombie = Some(zombie);
            }
            if status & 0x7f == 0 {
                (1, status >> 8)
            } else {
                (2, status & 0x7f)
            }
        } else {
            pcb.children[index].event = Some(status);
            if action.no_child_stop() {
                return;
            }
            if status == 0xffff {
                (6, 18)
            } else {
                (5, status >> 8)
            }
        };
        if action.is_caught() {
            let _ = pcb.pending.enqueue(signo, Info::child(code, pid, 0, value));
        }
    }

    pub(super) fn broken_pipe(&mut self) {
        let current = self.current.as_mut().unwrap();
        let signo = Signal::new(13).unwrap();
        if !self.processes[current.process]
            .as_ref()
            .unwrap()
            .actions
            .get(signo)
            .is_ignored()
        {
            let _ = current.signals.pending.enqueue(signo, Info::kernel());
        }
    }
}

pub(super) fn call(nr: usize, args: [usize; 4], frame: &mut TrapFrame) -> Result {
    let mut scheduler = SCHEDULER.lock();
    let slot = scheduler.current.as_ref().unwrap().process;
    if nr == 129 {
        let sender = scheduler.processes[slot].as_ref().unwrap();
        let (pid, pgid) = (sender.pid, sender.pgid);
        let target = signal::KillTarget::new(args[0] as i32);
        let signo = signal::kill_signal(args[1])?;
        let mut found = false;
        for i in 0..scheduler.processes.len() {
            if scheduler.processes[i]
                .as_ref()
                .is_some_and(|pcb| target.matches(pcb.pid, pcb.pgid, pid, pgid))
            {
                found = true;
                if let Some(signo) = signo {
                    scheduler.queue_signal(i, signo, Info::user(pid, 0))?;
                }
            }
        }
        return if found { Ok(0) } else { Err(3) };
    }
    if nr == 130 || nr == 131 {
        let (tgid, tid, raw) = if nr == 130 {
            (None, args[0] as i32, args[1])
        } else {
            (Some(args[0] as i32), args[1] as i32, args[2])
        };
        if tid <= 0 || tgid.is_some_and(|pid| pid <= 0) {
            return Err(22);
        }
        let signo = signal::kill_signal(raw)?;
        let sender = scheduler.processes[slot].as_ref().unwrap().pid;
        let Scheduler {
            current,
            processes,
            ready,
            waiting,
            ..
        } = &mut *scheduler;
        let task = current
            .iter_mut()
            .chain(ready.users.iter_mut())
            .chain(waiting.iter_mut().map(|(_, task)| task))
            .find(|task| {
                task.tid == tid as usize
                    && tgid.is_none_or(|pid| {
                        processes[task.process].as_ref().unwrap().pid == pid as usize
                    })
            })
            .ok_or(3isize)?;
        let Some(signo) = signo else {
            return Ok(0);
        };
        let target = task.process;
        let pcb = processes[target].as_ref().unwrap();
        if signo.is_stop() || matches!(signo.number(), 9 | 18) {
            scheduler.queue_signal(target, signo, Info::user(sender, 0))?;
        } else if !pcb.actions.get(signo).ignores(signo) || task.signals.mask.contains(signo) {
            task.signals.pending.enqueue(signo, Info::user(sender, 0))?;
        }
        return Ok(0);
    }
    let Scheduler {
        current, processes, ..
    } = &mut *scheduler;
    let current = current.as_mut().unwrap();
    let pcb = processes[slot].as_mut().unwrap();
    match nr {
        132 => signal::sigaltstack(
            &mut pcb.memory,
            &mut current.signals,
            frame.gpr[SP],
            args[0],
            args[1],
        ),
        134 => {
            let result = signal::rt_sigaction(&mut pcb.memory, &mut pcb.actions, args);
            if let Some(signo) = signal::kill_signal(args[0])
                .ok()
                .flatten()
                .filter(|_| args[1] != 0)
            {
                let action = pcb.actions.get(signo);
                if action.ignores(signo) {
                    pcb.pending.remove(signo);
                    current.signals.pending.remove(signo);
                }
            }
            result
        }
        135 => signal::rt_sigprocmask(&mut pcb.memory, &mut current.signals, args),
        136 => signal::rt_sigpending(
            &mut pcb.memory,
            &current.signals,
            &pcb.pending,
            args[0],
            args[1],
        ),
        _ => unreachable!(),
    }
}

pub(super) fn sigreturn(frame: &mut TrapFrame) {
    let result = {
        let mut scheduler = SCHEDULER.lock();
        let Scheduler {
            current, processes, ..
        } = &mut *scheduler;
        let current = current.as_mut().unwrap();
        let pcb = processes[current.process].as_mut().unwrap();
        signal::rt_sigreturn(&mut pcb.memory, frame, &mut current.signals)
    };
    match result {
        Ok(Some(signo)) => {
            force(frame, signo, Info::kernel());
        }
        Ok(None) => (),
        Err(_) => {
            force(frame, Signal::new(11).unwrap(), Info::kernel());
        }
    }
}

pub(super) fn force(frame: &mut TrapFrame, signo: Signal, info: Info) {
    if deliver_fault(frame, signo, info) {
        return;
    }
    suspend(Stop::Signaled(signo.number() as u8)).expect("signal exit cannot block");
    unreachable!()
}

pub(super) fn deliver_fault(frame: &mut TrapFrame, signo: Signal, info: Info) -> bool {
    let mut scheduler = SCHEDULER.lock();
    let Scheduler {
        current, processes, ..
    } = &mut *scheduler;
    let current = current.as_mut().unwrap();
    let pcb = processes[current.process].as_mut().unwrap();
    let action = pcb.actions.get(signo);
    if action.is_caught()
        && !current.signals.mask.contains(signo)
        && signal::deliver(
            &mut pcb.memory,
            frame,
            &mut current.signals,
            signo,
            info,
            action,
            SIGNAL_TRAMPOLINE,
        )
        .is_ok()
    {
        if action.reset_hand() {
            pcb.actions.reset(signo);
        }
        return true;
    }
    false
}

pub(super) fn return_to_user(frame: &mut TrapFrame, syscall: Option<(usize, usize)>) {
    loop {
        let reason = {
            let mut scheduler = SCHEDULER.lock();
            let Scheduler {
                current, processes, ..
            } = &mut *scheduler;
            let current = current.as_mut().unwrap();
            let pcb = processes[current.process].as_mut().unwrap();
            let Some((signo, info)) = current.signals.dequeue(&mut pcb.pending) else {
                if let Some(mask) = current.saved_poll_mask.take() {
                    current.signals.mask = mask;
                }
                return;
            };
            let action = pcb.actions.get(signo);
            if action.is_ignored() {
                continue;
            }
            if action.is_caught() {
                let temp_mask = current
                    .saved_poll_mask
                    .take()
                    .map(|saved| core::mem::replace(&mut current.signals.mask, saved));
                if let Some((nr, a0)) = syscall {
                    if frame.gpr[A0] == (-4isize) as usize
                        && action.restart()
                        && matches!(nr, 63..=66 | 242 | 260)
                    {
                        frame.pc -= 4;
                        frame.gpr[A0] = a0;
                    }
                }
                if signal::deliver(
                    &mut pcb.memory,
                    frame,
                    &mut current.signals,
                    signo,
                    info,
                    action,
                    SIGNAL_TRAMPOLINE,
                )
                .is_ok()
                {
                    if let Some(mask) = temp_mask {
                        for n in 1..=64 {
                            let signal = Signal::new(n).unwrap();
                            if mask.contains(signal) {
                                current.signals.mask.insert(signal);
                            }
                        }
                    }
                    if action.reset_hand() {
                        pcb.actions.reset(signo);
                    }
                    return;
                }
                Stop::Signaled(11)
            } else {
                match signo.default_action() {
                    DefaultAction::Ignore | DefaultAction::Continue => continue,
                    DefaultAction::Terminate | DefaultAction::Core => {
                        Stop::Signaled(signo.number() as u8)
                    }
                    DefaultAction::Stop => {
                        pcb.stopped = true;
                        let (parent, pid) = (pcb.parent, pcb.pid);
                        scheduler.child_changed(
                            parent,
                            pid,
                            ((signo.number() as i32) << 8) | 0x7f,
                            None,
                        );
                        Stop::Park
                    }
                }
            }
        };
        suspend(reason).expect("signal transition cannot block");
    }
}
