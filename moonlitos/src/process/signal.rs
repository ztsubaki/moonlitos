//! Native Linux signal ABI for little-endian RV64 and LA64. The scheduler owns
//! signal generation policy, job control, default actions and syscall restart.

use alloc::vec::Vec;

use crate::{mm::user::UserMemory, paging::MapFlags};

use super::{A0, SP, TrapFrame};

const EAGAIN: isize = 11;
const ENOMEM: isize = 12;
const EFAULT: isize = 14;
const EINVAL: isize = 22;
const EPERM: isize = 1;

const NSIG: usize = 64;
const SIGRTMIN: usize = 32;
const SIGSET_SIZE: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Signal(u8);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DefaultAction {
    Ignore,
    Continue,
    Stop,
    Terminate,
    Core,
}

impl Signal {
    pub(super) const fn new(number: usize) -> Option<Self> {
        if number > 0 && number <= NSIG {
            Some(Self(number as u8))
        } else {
            None
        }
    }

    pub(super) const fn number(self) -> usize {
        self.0 as usize
    }

    const fn bit(self) -> u64 {
        1 << (self.0 - 1)
    }

    pub(super) const fn unblockable(self) -> bool {
        matches!(self.0, 9 | 19) // SIGKILL, SIGSTOP
    }

    pub(super) const fn is_stop(self) -> bool {
        matches!(self.0, 19..=22) // SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU
    }

    pub(super) const fn default_action(self) -> DefaultAction {
        match self.0 {
            17 | 23 | 28 => DefaultAction::Ignore, // SIGCHLD, SIGURG, SIGWINCH
            18 => DefaultAction::Continue,         // SIGCONT
            19..=22 => DefaultAction::Stop,
            3..=8 | 11 | 24 | 25 | 31 => DefaultAction::Core,
            _ => DefaultAction::Terminate,
        }
    }
}

const UNBLOCKABLE: u64 = Signal(9).bit() | Signal(19).bit();
const SYNCHRONOUS: u64 = Signal(4).bit()
    | Signal(5).bit()
    | Signal(7).bit()
    | Signal(8).bit()
    | Signal(11).bit()
    | Signal(31).bit();

/// Linux native sigset_t (bit zero is signal 1). A pending set can contain
/// SIGKILL and SIGSTOP; blocked sets are sanitized when installed or used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Mask(u64);

impl Mask {
    pub(super) const EMPTY: Self = Self(0);

    pub(super) const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    pub(super) const fn bits(self) -> u64 {
        self.0
    }

    pub(super) const fn contains(self, signal: Signal) -> bool {
        self.0 & signal.bit() != 0
    }

    pub(super) fn insert(&mut self, signal: Signal) {
        self.0 |= signal.bit();
    }

    pub(super) fn remove(&mut self, signal: Signal) {
        self.0 &= !signal.bit();
    }

    const fn blockable(self) -> Self {
        Self(self.0 & !UNBLOCKABLE)
    }
}

const SA_NOCLDSTOP: u64 = 0x0000_0001;
const SA_NOCLDWAIT: u64 = 0x0000_0002;
const SA_SIGINFO: u64 = 0x0000_0004;
// Both targets expose untagged addresses, so preserving tags is an identity.
const SA_EXPOSE_TAGBITS: u64 = 0x0000_0800;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;
const ACTION_FLAGS: u64 = SA_NOCLDSTOP
    | SA_NOCLDWAIT
    | SA_SIGINFO
    | SA_EXPOSE_TAGBITS
    | SA_ONSTACK
    | SA_RESTART
    | SA_NODEFER
    | SA_RESETHAND;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Action {
    pub(super) handler: usize,
    pub(super) flags: u64,
    pub(super) mask: Mask,
}

impl Action {
    pub(super) const DEFAULT: Self = Self {
        handler: 0,
        flags: 0,
        mask: Mask::EMPTY,
    };

    pub(super) const fn is_default(self) -> bool {
        self.handler == 0
    }

    pub(super) const fn is_ignored(self) -> bool {
        self.handler == 1
    }

    pub(super) const fn is_caught(self) -> bool {
        self.handler > 1
    }

    /// SIGCONT's resume side effect still applies irrespective of disposition.
    pub(super) const fn ignores(self, signal: Signal) -> bool {
        self.is_ignored()
            || (self.is_default()
                && matches!(
                    signal.default_action(),
                    DefaultAction::Ignore | DefaultAction::Continue
                ))
    }

