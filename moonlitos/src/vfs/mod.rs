//! Filesystem registry and the root selected during boot.
//! Filesystems own nodes; file handles own their cursors.

pub mod file;
pub mod fs;
pub(crate) mod path;
pub(crate) mod tests;

use alloc::{sync::Arc, vec::Vec};
use fs::{FileSystem, NodeRef};
use spin::Mutex;

/// Own all registered system filesystems.
pub static VFS: Mutex<Vfs> = Mutex::new(Vfs::new());

pub struct Vfs {
    filesystems: Vec<Arc<dyn FileSystem>>,
    root: Option<NodeRef>,
}

impl Vfs {
    pub const fn new() -> Self {
        Self {
            filesystems: Vec::new(),
            root: None,
        }
    }

    pub fn register_filesystem(&mut self, filesystem: Arc<dyn FileSystem>) {
        self.filesystems.push(filesystem);
    }

    pub fn filesystems(&self) -> &[Arc<dyn FileSystem>] {
        &self.filesystems
    }

    pub(crate) fn mount_root(&mut self, root: NodeRef) {
        assert!(self.root.is_none());
        self.root = Some(root);
    }

    pub(crate) fn root(&self) -> Option<&NodeRef> {
        self.root.as_ref()
    }
}
