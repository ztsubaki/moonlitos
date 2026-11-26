//! Linux filesystem result layouts shared by RV64 and LA64. Marshal fields
//! explicitly so kernel Rust layout, alignment and padding never reach userspace.

use alloc::vec::Vec;

use crate::{
    mm::{PAGE_SIZE, user::UserMemory},
    paging::MapFlags,
    vfs::{
        fs::{DirEntry, Error, Metadata, NodeKind, NodeRef},
        path,
    },
};

type Result<T = usize> = core::result::Result<T, isize>;
pub(super) const ENOENT: isize = 2;
const ENOMEM: isize = 12;
const EFAULT: isize = 14;
pub(super) const EEXIST: isize = 17;
pub(super) const ENOTDIR: isize = 20;
pub(super) const EISDIR: isize = 21;
const EINVAL: isize = 22;
const EFBIG: isize = 27;
const EROFS: isize = 30;
const ERANGE: isize = 34;
pub(super) const ENAMETOOLONG: isize = 36;
const ENOTEMPTY: isize = 39;
pub(super) const ELOOP: isize = 40;
const EOVERFLOW: isize = 75;
#[cfg(target_arch = "riscv64")]
const STAT_SIZE: usize = 128;
const STATX_SIZE: usize = 256;

pub(super) fn errno(error: Error) -> isize {
    match error {
        Error::InvalidPath | Error::InvalidName | Error::InvalidOffset => EINVAL,
        Error::NotFound => ENOENT,
        Error::AlreadyExists => EEXIST,
        Error::NotDirectory => ENOTDIR,
        Error::IsDirectory => EISDIR,
        Error::DirectoryNotEmpty => ENOTEMPTY,
        Error::FileTooLarge => EFBIG,
        Error::OutOfMemory => ENOMEM,
        Error::SymlinkLoop => ELOOP,
        Error::ReadOnly => EROFS,
        Error::NameTooLong => ENAMETOOLONG,
    }
}

/// These fields are always known. Access and status-change timestamps are not
/// tracked. Only unchanged CPIO metadata carries a known modification time.
const STATX_TYPE: u32 = 0x001;
const STATX_MODE: u32 = 0x002;
const STATX_NLINK: u32 = 0x004;
const STATX_UID: u32 = 0x008;
const STATX_GID: u32 = 0x010;
const STATX_MTIME: u32 = 0x040;
const STATX_INO: u32 = 0x100;
const STATX_SIZE_BIT: u32 = 0x200;
const STATX_BLOCKS: u32 = 0x400;

fn put<const N: usize>(out: &mut [u8], offset: usize, field: [u8; N]) {
    out[offset..offset + N].copy_from_slice(&field);
}

fn blocks(metadata: Metadata) -> u64 {
    // RamFs stores dense byte streams, with no backing block allocator.
    // Report 512-byte units of logical data, excluding in-memory bookkeeping.
    (metadata.size as u64).div_ceil(512)
}

#[cfg(target_arch = "riscv64")]
fn encode_stat(metadata: Metadata) -> [u8; STAT_SIZE] {
    let mut out = [0; STAT_SIZE];
    let major = u64::from(metadata.rdev_major);
    let minor = u64::from(metadata.rdev_minor);
    let rdev = (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12);
    put(&mut out, 8, metadata.ino.to_le_bytes());
    put(&mut out, 16, u32::from(metadata.mode).to_le_bytes());
    put(&mut out, 20, metadata.nlink.to_le_bytes());
    put(&mut out, 24, metadata.uid.to_le_bytes());
    put(&mut out, 28, metadata.gid.to_le_bytes());
    put(&mut out, 32, rdev.to_le_bytes());
    put(&mut out, 48, (metadata.size as u64).to_le_bytes());
    put(&mut out, 56, (PAGE_SIZE as u32).to_le_bytes());
    put(&mut out, 64, blocks(metadata).to_le_bytes());
    put(&mut out, 88, metadata.mtime.unwrap_or(0).to_le_bytes());
    out
}

fn encode_statx(metadata: Metadata) -> [u8; STATX_SIZE] {
    let mut out = [0; STATX_SIZE];
    let mut mask = STATX_TYPE
        | STATX_MODE
        | STATX_NLINK
        | STATX_UID
        | STATX_GID
        | STATX_INO
        | STATX_SIZE_BIT
        | STATX_BLOCKS;
    if let Some(mtime) = metadata.mtime {
        mask |= STATX_MTIME;
        put(&mut out, 0x70, mtime.to_le_bytes());
    }
    put(&mut out, 0x00, mask.to_le_bytes());
    put(&mut out, 0x04, (PAGE_SIZE as u32).to_le_bytes());
    put(&mut out, 0x10, metadata.nlink.to_le_bytes());
    put(&mut out, 0x14, metadata.uid.to_le_bytes());
    put(&mut out, 0x18, metadata.gid.to_le_bytes());
    put(&mut out, 0x1c, metadata.mode.to_le_bytes());
    put(&mut out, 0x20, metadata.ino.to_le_bytes());
    put(&mut out, 0x28, (metadata.size as u64).to_le_bytes());
    put(&mut out, 0x30, blocks(metadata).to_le_bytes());
    put(&mut out, 0x80, metadata.rdev_major.to_le_bytes());
    put(&mut out, 0x84, metadata.rdev_minor.to_le_bytes());
    out
}