    pub(super) const fn reset_hand(self) -> bool {
        self.flags & SA_RESETHAND != 0
    }

    pub(super) const fn restart(self) -> bool {
        self.flags & SA_RESTART != 0
    }

    pub(super) const fn no_child_stop(self) -> bool {
        self.flags & SA_NOCLDSTOP != 0
    }

    pub(super) const fn no_child_wait(self) -> bool {
        self.flags & SA_NOCLDWAIT != 0
    }
}

/// Shared dispositions, sparse to keep a process record off the kernel stack.
pub(super) struct Actions(Vec<(Signal, Action)>);

impl Actions {
    pub(super) const fn new() -> Self {
        Self(Vec::new())
    }

    pub(super) fn fork(&self) -> Result<Self, isize> {
        let mut child = Self::new();
        child
            .0
            .try_reserve_exact(self.0.len())
            .map_err(|_| ENOMEM)?;
        child.0.extend_from_slice(&self.0);
        Ok(child)
    }

    pub(super) fn get(&self, signal: Signal) -> Action {
        self.0
            .iter()
            .find(|(s, _)| *s == signal)
            .map_or(Action::DEFAULT, |(_, action)| *action)
    }

    fn set(&mut self, signal: Signal, action: Action) -> Result<(), isize> {
        if let Some(index) = self.0.iter().position(|(s, _)| *s == signal) {
            if action == Action::DEFAULT {
                self.0.swap_remove(index);
            } else {
                self.0[index].1 = action;
            }
        } else if action != Action::DEFAULT {
            self.0.try_reserve(1).map_err(|_| ENOMEM)?;
            self.0.push((signal, action));
        }
        Ok(())
    }

    /// SA_RESETHAND changes the handler only (Linux leaves flags and mask).
    pub(super) fn reset(&mut self, signal: Signal) {
        if let Some((_, action)) = self.0.iter_mut().find(|(s, _)| *s == signal) {
            action.handler = 0;
        }
    }

