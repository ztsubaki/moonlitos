//! Filesystem objects own their nodes; open nodes remain valid after unlink.
//! Directory operations are atomic per directory. Names are single components,
//! excluding empty strings, `.`, `..`, `/` and NUL. Hard links are not supported.

pub mod ramfs;

use alloc::{string::String, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering};

pub type Result<T, E = Error> = core::result::Result<T, E>;
pub type NodeRef = Arc<dyn Node>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidPath,
    InvalidName,
    NotFound,
    AlreadyExists,
    NotDirectory,
    IsDirectory,
    DirectoryNotEmpty,
    InvalidOffset,
    FileTooLarge,
    OutOfMemory,
    SymlinkLoop,
    ReadOnly,
    NameTooLong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Directory,
    Symlink,
    CharacterDevice,
    Fifo,
}

impl NodeKind {
    pub const fn mode_bits(self) -> u16 {
        match self {
            Self::File => 0o100000,
            Self::Directory => 0o040000,
            Self::Symlink => 0o120000,
            Self::CharacterDevice => 0o020000,
            Self::Fifo => 0o010000,
        }
    }

    pub const fn dirent_type(self) -> u8 {
        (self.mode_bits() >> 12) as u8
    }
}

/// Allocate a stable inode identity independent of the source archive and of
/// memory addresses. Synthetic descriptor nodes share the same ID space.
pub(crate) fn allocate_ino() -> u64 {
    static NEXT_INO: AtomicU64 = AtomicU64::new(1);
    NEXT_INO.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub kind: NodeKind,
    /// Size of a regular file or link target in bytes; zero for other nodes.
    pub size: usize,
    pub ino: u64,
    /// File type and permission bits in Unix mode format.
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    /// Whole seconds since Unix epoch, when known.
    pub mtime: Option<i64>,
    pub rdev_major: u32,
    pub rdev_minor: u32,
}

impl Metadata {
    pub const fn new(kind: NodeKind, ino: u64, mode: u16, size: usize) -> Self {
        Self {
            kind,
            size,
            ino,
            mode: kind.mode_bits() | (mode & 0o7777),
            uid: 0,
            gid: 0,
            nlink: match kind {
                NodeKind::Directory => 2,
                _ => 1,
            },
            mtime: None,
            rdev_major: 0,
            rdev_minor: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: NodeKind,
    pub ino: u64,
}

pub trait FileSystem: Send + Sync {
    /// Must return the same directory node on every call. Nodes retain the
    /// resources needed for operation independently of the filesystem handle.
    fn root(&self) -> NodeRef;
}

/// Node kind and identity are stable: repeated lookup of a live directory entry
/// returns the same Arc allocation. Filesystem implementations validate names
/// and serialize node data. Operations use names or explicit byte offsets.
pub trait Node: Send + Sync {
    fn metadata(&self) -> Metadata;
    fn kind(&self) -> NodeKind {
        self.metadata().kind
    }
    fn ino(&self) -> u64 {
        self.metadata().ino
    }
    /// Optional stable-content view of a dynamic file for one open description.
    fn snapshot(&self) -> Option<Result<NodeRef>> {
        None
    }
    /// Parent for path traversal, if it still exists. The root has none.
    fn parent(&self) -> Option<NodeRef>;
    fn lookup(&self, name: &str) -> Result<NodeRef>;
    fn create(&self, name: &str, kind: NodeKind) -> Result<NodeRef>;
    fn create_with_mode(&self, name: &str, kind: NodeKind, _mode: u16) -> Result<NodeRef> {
        self.create(name, kind)
    }
    fn symlink(&self, _name: &str, _target: &str) -> Result<NodeRef> {
        Err(Error::ReadOnly)
    }
    /// A symlink target remains immutable for the lifetime of the node.
    fn read_link(&self) -> Result<&str> {
        Err(Error::InvalidPath)
    }
    fn mknod(&self, _name: &str, _mode: u16, _major: u32, _minor: u32) -> Result<NodeRef> {
        Err(Error::ReadOnly)
    }
    /// Remove an entry without following a link. `File` means any non-directory;
    /// `Directory` requires an empty directory.
    /// Existing node references stay valid.
    fn unlink(&self, name: &str, kind: NodeKind) -> Result<()>;
    /// Return a snapshot, without synthetic `.` or `..` entries.
    fn read_dir(&self) -> Result<Vec<DirEntry>>;
    /// Reverse lookup of a live child, for constructing canonical paths.
    fn entry_name(&self, child: &NodeRef) -> Result<String> {
        let ino = child.ino();
        self.read_dir()?
            .into_iter()
            .find(|entry| entry.ino == ino)
            .map(|entry| entry.name)
            .ok_or(Error::NotFound)
    }
    /// Return at most buffer.len() bytes; at/past EOF returns zero. Successful
    /// I/O counts must leave offset + count representable as usize.
    fn read_at(&self, offset: usize, buffer: &mut [u8]) -> Result<usize>;
    /// Writes beyond EOF and extensions by truncate must zero-fill the gap.
    /// A zero-length write never extends the file.
    /// Return at most buffer.len() bytes; errors do not advance an open cursor.
    fn write_at(&self, offset: usize, buffer: &[u8]) -> Result<usize>;
    fn truncate(&self, size: usize) -> Result<()>;
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        Err(Error::InvalidName)
    } else {
        Ok(())
    }
}

pub(crate) fn copy_name(name: &str) -> Result<String> {
    let mut copy = String::new();
    copy.try_reserve_exact(name.len())
        .map_err(|_| Error::OutOfMemory)?;
    copy.push_str(name);
    Ok(copy)
}

pub(crate) const PATH_MAX: usize = 4096;

pub(super) fn validate_link(target: &str) -> Result<()> {
    if target.len() >= PATH_MAX {
        Err(Error::NameTooLong)
    } else if target.is_empty() {
        Err(Error::NotFound)
    } else if target.contains('\0') {
        Err(Error::InvalidPath)
    } else {
        Ok(())
    }
}