/// asm-generic struct stat for native RV64 fstat/newfstatat.
#[cfg(target_arch = "riscv64")]
pub(super) fn stat(memory: &mut UserMemory, addr: usize, metadata: Metadata) -> Result {
    let bytes = encode_stat(metadata);
    write_checked(memory, addr, &bytes)?;
    Ok(0)
}

/// Linux struct statx for LA64 (also usable on RV64).
pub(super) fn statx(memory: &mut UserMemory, addr: usize, metadata: Metadata) -> Result {
    let bytes = encode_statx(metadata);
    write_checked(memory, addr, &bytes)?;
    Ok(0)
}

pub(super) fn readlink(memory: &mut UserMemory, addr: usize, len: usize, node: &NodeRef) -> Result {
    if len == 0 {
        return Err(EINVAL);
    }
    let bytes = node.read_link().map_err(errno)?.as_bytes();
    let count = len.min(bytes.len());
    write_checked(memory, addr, &bytes[..count])?;
    Ok(count)
}

/// Linux getcwd returns the copied length including its terminal NUL.
pub(super) fn getcwd(
    memory: &mut UserMemory,
    addr: usize,
    len: usize,
    root: &NodeRef,
    cwd: &NodeRef,
) -> Result {
    let path = path::getcwd(root, cwd).map_err(errno)?;
    let count = path.len() + 1;
    if len < count {
        return Err(ERANGE);
    }
    check_write(memory, addr, count)?;
    write_bytes(memory, addr, path.as_bytes());
    write_bytes(memory, addr + path.len(), &[0]);
    Ok(count)
}

/// State of one open directory description, shared by dup and fork. A snapshot
/// keeps cookies meaningful even when names are inserted or removed mid-scan.
#[derive(Default)]
pub(super) struct DirCursor {
    entries: Option<Vec<DirEntry>>,
    next: usize,
}

const DIRENT_HEADER: usize = 19;

fn dirent_len(name: &str) -> Result<usize> {
    name.len()
        .checked_add(DIRENT_HEADER + 1 + 7)
        .map(|len| len & !7)
        .filter(|&len| len <= u16::MAX as usize)
        .ok_or(EOVERFLOW)
}

fn dirent_header(ino: u64, cookie: i64, reclen: u16, kind: NodeKind) -> [u8; DIRENT_HEADER] {
    let mut header = [0; DIRENT_HEADER];
    put(&mut header, 0, ino.to_le_bytes());
    put(&mut header, 8, cookie.to_le_bytes());
    put(&mut header, 16, reclen.to_le_bytes());
    header[18] = kind.dirent_type();
    header
}

pub(super) fn getdents64(
    memory: &mut UserMemory,
    addr: usize,
    len: usize,
    dir: &NodeRef,
    cursor: &mut DirCursor,
) -> Result {
    if cursor.entries.is_none() {
        cursor.entries = Some(dir.read_dir().map_err(errno)?);
    }
    let entries = cursor.entries.as_deref().unwrap();
    let mut done = 0;
    loop {
        let (name, ino, kind) = match cursor.next {
            0 => (".", dir.ino(), NodeKind::Directory),
            1 => (
                "..",
                dir.parent().as_ref().unwrap_or(dir).ino(),
                NodeKind::Directory,
            ),
            index => {
                let Some(entry) = entries.get(index - 2) else {
                    break;
                };
                (entry.name.as_str(), entry.ino, entry.kind)
            }
        };
        let reclen = match dirent_len(name) {
            Ok(reclen) => reclen,
            Err(error) if done == 0 => return Err(error),
            Err(_) => break,
        };
        if reclen > len - done {
            if done == 0 {
                return Err(EINVAL);
            }
            break;
        }
        let Some(record) = addr
            .checked_add(done)
            .filter(|&record| memory.permits(record, reclen, MapFlags::WRITE))
        else {
            if done == 0 {
                return Err(EFAULT);
            }
            break;
        };
        let cookie = cursor.next + 1;
        let header = dirent_header(ino, cookie as i64, reclen as u16, kind);
        write_bytes(memory, record, &header);
        write_bytes(memory, record + DIRENT_HEADER, name.as_bytes());
        // One NUL and at most seven alignment bytes.
        let payload_end = DIRENT_HEADER + name.len();
        write_bytes(
            memory,
            record + payload_end,
            &[0; 8][..reclen - payload_end],
        );
        cursor.next = cookie;
        done += reclen;
    }
    Ok(done)
}

fn check_write(memory: &UserMemory, addr: usize, len: usize) -> Result<()> {
    if !memory.permits(addr, len, MapFlags::WRITE) {
        return Err(EFAULT);
    }
    Ok(())
}

fn write_checked(memory: &mut UserMemory, addr: usize, bytes: &[u8]) -> Result<()> {
    check_write(memory, addr, bytes.len())?;
    write_bytes(memory, addr, bytes);
    Ok(())
}

