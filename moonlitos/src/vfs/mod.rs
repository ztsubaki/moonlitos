//! System filesystem registry, accessed through `VFS.lock()`. Drivers register
//! completed filesystems without explicit initialization or root selection.
//! Filesystems own nodes; file handles own their cursors.

pub mod file;
pub mod fs;
pub(crate) mod tests;

use alloc::{sync::Arc, vec::Vec};
use fs::FileSystem;
use spin::Mutex;

/// Own all registered system filesystems.
pub static VFS: Mutex<Vfs> = Mutex::new(Vfs::new());

pub struct Vfs {
    filesystems: Vec<Arc<dyn FileSystem>>,
}

impl Vfs {
    pub const fn new() -> Self {
        Self {
            filesystems: Vec::new(),
        }
    }

    pub fn register_filesystem(&mut self, filesystem: Arc<dyn FileSystem>) {
        self.filesystems.push(filesystem);
    }

    pub fn filesystems(&self) -> &[Arc<dyn FileSystem>] {
        &self.filesystems
    }
}