    pub(super) fn reset_for_exec(&mut self) {
        self.0.retain_mut(|(_, action)| {
            if action.is_ignored() {
                *action = Action {
                    handler: 1,
                    ..Action::DEFAULT
                };
                true
            } else {
                false
            }
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct Info {
    code: i32,
    status: i32,
    // First eight bytes of _sifields: either pid/uid or fault address.
    payload: u64,
}

impl Info {
    pub(super) const fn user(pid: usize, uid: u32) -> Self {
        Self::child(0, pid, uid, 0) // SI_USER
    }

    pub(super) const fn kernel() -> Self {
        Self::child(128, 0, 0, 0) // SI_KERNEL
    }

    pub(super) const fn fault(code: i32, addr: usize) -> Self {
        Self {
            code,
            status: 0,
            payload: addr as u64,
        }
    }

    pub(super) const fn child(code: i32, pid: usize, uid: u32, status: i32) -> Self {
        Self {
            code,
            status,
            payload: (pid as u32 as u64) | ((uid as u64) << 32),
        }
    }

    fn encode(self, signal: Signal, bytes: &mut [u8]) {
        put_u32(bytes, 0, signal.number() as u32); // si_signo
        // si_errno and siginfo padding are zero in the initialized frame.
        put_u32(bytes, 8, self.code as u32);
        put_u64(bytes, 16, self.payload);
        put_u32(bytes, 24, self.status as u32); // si_status for CLD_*; otherwise zero
    }
}

const PENDING_LIMIT: usize = 256;

/// One instance per thread and one shared by the process. Standard signals
/// coalesce; real-time records of the same number are delivered FIFO.
/// For kill(2), Linux allows a bit without metadata if queue space runs out.
pub(super) struct Pending {
    mask: Mask,
    queue: Vec<(Signal, Info)>,
}

impl Pending {
    pub(super) const fn new() -> Self {
        Self {
            mask: Mask::EMPTY,
            queue: Vec::new(),
        }
    }

    pub(super) const fn mask(&self) -> Mask {
        self.mask
    }

    pub(super) fn enqueue(&mut self, signal: Signal, info: Info) -> Result<(), isize> {
        let realtime = signal.number() >= SIGRTMIN;
        if !realtime && self.mask.contains(signal) {
            return Ok(());
        }
        if signal != Signal(9) {
            // Standard signals are already bounded to one record per number.
            if (!realtime || self.queue.len() < PENDING_LIMIT) && self.queue.try_reserve(1).is_ok()
            {
                self.queue.push((signal, info));
            } else if realtime && info.code != 0 {
                return Err(EAGAIN);
            }
        }
        self.mask.insert(signal);
        Ok(())
    }

    pub(super) fn remove(&mut self, signal: Signal) {
        self.mask.remove(signal);
        self.queue.retain(|(s, _)| *s != signal);
    }

    fn deliverable(&self, blocked: Mask) -> u64 {
        self.mask.bits() & !blocked.blockable().bits()
    }

    fn dequeue(&mut self, blocked: Mask) -> Option<(Signal, Info)> {
        let mut ready = self.deliverable(blocked);
        if ready == 0 {
            return None;
        }
        if ready & SYNCHRONOUS != 0 {
            ready &= SYNCHRONOUS;
        }
        let signal = Signal(ready.trailing_zeros() as u8 + 1);
        let info = self
            .queue
            .iter()
            .position(|(s, _)| *s == signal)
            .map_or_else(|| Info::user(0, 0), |index| self.queue.remove(index).1);
        if !self.queue.iter().any(|(s, _)| *s == signal) {
            self.mask.remove(signal);
        }
        Some((signal, info))
    }
}

/// Thread-owned mask, pending queue and alternate stack. The caller serializes
/// access to State, shared dispositions and shared pending under the scheduler.
pub(super) struct State {
    pub(super) mask: Mask,
    pub(super) pending: Pending,
    altstack: AltStack,
}

impl State {
    pub(super) const fn new() -> Self {
        Self {
            mask: Mask::EMPTY,
            pending: Pending::new(),
            altstack: AltStack::DISABLED,
        }
    }

    pub(super) fn fork(&self) -> Self {
        Self {
            mask: self.mask,
            altstack: self.altstack,
            ..Self::new()
        }
    }

    /// CLONE_VM without CLONE_VFORK (including new threads) clears the altstack.
    pub(super) fn for_thread(&self) -> Self {
        Self {
            mask: self.mask,
            ..Self::new()
        }
    }

    pub(super) fn reset_for_exec(&mut self) {
        self.altstack = AltStack::DISABLED;
    }

    pub(super) fn has_deliverable(&self, shared: &Pending) -> bool {
        self.pending.deliverable(self.mask) != 0 || shared.deliverable(self.mask) != 0
    }

    pub(super) fn dequeue(&mut self, shared: &mut Pending) -> Option<(Signal, Info)> {
        self.pending
            .dequeue(self.mask)
            .or_else(|| shared.dequeue(self.mask))
    }
}

/// PID selection only: existence, permission, group iteration and broadcast
/// success/error aggregation belong to the scheduler.
pub(super) enum KillTarget {
    Process(usize),
    OwnGroup,
    Group(usize),
    Broadcast,
    None,
}

impl KillTarget {
    pub(super) const fn new(pid: i32) -> Self {
        match pid {
            i32::MIN => Self::None,
            -1 => Self::Broadcast,
            0 => Self::OwnGroup,
            pid if pid < 0 => Self::Group(pid.unsigned_abs() as usize),
            _ => Self::Process(pid as usize),
        }
    }

    pub(super) const fn matches(
        &self,
        pid: usize,
        pgid: usize,
        sender_pid: usize,
        sender_pgid: usize,
    ) -> bool {
        match *self {
            Self::Process(target) => pid == target,
            Self::OwnGroup => pgid == sender_pgid,
            Self::Group(target) => pgid == target,
            Self::Broadcast => pid > 1 && pid != sender_pid,
            Self::None => false,
        }
    }
}

pub(super) fn kill_signal(raw: usize) -> Result<Option<Signal>, isize> {
    // The Linux syscall arguments are int, even in the LP64 syscall ABI.
    let number = raw as i32;
    if number == 0 {
        Ok(None)
    } else {
        Signal::new(number as usize).map(Some).ok_or(EINVAL)
    }
}

// Both archs use asm-generic's native struct sigaction: three LP64 words,
// with no sa_restorer slot. musl uses the same layout, with a trailing unused
// word in its temporary k_sigaction, and expects the kernel to set RA.
pub(super) fn rt_sigaction(
    memory: &mut UserMemory,
    actions: &mut Actions,
    [number, new, old, size]: [usize; 4],
) -> Result<usize, isize> {
    if size != SIGSET_SIZE {
        return Err(EINVAL);
    }
    let mut bytes = [0; 24];
    if new != 0 {
        read_user(memory, new, &mut bytes)?;
    }
    let signal = kill_signal(number)?.ok_or(EINVAL)?;
    let previous = actions.get(signal);
    if new != 0 {
        if signal.unblockable() {
            return Err(EINVAL);
        }
        actions.set(
            signal,
            Action {
                handler: u64_at(&bytes, 0) as usize,
                flags: u64_at(&bytes, 8) & ACTION_FLAGS,
                mask: Mask::from_bits(u64_at(&bytes, 16)).blockable(),
            },
        )?;
    }
    if old != 0 {
        put_u64(&mut bytes, 0, previous.handler as u64);
        put_u64(&mut bytes, 8, previous.flags);
        put_u64(&mut bytes, 16, previous.mask.bits());
        write_user(memory, old, &bytes)?;
    }
    Ok(0)
}

pub(super) fn rt_sigprocmask(
    memory: &mut UserMemory,
    state: &mut State,
    [how, new, old, size]: [usize; 4],
) -> Result<usize, isize> {
    if size != SIGSET_SIZE {
        return Err(EINVAL);
    }
    let previous = state.mask.blockable().bits();
    if new != 0 {
        let mut bytes = [0; SIGSET_SIZE];
        read_user(memory, new, &mut bytes)?;
        let requested = u64::from_le_bytes(bytes);
        let next = match how as i32 {
            0 => previous | requested,  // SIG_BLOCK
            1 => previous & !requested, // SIG_UNBLOCK
            2 => requested,             // SIG_SETMASK
            _ => return Err(EINVAL),
        };
        state.mask = Mask::from_bits(next).blockable();
    }
    if old != 0 {
        write_user(memory, old, &previous.to_le_bytes())?;
    }
    Ok(0)
}

pub(super) fn rt_sigpending(
    memory: &mut UserMemory,
    state: &State,
    shared: &Pending,
    addr: usize,
    size: usize,
) -> Result<usize, isize> {
    if size > SIGSET_SIZE {
        return Err(EINVAL);
    }
    let bits = (state.pending.mask().bits() | shared.mask().bits()) & state.mask.blockable().bits();
    write_user(memory, addr, &bits.to_le_bytes()[..size])?;
    Ok(0)
}

const SS_ONSTACK: u32 = 1;
const SS_DISABLE: u32 = 2;
const SS_AUTODISARM: u32 = 1 << 31;
#[cfg(target_arch = "riscv64")]
const MIN_ALTSTACK: usize = 2048;
#[cfg(target_arch = "loongarch64")]
const MIN_ALTSTACK: usize = 4096;

#[derive(Clone, Copy)]
struct AltStack {
    base: usize,
    size: usize,
    flags: u32,
}

impl AltStack {
    const DISABLED: Self = Self {
        base: 0,
        size: 0,
        flags: SS_DISABLE,
    };

    fn on_stack(self, sp: usize) -> bool {
        self.flags & SS_AUTODISARM == 0 && sp > self.base && sp - self.base <= self.size
    }

    fn from_user(bytes: &[u8]) -> Self {
        Self {
            base: u64_at(bytes, 0) as usize,
            flags: u32_at(bytes, 8),
            size: u64_at(bytes, 16) as usize,
        }
    }

    fn encode(self, bytes: &mut [u8]) {
        put_u64(bytes, 0, self.base as u64);
        put_u32(bytes, 8, self.flags);
        put_u64(bytes, 16, self.size as u64);
    }

    fn update(&mut self, new: Self, sp: usize) -> Result<(), isize> {
        if self.on_stack(sp) {
            return Err(EPERM);
        }
        match new.flags & !SS_AUTODISARM {
            SS_DISABLE => {
                *self = Self {
                    flags: new.flags,
                    ..Self::DISABLED
                }
            }
            0 | SS_ONSTACK => {
                if new.size < MIN_ALTSTACK {
                    return Err(ENOMEM);
                }
                if new.base.checked_add(new.size).is_none() {
                    return Err(EINVAL);
                }
                *self = new;
            }
            _ => return Err(EINVAL),
        }
        Ok(())
    }
}

pub(super) fn sigaltstack(
    memory: &mut UserMemory,
    state: &mut State,
    sp: usize,
    new: usize,
    old: usize,
) -> Result<usize, isize> {
    let previous = state.altstack;
    let mut bytes = [0; 24];
    if new != 0 {
        read_user(memory, new, &mut bytes)?;
        state.altstack.update(AltStack::from_user(&bytes), sp)?;
    }
    if old != 0 {
        let mode = if previous.size == 0 {
            SS_DISABLE
        } else if previous.on_stack(sp) {
            SS_ONSTACK
        } else {
            0
        };
        bytes.fill(0);
        AltStack {
            flags: mode | (previous.flags & SS_AUTODISARM),
            ..previous
        }
        .encode(&mut bytes);
        write_user(memory, old, &bytes)?;
    }
    Ok(0)
}

// Canonical Linux vDSO instruction sequences (NR_rt_sigreturn = 139).
// Keep the full-width encodings: unwinders recognize these instructions.
#[cfg(target_arch = "riscv64")]
pub(super) const TRAMPOLINE: &[u8] = &[0x93, 0x08, 0xb0, 0x08, 0x73, 0, 0, 0]; // li a7,139; ecall
#[cfg(target_arch = "loongarch64")]
pub(super) const TRAMPOLINE: &[u8] = &[0x0b, 0x2c, 0x82, 0x03, 0, 0, 0x2b, 0]; // ori a7,zero,139; syscall 0

// Linux arch/*/{include/uapi/asm/{ucontext,sigcontext}.h,kernel/signal.c}.
// rt_sigframe: siginfo_t, then an aligned ucontext, then LA64 extensions.
const UCONTEXT: usize = 128;
const UC_STACK: usize = UCONTEXT + 16;
const UC_MASK: usize = UCONTEXT + 40;
const MCONTEXT: usize = UCONTEXT + 176; // 128-byte mask area followed by 8-byte alignment pad
#[cfg(target_arch = "riscv64")]
const RV_FP: usize = MCONTEXT + 32 * 8;
#[cfg(target_arch = "riscv64")]
const RV_EXT_RESERVED: usize = RV_FP + 129 * 4;
#[cfg(target_arch = "riscv64")]
const FRAME_SIZE: usize = RV_FP + 528; // __riscv_q_ext_state sizes the FP union
#[cfg(target_arch = "riscv64")]
const FRAME_BASE: usize = FRAME_SIZE;

#[cfg(target_arch = "loongarch64")]
const LA_EXT: usize = MCONTEXT + 272;
#[cfg(target_arch = "loongarch64")]
const LA_HDR: usize = 16;
#[cfg(target_arch = "loongarch64")]
const LA_FP: usize = 272;
#[cfg(target_arch = "loongarch64")]
const LA_FPU_MAGIC: u32 = 0x4650_5501;
#[cfg(target_arch = "loongarch64")]
const LA_SC_USED_FP: u32 = 1;
#[cfg(target_arch = "loongarch64")]
const FRAME_BASE: usize = LA_EXT + LA_HDR;
#[cfg(target_arch = "loongarch64")]
const FRAME_SIZE: usize = FRAME_BASE + LA_FP + LA_HDR;

const _: () = {
    assert!(MCONTEXT == 304);
    #[cfg(target_arch = "riscv64")]
    assert!(FRAME_SIZE == 1088 && RV_EXT_RESERVED + 12 == FRAME_SIZE);
    #[cfg(target_arch = "loongarch64")]
    assert!(FRAME_SIZE == 880 && LA_EXT == 576);
};

/// Enter a caught signal with three argument registers, as Linux does even
/// without SA_SIGINFO. No change to the register frame or state on failure.
pub(super) fn deliver(
    memory: &mut UserMemory,
    frame: &mut TrapFrame,
    state: &mut State,
    signal: Signal,
    info: Info,
    action: Action,
    restorer: usize,
) -> Result<(), isize> {
    let sp = frame.gpr[SP];
    let on_altstack = state.altstack.on_stack(sp);
    let switch = action.flags & SA_ONSTACK != 0 && state.altstack.size != 0 && !on_altstack;
    let top = if switch {
        state.altstack.base + state.altstack.size
    } else {
        sp
    };
    let base = top.checked_sub(FRAME_SIZE).ok_or(EFAULT)? & !15;
    if (switch || on_altstack) && base < state.altstack.base {
        return Err(EFAULT);
    }
    let mut bytes = [0; FRAME_SIZE];
    info.encode(signal, &mut bytes[..UCONTEXT]);
    state.altstack.encode(&mut bytes[UC_STACK..UC_MASK]);
    put_u64(&mut bytes, UC_MASK, state.mask.blockable().bits());
    save_context(frame, &mut bytes);
    write_user(memory, base, &bytes)?;

    frame.pc = action.handler;
    frame.gpr[1] = restorer;
    frame.gpr[SP] = base;
    frame.gpr[A0] = signal.number();
    frame.gpr[A0 + 1] = base;
    frame.gpr[A0 + 2] = base + UCONTEXT;
    let mut blocked = Mask::from_bits(state.mask.bits() | action.mask.bits());
    if action.flags & SA_NODEFER == 0 {
        blocked.insert(signal);
    }
    state.mask = blocked.blockable();
    if state.altstack.flags & SS_AUTODISARM != 0 {
        state.altstack = AltStack::DISABLED;
    }
    Ok(())
}

/// Restore user-writable register and mask fields, never privilege/control
/// registers. Do not overwrite restored A0. A successful LA64 return may
/// request a forced SIGFPE; a bad frame requires forced SIGSEGV, not an errno.
pub(super) fn rt_sigreturn(
    memory: &mut UserMemory,
    frame: &mut TrapFrame,
    state: &mut State,
) -> Result<Option<Signal>, isize> {
    let sp = frame.gpr[SP];
    let mut bytes = [0; FRAME_BASE];
    read_user(memory, sp, &mut bytes)?;
    let forced = restore_context(memory, sp, frame, &bytes)?;
    state.mask = Mask::from_bits(u64_at(&bytes, UC_MASK)).blockable();
    let saved = AltStack::from_user(&bytes[UC_STACK..UC_MASK]);
    // Linux ignores restore_altstack errors other than bad user memory.
    let _ = state.altstack.update(saved, frame.gpr[SP]);
    Ok(forced)
}

#[cfg(target_arch = "riscv64")]
fn save_context(frame: &TrapFrame, bytes: &mut [u8]) {
    put_u64(bytes, MCONTEXT, frame.pc as u64);
    for i in 1..32 {
        put_u64(bytes, MCONTEXT + i * 8, frame.gpr[i] as u64);
    }
    save_fpr(frame, &mut bytes[RV_FP..]);
    put_u32(bytes, RV_FP + 256, frame.fcsr as u32);
    // The zeroed union tail is reserved, followed by END_MAGIC/END_HDR_SIZE.
}

#[cfg(target_arch = "riscv64")]
fn restore_context(
    _memory: &mut UserMemory,
    _sp: usize,
    frame: &mut TrapFrame,
    bytes: &[u8],
) -> Result<Option<Signal>, isize> {
    if u32_at(bytes, RV_EXT_RESERVED) != 0 || u64_at(bytes, RV_EXT_RESERVED + 4) != 0 {
        return Err(EINVAL); // No V/Zicfiss state on this kernel.
    }
    frame.pc = u64_at(bytes, MCONTEXT) as usize;
    frame.gpr[0] = 0;
    for i in 1..32 {
        frame.gpr[i] = u64_at(bytes, MCONTEXT + i * 8) as usize;
    }
    restore_fpr(frame, &bytes[RV_FP..]);
    frame.fcsr = (u32_at(bytes, RV_FP + 256) & 0xff) as u64;
    Ok(None)
}

#[cfg(target_arch = "loongarch64")]
fn save_context(frame: &TrapFrame, bytes: &mut [u8]) {
    put_u64(bytes, MCONTEXT, frame.pc as u64);
    for i in 1..32 {
        put_u64(bytes, MCONTEXT + (i + 1) * 8, frame.gpr[i] as u64);
    }
    put_u32(bytes, MCONTEXT + 264, LA_SC_USED_FP);
    put_u32(bytes, LA_EXT, LA_FPU_MAGIC);
    put_u32(bytes, LA_EXT + 4, (LA_HDR + LA_FP) as u32);
    let fp = &mut bytes[LA_EXT + LA_HDR..];
    save_fpr(frame, fp);
    fp[256..264].copy_from_slice(&frame.fcc);
    put_u32(fp, 264, frame.fcsr as u32);
    // The final all-zero sctx_info is END.
}

#[cfg(target_arch = "loongarch64")]
fn restore_context(
    memory: &mut UserMemory,
    sp: usize,
    frame: &mut TrapFrame,
    bytes: &[u8],
) -> Result<Option<Signal>, isize> {
    let flags = u32_at(bytes, MCONTEXT + 264);
    let magic = u32_at(bytes, LA_EXT);
    let mut fp = [0; LA_FP];
    let force_fpe = match magic {
        0 if flags & LA_SC_USED_FP == 0 => false,
        LA_FPU_MAGIC if flags & LA_SC_USED_FP != 0 => {
            let size = u32_at(bytes, LA_EXT + 4) as usize;
            if size < LA_HDR + LA_FP || size & 15 != 0 {
                return Err(EINVAL);
            }
            let end = sp.checked_add(LA_EXT + size).ok_or(EFAULT)?;
            let mut header = [0; LA_HDR];
            read_user(memory, end, &mut header)?;
            if u32_at(&header, 0) != 0 {
                return Err(EINVAL); // No LSX, LASX or LBT context.
            }
            read_user(memory, sp + LA_EXT + LA_HDR, &mut fp)?;
            // FCSR's scalar fields are enables, rounding mode, flags and
            // causes. Linux clears enabled causes in the user frame before
            // restoring them and raises SIGFPE in the restored context.
            let raw = u32_at(&fp, 264);
            let pending = raw & ((raw & 0x1f) << 24);
            if pending != 0 {
                let cleared = raw & !pending;
                write_user(memory, sp + LA_EXT + LA_HDR + 264, &cleared.to_le_bytes())?;
                put_u32(&mut fp, 264, cleared);
            }
            pending != 0
        }
        _ => return Err(EINVAL),
    };
    frame.pc = u64_at(bytes, MCONTEXT) as usize;
    frame.gpr[0] = 0;
    for i in 1..32 {
        frame.gpr[i] = u64_at(bytes, MCONTEXT + (i + 1) * 8) as usize;
    }
    restore_fpr(frame, &fp);
    for (fcc, value) in frame.fcc.iter_mut().zip(&fp[256..264]) {
        *fcc = value & 1;
    }
    frame.fcsr = (u32_at(&fp, 264) & 0x1f1f_031f) as u64;
    Ok(force_fpe.then_some(Signal(8)))
}

fn save_fpr(frame: &TrapFrame, bytes: &mut [u8]) {
    for (i, value) in frame.fpr.iter().enumerate() {
        put_u64(bytes, i * 8, *value);
    }
}

fn restore_fpr(frame: &mut TrapFrame, bytes: &[u8]) {
    for (i, value) in frame.fpr.iter_mut().enumerate() {
        *value = u64_at(bytes, i * 8);
    }
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn read_user(memory: &UserMemory, mut addr: usize, mut bytes: &mut [u8]) -> Result<(), isize> {
    addr.checked_add(bytes.len()).ok_or(EFAULT)?;
    while !bytes.is_empty() {
        let chunk = memory.readable_chunk(addr).ok_or(EFAULT)?;
        let count = bytes.len().min(chunk.len());
        let (head, tail) = bytes.split_at_mut(count);
        head.copy_from_slice(&chunk[..count]);
        addr += count;
        bytes = tail;
    }
    Ok(())
}

fn write_user(memory: &mut UserMemory, mut addr: usize, mut bytes: &[u8]) -> Result<(), isize> {
    if !memory.permits(addr, bytes.len(), MapFlags::WRITE) {
        return Err(EFAULT);
    }
    while !bytes.is_empty() {
        let chunk = memory.writable_chunk(addr).ok_or(EFAULT)?;
        let count = bytes.len().min(chunk.len());
        let (head, tail) = bytes.split_at(count);
        chunk[..count].copy_from_slice(head);
        addr += count;
        bytes = tail;
    }
    Ok(())
}
