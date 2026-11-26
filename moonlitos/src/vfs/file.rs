//! Each open has its own cursor. Sharing an inode does not share the cursor;
//! truncate changes file length but leaves every open cursor unchanged.

use super::fs::{Error, Metadata, NodeKind, NodeRef, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekFrom {
    Start(usize),
    Current(isize),
    End(isize),
}

pub struct File {
    node: NodeRef,
    offset: usize,
}

impl File {
    pub fn new(node: NodeRef) -> Result<Self> {
        match node.kind() {
            NodeKind::File => (),
            NodeKind::Directory => return Err(Error::IsDirectory),
            _ => return Err(Error::InvalidPath),
        }
        Ok(Self { node, offset: 0 })
    }

    pub(crate) fn node(&self) -> &NodeRef {
        &self.node
    }

    pub fn metadata(&self) -> Metadata {
        self.node.metadata()
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let count = self.node.read_at(self.offset, buffer)?;
        self.offset += count;
        Ok(count)
    }

    pub fn write(&mut self, buffer: &[u8]) -> Result<usize> {
        let count = self.node.write_at(self.offset, buffer)?;
        self.offset += count;
        Ok(count)
    }

    pub fn seek(&mut self, from: SeekFrom) -> Result<usize> {
        let offset = match from {
            SeekFrom::Start(offset) => offset,
            SeekFrom::Current(delta) => self
                .offset
                .checked_add_signed(delta)
                .ok_or(Error::InvalidOffset)?,
            SeekFrom::End(delta) => self
                .metadata()
                .size
                .checked_add_signed(delta)
                .ok_or(Error::InvalidOffset)?,
        };
        self.offset = offset;
        Ok(offset)
    }

    pub fn truncate(&self, size: usize) -> Result<()> {
        self.node.truncate(size)
    }
}
