//! Writable RAM filesystem with owned file contents and no boot/archive coupling.
//! Weak parent links allow `..` without creating ownership cycles.

use super::{
    DirEntry, Error, FileSystem, Metadata, Node, NodeKind, NodeRef, Result, allocate_ino,
    copy_name, validate_link, validate_name,
};
use alloc::{
    collections::BTreeMap,
    string::String,
    sync::{Arc, Weak},
    vec::Vec,
};
use spin::Mutex;

pub struct RamFs {
    root: Arc<RamNode>,
}

impl RamFs {
    /// Create an independent empty filesystem.
    pub fn new() -> Self {
        Self {
            root: RamNode::allocate(
                Data::Directory(BTreeMap::new()),
                None,
                None,
                Attributes::directory(),
            ),
        }
    }

    /// Import real directory attributes, merging with any implicit parent.
    pub(crate) fn import_dir(&self, path: &str, attrs: Attributes) -> Result<()> {
        match self.import_parent(path, NodeKind::Directory)? {
            Some((parent, name)) => {
                parent.put_child(
                    name,
                    Data::Directory(BTreeMap::new()),
                    None,
                    Some(attrs),
                    true,
                )?;
            }
            None => self.root.state.lock().attrs = attrs,
        }
        Ok(())
    }

    pub(crate) fn import_file(
        &self,
        path: &str,
        contents: Vec<u8>,
        attrs: Attributes,
    ) -> Result<()> {
        let (parent, name) = self
            .import_parent(path, NodeKind::File)?
            .ok_or(Error::InvalidPath)?;
        parent.put_child(name, Data::File(contents), None, Some(attrs), true)?;
        Ok(())
    }

    pub(crate) fn import_link(&self, path: &str, target: String, attrs: Attributes) -> Result<()> {
        validate_link(&target)?;
        let (parent, name) = self
            .import_parent(path, NodeKind::Symlink)?
            .ok_or(Error::InvalidPath)?;
        parent.put_child(name, Data::Symlink, Some(target), Some(attrs), true)?;
        Ok(())
    }

    /// Archive names are tree entries, not runtime paths: never follow links
    /// or allow an entry name to traverse outside its imported parent.
    fn import_parent<'a>(
        &self,
        path: &'a str,
        kind: NodeKind,
    ) -> Result<Option<(Arc<RamNode>, &'a str)>> {
        if path.is_empty()
            || path.starts_with('/')
            || path.contains('\0')
            || path.split('/').any(|part| part == "..")
            || (kind != NodeKind::Directory && (path.ends_with('/') || path.ends_with("/.")))
        {
            return Err(Error::InvalidPath);
        }
        let mut parts = path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .peekable();
        let mut node = Arc::clone(&self.root);
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return Ok(Some((node, part)));
            }
            node = node.put_child(part, Data::Directory(BTreeMap::new()), None, None, true)?;
        }
        Ok(None)
    }
}

