//! Process relationships, sessions and process groups.

use super::{Child, Pcb, SCHEDULER, Scheduler};

type Result = core::result::Result<usize, isize>;

impl Scheduler {
    pub(super) fn parent_mut(&mut self, parent: Option<(usize, usize)>) -> Option<&mut Pcb> {
        let (slot, pid) = parent?;
        self.processes
            .get_mut(slot)?
            .as_mut()
            .filter(|pcb| pcb.pid == pid)
    }

    pub(super) fn reserve_reaper(&mut self, parent_slot: usize) -> core::result::Result<(), ()> {
        let total: usize = self
            .processes
            .iter()
            .flatten()
            .map(|pcb| pcb.children.len())
            .sum();
        if let Some((slot, init)) = self
            .processes
            .iter_mut()
            .enumerate()
            .find_map(|(slot, pcb)| Some((slot, pcb.as_mut().filter(|pcb| pcb.pid == 1)?)))
        {
            // Reserve before creating a child so exit never allocates to adopt one.
            if slot != parent_slot || init.children.capacity() <= total {
                init.children
                    .try_reserve(total + 1 - init.children.len())
                    .map_err(|_| ())?;
            }
        }
        Ok(())
    }

    pub(super) fn adopt(&mut self, exiting: &mut Pcb) {
        if exiting.children.is_empty() {
            return;
        }
        let reaper = self
            .processes
            .iter()
            .position(|task| task.as_ref().is_some_and(|pcb| pcb.pid == 1));
        for pcb in self.processes.iter_mut().flatten() {
            if pcb.parent.is_some_and(|(_, pid)| pid == exiting.pid) {
                pcb.parent = reaper.map(|slot| (slot, 1));
            }
        }
        if let Some(slot) = reaper {
            let init = self.processes[slot].as_mut().unwrap();
            init.children.append(&mut exiting.children);
        }
    }
}

fn update_parent_group(
    scheduler: &mut Scheduler,
    parent: Option<(usize, usize)>,
    pid: usize,
    pgid: usize,
) {
    if let Some(Child { pgid: group, .. }) = scheduler
        .parent_mut(parent)
        .and_then(|parent| parent.children.iter_mut().find(|child| child.pid == pid))
    {
        *group = pgid;
    }
}

pub(super) fn call(nr: usize, pid_arg: i32, pgid_arg: i32) -> Result {
    let mut scheduler = SCHEDULER.lock();
    let current = scheduler.current.as_ref().unwrap().process;
    let pcb = scheduler.processes[current].as_ref().unwrap();
    let (pid, sid) = (pcb.pid, pcb.sid);
    match nr {
        172 => Ok(pid),
        173 => Ok(pcb.parent.map_or(0, |(_, pid)| pid)),
        157 => {
            if scheduler
                .processes
                .iter()
                .flatten()
                .any(|task| task.pgid == pid)
            {
                return Err(1); // EPERM: process-group leaders cannot call setsid.
            }
            let task = scheduler.current_process();
            task.sid = pid;
            task.pgid = pid;
            let parent = task.parent;
            update_parent_group(&mut scheduler, parent, pid, pid);
            Ok(pid)
        }
        154..=156 => {
            if pid_arg < 0 || (nr == 154 && pgid_arg < 0) {
                return Err(22);
            }
            let target = if pid_arg == 0 { pid } else { pid_arg as usize };
            let slot = scheduler
                .processes
                .iter()
                .position(|task| task.as_ref().is_some_and(|pcb| pcb.pid == target))
                .ok_or(3isize)?;
            let task = scheduler.processes[slot].as_ref().unwrap();
            match nr {
                155 => return Ok(task.pgid),
                156 => return Ok(task.sid),
                _ => (),
            }
            if slot != current {
                if task.parent != Some((current, pid)) {
                    return Err(3);
                }
                if task.execed {
                    return Err(13);
                }
            }
            if task.sid != sid || task.sid == target {
                return Err(1);
            }
            let pgid = if pgid_arg == 0 {
                target
            } else {
                pgid_arg as usize
            };
            if pgid != target
                && !scheduler
                    .processes
                    .iter()
                    .flatten()
                    .any(|pcb| pcb.pgid == pgid && pcb.sid == sid)
            {
                return Err(1);
            }
            let task = scheduler.processes[slot].as_mut().unwrap();
            task.pgid = pgid;
            let parent = task.parent;
            update_parent_group(&mut scheduler, parent, target, pgid);
            Ok(0)
        }
        _ => unreachable!(),
    }
}

pub(super) fn fault_signal(cause: usize) -> u8 {
    #[cfg(target_arch = "riscv64")]
    return match cause {
        2 => 4,
        3 => 5,
        0 | 4 | 6 => 7,
        _ => 11,
    };
    #[cfg(target_arch = "loongarch64")]
    return match (cause >> 16) & 0x3f {
        9 => 7,
        0xc => 5,
        0xd..=0xf => 4,
        0x12 => 8,
        _ => 11,
    };
}