fn write_bytes(memory: &mut UserMemory, mut addr: usize, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let out = memory.writable_chunk(addr).expect("validated user output");
        let count = out.len().min(bytes.len());
        out[..count].copy_from_slice(&bytes[..count]);
        addr += count;
        bytes = &bytes[count..];
    }
}

#[cfg(feature = "boot-checks")]
pub(super) fn run_tests() {
    use crate::{
        mm::user::USER_BASE,
        vfs::fs::{FileSystem, ramfs::RamFs},
    };

    let mut memory = UserMemory::new().unwrap();
    let access = MapFlags::READ | MapFlags::WRITE | MapFlags::USER;
    for base in [USER_BASE, USER_BASE + PAGE_SIZE] {
        memory.map_page(base, access).unwrap().fill(0xa5);
    }
    let root = RamFs::new().root();
    let dir = root.create("actual", NodeKind::Directory).unwrap();
    let link = dir.symlink("link", "/actual").unwrap();

    // Cross a page boundary without exposing padding or touching byte 256.
    let addr = USER_BASE + PAGE_SIZE - 16;
    let next = USER_BASE + PAGE_SIZE;
    let mut metadata = link.metadata();
    metadata.uid = 1000;
    metadata.gid = 1100;
    metadata.mtime = Some(1_700_000_000);
    assert_eq!(statx(&mut memory, addr, metadata), Ok(0));
    let first = memory.readable_chunk(addr).unwrap();
    let tail = memory.readable_chunk(next).unwrap();
    assert_eq!(&first[..4], &0x75fu32.to_le_bytes());
    assert_eq!(&tail[0x04..0x08], &1000u32.to_le_bytes());
    assert_eq!(&tail[0x08..0x0c], &1100u32.to_le_bytes());
    assert_eq!(&tail[0x0c..0x0e], &0o120777u16.to_le_bytes());
    assert_eq!(&tail[0x10..0x18], &link.ino().to_le_bytes());
    assert_eq!(&tail[0x18..0x20], &7u64.to_le_bytes());
    assert_eq!(&tail[0x60..0x68], &1_700_000_000i64.to_le_bytes());
    assert!(tail[0x68..0xf0].iter().all(|&byte| byte == 0));
    assert_eq!(tail[0xf0], 0xa5);
    #[cfg(target_arch = "riscv64")]
    {
        let addr = USER_BASE + 256;
        assert_eq!(stat(&mut memory, addr, metadata), Ok(0));
        let bytes = memory.readable_chunk(addr).unwrap();
        assert_eq!(&bytes[8..16], &link.ino().to_le_bytes());
        assert_eq!(&bytes[16..20], &0o120777u32.to_le_bytes());
        assert_eq!(&bytes[48..56], &7u64.to_le_bytes());
        assert_eq!(&bytes[88..96], &1_700_000_000i64.to_le_bytes());
        assert_eq!(bytes[128], 0xa5);
    }

    let mut cursor = DirCursor::default();
    assert_eq!(
        getdents64(&mut memory, addr, 23, &dir, &mut cursor),
        Err(EINVAL)
    );
    assert_eq!(
        getdents64(&mut memory, 0, 24, &dir, &mut cursor),
        Err(EFAULT)
    );
    assert_eq!(getdents64(&mut memory, addr, 47, &dir, &mut cursor), Ok(24));
    assert_eq!(
        &memory.readable_chunk(addr).unwrap()[..8],
        &dir.ino().to_le_bytes()
    );
    assert_eq!(
        &memory.readable_chunk(addr).unwrap()[8..16],
        &1i64.to_le_bytes()
    );
    assert_eq!(
        &memory.readable_chunk(next).unwrap()[..8],
        b"\x18\0\x04.\0\0\0\0"
    );
    assert_eq!(getdents64(&mut memory, next, 52, &dir, &mut cursor), Ok(48));
    let entries = memory.readable_chunk(next).unwrap();
    assert_eq!(&entries[..8], &root.ino().to_le_bytes());
    assert_eq!(&entries[19..22], b"..\0");
    assert_eq!(&entries[24..32], &link.ino().to_le_bytes());
    assert_eq!(&entries[32..40], &3i64.to_le_bytes());
    assert_eq!(&entries[40..48], b"\x18\0\x0alink\0");
    assert_eq!(getdents64(&mut memory, 0, 0, &dir, &mut cursor), Ok(0));

    let addr = USER_BASE + PAGE_SIZE - 4;
    assert_eq!(getcwd(&mut memory, addr, 7, &root, &dir), Err(ERANGE));
    assert_eq!(getcwd(&mut memory, addr, 8, &root, &dir), Ok(8));
    assert_eq!(memory.readable_chunk(addr).unwrap(), b"/act");
    assert_eq!(&memory.readable_chunk(next).unwrap()[..4], b"ual\0");
    memory.writable_chunk(addr).unwrap().fill(0xa5);
    assert_eq!(readlink(&mut memory, addr, 3, &link), Ok(3));
    assert_eq!(memory.readable_chunk(addr).unwrap(), b"/ac\xa5");
    log::info!("filesystem ABI suite PASS");
}