impl FileSystem for RamFs {
    fn root(&self) -> NodeRef {
        self.root.clone()
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Attributes {
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub mtime: Option<i64>,
}

impl Attributes {
    fn directory() -> Self {
        Self {
            mode: 0o755,
            ..Self::default()
        }
    }
}

enum Data {
    File(Vec<u8>),
    Directory(BTreeMap<String, Arc<RamNode>>),
    Symlink,
    CharacterDevice { major: u32, minor: u32 },
}

impl Data {
    fn kind(&self) -> NodeKind {
        match self {
            Self::File(_) => NodeKind::File,
            Self::Directory(_) => NodeKind::Directory,
            Self::Symlink => NodeKind::Symlink,
            Self::CharacterDevice { .. } => NodeKind::CharacterDevice,
        }
    }

    fn io_error(&self) -> Error {
        if matches!(self, Self::Directory(_)) {
            Error::IsDirectory
        } else {
            Error::InvalidPath
        }
    }
}

struct State {
    data: Data,
    attrs: Attributes,
    linked: bool,
}

struct RamNode {
    ino: u64,
    kind: NodeKind,
    /// A link's payload is immutable for the lifetime of its inode.
    target: Option<String>,
    state: Mutex<State>,
    this: Weak<Self>,
    parent: Option<Weak<Self>>,
}

impl RamNode {
    fn allocate(
        data: Data,
        target: Option<String>,
        parent: Option<Weak<Self>>,
        attrs: Attributes,
    ) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            ino: allocate_ino(),
            kind: data.kind(),
            target,
            state: Mutex::new(State {
                data,
                attrs,
                linked: true,
            }),
            this: this.clone(),
            parent,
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

    fn put_child(
        &self,
        name: &str,
        data: Data,
        target: Option<String>,
        attrs: Option<Attributes>,
        importing: bool,
    ) -> Result<Arc<Self>> {
        validate_name(name)?;
        let mut state = self.state.lock();
        let State {
            data: parent_data,
            attrs: parent_attrs,
            linked,
        } = &mut *state;
        let Data::Directory(children) = parent_data else {
            return Err(Error::NotDirectory);
        };
        if !*linked {
            return Err(Error::NotFound);
        }
        let kind = data.kind();
        if let Some(old) = children.get_mut(name) {
            if !importing {
                return Err(Error::AlreadyExists);
            }
            if old.kind != kind {
                return Err(if kind == NodeKind::Directory {
                    Error::NotDirectory
                } else if old.kind == NodeKind::Directory {
                    Error::IsDirectory
                } else {
                    Error::AlreadyExists
                });
            }
            if kind != NodeKind::Symlink {
                let mut state = old.state.lock();
                if let Some(attrs) = attrs {
                    state.attrs = attrs;
                }
                if kind == NodeKind::File {
                    state.data = data;
                }
                return Ok(Arc::clone(old));
            }
            // A duplicate archive symlink can replace its immutable payload;
            // the import tree has not yet been published.
            let node = Self::allocate(
                data,
                target,
                Some(self.this.clone()),
                attrs.unwrap_or_default(),
            );
            old.state.lock().linked = false;
            *old = Arc::clone(&node);
            return Ok(node);
        }
        let name = copy_name(name)?;
        let node = Self::allocate(
            data,
            target,
            Some(self.this.clone()),
            attrs.unwrap_or_else(Attributes::directory),
        );
        children.insert(name, Arc::clone(&node));
        if !importing {
            parent_attrs.mtime = None;
        }
        Ok(node)
    }
}

impl Node for RamNode {
    fn metadata(&self) -> Metadata {
        let state = self.state.lock();
        let size = match &state.data {
            Data::File(data) => data.len(),
            Data::Symlink => self.target.as_deref().unwrap().len(),
            _ => 0,
        };
        let mut metadata = Metadata::new(self.kind, self.ino, state.attrs.mode, size);
        metadata.uid = state.attrs.uid;
        metadata.gid = state.attrs.gid;
        metadata.mtime = state.attrs.mtime;
        if let Data::CharacterDevice { major, minor } = &state.data {
            metadata.rdev_major = *major;
            metadata.rdev_minor = *minor;
        }
        if !state.linked {
            metadata.nlink = 0;
        } else if let Data::Directory(children) = &state.data {
            // `.` and our parent entry, plus `..` from each direct subdirectory.
            metadata.nlink += children
                .values()
                .filter(|node| node.kind == NodeKind::Directory)
                .count() as u32;
        }
        metadata
    }

    fn kind(&self) -> NodeKind {
        self.kind
    }

    fn ino(&self) -> u64 {
        self.ino
    }

    fn parent(&self) -> Option<NodeRef> {
        self.parent
            .as_ref()?
            .upgrade()
            .map(|parent| parent as NodeRef)
    }

    fn lookup(&self, name: &str) -> Result<NodeRef> {
        validate_name(name)?;
        let state = self.state.lock();
        let Data::Directory(children) = &state.data else {
            return Err(Error::NotDirectory);
        };
        children
            .get(name)
            .map(|node| node.clone() as NodeRef)
            .ok_or(Error::NotFound)
    }

    fn create(&self, name: &str, kind: NodeKind) -> Result<NodeRef> {
        let mode = if kind == NodeKind::Directory {
            0o755
        } else {
            0o644
        };
        self.create_with_mode(name, kind, mode)
    }

    fn create_with_mode(&self, name: &str, kind: NodeKind, mode: u16) -> Result<NodeRef> {
        let data = match kind {
            NodeKind::File => Data::File(Vec::new()),
            NodeKind::Directory => Data::Directory(BTreeMap::new()),
            _ => return Err(Error::InvalidPath),
        };
        Ok(self.put_child(
            name,
            data,
            None,
            Some(Attributes {
                mode,
                ..Attributes::default()
            }),
            false,
        )?)
    }

    fn symlink(&self, name: &str, target: &str) -> Result<NodeRef> {
        validate_link(target)?;
        let target = copy_name(target)?;
        let attrs = Attributes {
            mode: 0o777,
            ..Attributes::default()
        };
        Ok(self.put_child(name, Data::Symlink, Some(target), Some(attrs), false)?)
    }

    fn read_link(&self) -> Result<&str> {
        self.target.as_deref().ok_or(Error::InvalidPath)
    }

    fn mknod(&self, name: &str, mode: u16, major: u32, minor: u32) -> Result<NodeRef> {
        let attrs = Attributes {
            mode,
            ..Attributes::default()
        };
        Ok(self.put_child(
            name,
            Data::CharacterDevice { major, minor },
            None,
            Some(attrs),
            false,
        )?)
    }

    fn unlink(&self, name: &str, kind: NodeKind) -> Result<()> {
        validate_name(name)?;
        let mut state = self.state.lock();
        let Data::Directory(children) = &mut state.data else {
            return Err(Error::NotDirectory);
        };
        let node = children.get(name).ok_or(Error::NotFound)?;
        match (kind, node.kind) {
            (NodeKind::File, NodeKind::Directory) => return Err(Error::IsDirectory),
            (NodeKind::Directory, other) if other != NodeKind::Directory => {
                return Err(Error::NotDirectory);
            }
            (NodeKind::File | NodeKind::Directory, _) => (),
            _ => return Err(Error::InvalidPath),
        }
        {
            // Lock order is parent to child. A retained directory handle may
            // not create a child between this emptiness check and removal.
            let mut child = node.state.lock();
            if matches!(&child.data, Data::Directory(entries) if !entries.is_empty()) {
                return Err(Error::DirectoryNotEmpty);
            }
            child.linked = false;
        }
        children.remove(name);
        state.attrs.mtime = None;
        Ok(())
    }

    fn read_dir(&self) -> Result<Vec<DirEntry>> {
        let state = self.state.lock();
        let Data::Directory(children) = &state.data else {
            return Err(Error::NotDirectory);
        };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(children.len())
            .map_err(|_| Error::OutOfMemory)?;
        for (name, node) in children {
            entries.push(DirEntry {
                name: copy_name(name)?,
                kind: node.kind,
                ino: node.ino,
            });
        }
        Ok(entries)
    }

    fn entry_name(&self, child: &NodeRef) -> Result<String> {
        let ino = child.ino();
        let state = self.state.lock();
        let Data::Directory(children) = &state.data else {
            return Err(Error::NotDirectory);
        };
        children
            .iter()
            .find_map(|(name, node)| (node.ino == ino).then_some(name))
            .map_or(Err(Error::NotFound), |name| copy_name(name))
    }

    fn read_at(&self, offset: usize, buffer: &mut [u8]) -> Result<usize> {
        let state = self.state.lock();
        let Data::File(data) = &state.data else {
            return Err(state.data.io_error());
        };
        if offset >= data.len() {
            return Ok(0);
        }
        let count = buffer.len().min(data.len() - offset);
        buffer[..count].copy_from_slice(&data[offset..offset + count]);
        Ok(count)
    }

    fn write_at(&self, offset: usize, buffer: &[u8]) -> Result<usize> {
        let mut state = self.state.lock();
        let Data::File(data) = &mut state.data else {
            return Err(state.data.io_error());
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
        state.attrs.mtime = None;
        Ok(buffer.len())
    }

    fn truncate(&self, size: usize) -> Result<()> {
        let mut state = self.state.lock();
        let Data::File(data) = &mut state.data else {
            return Err(state.data.io_error());
        };
        Self::resize(data, size)?;
        state.attrs.mtime = None;
        Ok(())
    }
}
