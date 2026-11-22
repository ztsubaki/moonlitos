//! Filesystem objects own their nodes; open nodes remain valid after unlink.
//! Directory operations are atomic per directory. Names are single components,
//! excluding empty strings, `.`, `..`, `/` and NUL. No hard links or symlinks yet.

pub mod ramfs;

use alloc::{string::String, sync::Arc, vec::Vec};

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Directory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub kind: NodeKind,
    /// File length in bytes; number of children for directories.
    pub size: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: NodeKind,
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
    fn lookup(&self, name: &str) -> Result<NodeRef>;
    fn create(&self, name: &str, kind: NodeKind) -> Result<NodeRef>;
    /// Remove a file or empty directory. Existing node references stay valid.
    fn unlink(&self, name: &str) -> Result<()>;
    /// Return a snapshot, without synthetic `.` or `..` entries.
    fn read_dir(&self) -> Result<Vec<DirEntry>>;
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
