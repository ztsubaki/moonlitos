//! Writable RAM filesystem with owned file contents and no boot/archive coupling.
//! One lock per node and no parent links keep the ownership graph acyclic.

use super::{
    DirEntry, Error, FileSystem, Metadata, Node, NodeKind, NodeRef, Result, validate_name,
};
use alloc::{collections::BTreeMap, string::String, sync::Arc, vec::Vec};
use spin::Mutex;

pub struct RamFs {
    root: Arc<RamNode>,
}

impl RamFs {
    /// Create an independent empty filesystem.
    pub fn new() -> Self {
        Self {
            root: RamNode::allocate(NodeKind::Directory),
        }
    }

    /// Merge directories while creating missing parents.
    pub(crate) fn mkdir_all(&self, path: &str) -> Result<()> {
        self.path_node(path, NodeKind::Directory)?;
        Ok(())
    }

    /// Move owned contents into a file, replacing and truncating duplicates.
    pub(crate) fn insert_file(&self, path: &str, contents: Vec<u8>) -> Result<()> {
        let node = self.path_node(path, NodeKind::File)?;
        let mut data = node.data.lock();
        let Data::File(bytes) = &mut *data else {
            return Err(Error::IsDirectory);
        };
        *bytes = contents;
        Ok(())
    }

    fn path_node(&self, path: &str, kind: NodeKind) -> Result<Arc<RamNode>> {
        if path.is_empty()
            || path.starts_with('/')
            || path.contains('\0')
            || path.split('/').any(|part| part == "..")
            || (kind == NodeKind::File && path.ends_with('/'))
        {
            return Err(Error::InvalidPath);
        }
        // Validate the whole path before creating any parent directories.
        let mut parts = path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .peekable();
        let mut node = Arc::clone(&self.root);
        while let Some(part) = parts.next() {
            let child_kind = if parts.peek().is_some() {
                NodeKind::Directory
            } else {
                kind
            };
            node = node.child(part, child_kind, true)?;
        }
        if node.metadata().kind != kind {
            return Err(Error::InvalidPath);
        }
        Ok(node)
    }
}

impl FileSystem for RamFs {
    fn root(&self) -> NodeRef {
        self.root.clone()
    }
}

enum Data {
    File(Vec<u8>),
    Directory(BTreeMap<String, Arc<RamNode>>),
}

struct RamNode {
    data: Mutex<Data>,
}

impl RamNode {
    fn allocate(kind: NodeKind) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(match kind {
                NodeKind::File => Data::File(Vec::new()),
                NodeKind::Directory => Data::Directory(BTreeMap::new()),
            }),
        })
    }

    fn resize(data: &mut Vec<u8>, size: usize) -> Result<()> {
        if size > isize::MAX as usize {
            return Err(Error::FileTooLarge);
        }
        if size > data.len() {
            data.try_reserve(size - data.len())
                .map_err(|_| Error::OutOfMemory)?;
        }
        data.resize(size, 0);
        Ok(())
    }

    fn child(&self, name: &str, kind: NodeKind, merge: bool) -> Result<Arc<Self>> {
        validate_name(name)?;
        let mut data = self.data.lock();
        let Data::Directory(children) = &mut *data else {
            return Err(Error::NotDirectory);
        };
        if let Some(node) = children.get(name) {
            if !merge {
                return Err(Error::AlreadyExists);
            }
            return match (kind, node.metadata().kind) {
                (NodeKind::File, NodeKind::Directory) => Err(Error::IsDirectory),
                (NodeKind::Directory, NodeKind::File) => Err(Error::NotDirectory),
                _ => Ok(Arc::clone(node)),
            };
        }
        let node = Self::allocate(kind);
        children.insert(String::from(name), Arc::clone(&node));
        Ok(node)
    }
}

impl Node for RamNode {
    fn metadata(&self) -> Metadata {
        match &*self.data.lock() {
            Data::File(data) => Metadata {
                kind: NodeKind::File,
                size: data.len(),
            },
            Data::Directory(children) => Metadata {
                kind: NodeKind::Directory,
                size: children.len(),
            },
        }
    }

    fn lookup(&self, name: &str) -> Result<NodeRef> {
        validate_name(name)?;
        let data = self.data.lock();
        let Data::Directory(children) = &*data else {
            return Err(Error::NotDirectory);
        };
        children
            .get(name)
            .map(|node| node.clone() as NodeRef)
            .ok_or(Error::NotFound)
    }

    fn create(&self, name: &str, kind: NodeKind) -> Result<NodeRef> {
        Ok(self.child(name, kind, false)?)
    }

    fn unlink(&self, name: &str) -> Result<()> {
        validate_name(name)?;
        let mut data = self.data.lock();
        let Data::Directory(children) = &mut *data else {
            return Err(Error::NotDirectory);
        };
        let node = children.get(name).ok_or(Error::NotFound)?;
        let metadata = node.metadata();
        if metadata.kind == NodeKind::Directory && metadata.size != 0 {
            return Err(Error::DirectoryNotEmpty);
        }
        children.remove(name);
        Ok(())
    }

    fn read_dir(&self) -> Result<Vec<DirEntry>> {
        let data = self.data.lock();
        let Data::Directory(children) = &*data else {
            return Err(Error::NotDirectory);
        };
        Ok(children
            .iter()
            .map(|(name, node)| DirEntry {
                name: name.clone(),
                kind: node.metadata().kind,
            })
            .collect())
    }

    fn read_at(&self, offset: usize, buffer: &mut [u8]) -> Result<usize> {
        let data = self.data.lock();
        let Data::File(data) = &*data else {
            return Err(Error::IsDirectory);
        };
        if offset >= data.len() {
            return Ok(0);
        }
        let count = buffer.len().min(data.len() - offset);
        buffer[..count].copy_from_slice(&data[offset..offset + count]);
        Ok(count)
    }

    fn write_at(&self, offset: usize, buffer: &[u8]) -> Result<usize> {
        let mut data = self.data.lock();
        let Data::File(data) = &mut *data else {
            return Err(Error::IsDirectory);
        };
        if buffer.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(buffer.len())
            .ok_or(Error::FileTooLarge)?;
        if end > data.len() {
            Self::resize(data, end)?;
        }
        data[offset..end].copy_from_slice(buffer);
        Ok(buffer.len())
    }

    fn truncate(&self, size: usize) -> Result<()> {
        let mut data = self.data.lock();
        let Data::File(data) = &mut *data else {
            return Err(Error::IsDirectory);
        };
        Self::resize(data, size)
    }
}
