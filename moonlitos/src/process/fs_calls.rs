//! Linux path operations and stat layouts over the descriptor and VFS layers.

use super::{SCHEDULER, fd, fsabi, procfs};
use crate::vfs::fs::{Metadata, NodeKind};

type Result<T = usize> = core::result::Result<T, isize>;
const AT_FDCWD: i32 = -100;
const AT_SYMLINK_NOFOLLOW: usize = 0x100;
const AT_NO_AUTOMOUNT: usize = 0x800;
const AT_EMPTY_PATH: usize = 0x1000;

pub(super) fn call(nr: usize, [a, b, c, d, e, _]: [usize; 6]) -> Result {
    let mut scheduler = SCHEDULER.lock();
    if matches!(
        nr,
        17 | 34 | 35 | 36 | 48..=50 | 56 | 61 | 78 | 79 | 291 | 439
    ) {
        procfs::capture(&scheduler);
    }
    let pcb = scheduler.current_process();
    let files = &mut pcb.files;
    let memory = &mut pcb.memory;
    let dir = a as i32;
    let metadata = |path: &str, flags: usize| -> Result<Metadata> {
        if flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH) != 0 {
            return Err(22);
        }
        if path.is_empty() && flags & AT_EMPTY_PATH != 0 && dir != AT_FDCWD {
            files.metadata(dir)
        } else {
            let path = if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
                "."
            } else {
                path
            };
            Ok(files
                .path_node(dir, path, flags & AT_SYMLINK_NOFOLLOW == 0)?
                .metadata())
        }
    };
    match nr {
        17 => files.getcwd(memory, a, b),
        23 => files.dup(dir),
        24 => files.dup3(dir, b as i32, c),
        34 => {
            let path = fd::user_path(memory, b)?;
            files.mkdir(dir, &path, (c as u16) & !pcb.umask)
        }
        35 => fd::user_path(memory, b).and_then(|path| files.unlink(dir, &path, c)),
        36 => {
            let target = fd::user_path(memory, a)?;
            let path = fd::user_path(memory, c)?;
            files.symlink(b as i32, &path, &target)
        }
        46 => files.truncate(dir, b as isize),
        48 | 439 => {
            if c & !7 != 0 {
                return Err(22);
            }
            let flags = if nr == 439 { d & !0x200 } else { 0 }; // AT_EACCESS: only one credential set.
            let path = fd::user_path(memory, b)?;
            let meta = metadata(&path, flags)?;
            if c & 1 != 0 && meta.kind != NodeKind::Directory && meta.mode & 0o111 == 0 {
                return Err(13);
            }
            Ok(0)
        }
        49 => fd::user_path(memory, a).and_then(|path| files.chdir(&path)),
        50 => files.fchdir(dir),
        56 => {
            let path = fd::user_path(memory, b)?;
            files.open(dir, &path, c, (d as u16) & !pcb.umask)
        }
        57 => files.close(dir),
        59 => files.pipe2(memory, a, b),
        61 => files.getdents64(memory, dir, b, c),
        62 => files.seek(dir, b as isize, c),
        78 => {
            let node = {
                let path = fd::user_path(memory, b)?;
                files.readlink(dir, &path)?
            };
            fsabi::readlink(memory, c, d, &node)
        }
        #[cfg(target_arch = "riscv64")]
        79 => {
            let meta = {
                let path = fd::user_path(memory, b)?;
                metadata(&path, d)?
            };
            fsabi::stat(memory, c, meta)
        }
        #[cfg(target_arch = "riscv64")]
        80 => fsabi::stat(memory, b, files.metadata(dir)?),
        #[cfg(target_arch = "loongarch64")]
        79 | 80 => Err(38),
        166 => {
            let old = pcb.umask;
            pcb.umask = (a as u16) & 0o777;
            Ok(old as usize)
        }
        291 => {
            if d & 0x8000_0000 != 0 || c & 0x6000 == 0x6000 {
                return Err(22);
            }
            let flags = c & !0x6000; // AT_STATX_SYNC_TYPE has no effect on the in-memory filesystem.
            let meta = {
                let path = fd::user_path(memory, b)?;
                metadata(&path, flags)?
            };
            fsabi::statx(memory, e, meta)
        }
        _ => unreachable!(),
    }
}
