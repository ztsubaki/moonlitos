//! Walk names from a supplied directory, following links according to the
//! caller's final-component policy and stopping `..` at the mounted root.

use alloc::{borrow::Cow, string::String, vec::Vec};

use super::fs::{Error, NodeKind, NodeRef, PATH_MAX, Result, copy_name};

const MAX_SYMLINKS: usize = 40;

pub(crate) enum Target<'a> {
    Node(NodeRef),
    Entry {
        parent: NodeRef,
        name: Cow<'a, str>,
        trailing_slash: bool,
    },
}

impl Target<'_> {
    pub(crate) fn lookup(&self) -> Result<NodeRef> {
        match self {
            Self::Node(node) => Ok(node.clone()),
            Self::Entry {
                parent,
                name,
                trailing_slash,
            } => {
                let node = parent.lookup(name)?;
                if *trailing_slash {
                    require_dir(&node)?;
                }
                Ok(node)
            }
        }
    }
}

/// Resolve to the last raw directory entry, for unlink, mkdir, and nofollow
/// operations. All preceding components are followed, including symlinks.
pub(crate) fn resolve<'a>(root: &NodeRef, start: &NodeRef, path: &'a str) -> Result<Target<'a>> {
    walk(root, start, path, false)
}

/// Follow all symlinks. A missing final component is returned as an entry
/// under its resolved parent so that an open with O_CREAT can create it.
pub(crate) fn resolve_follow<'a>(
    root: &NodeRef,
    start: &NodeRef,
    path: &'a str,
) -> Result<Target<'a>> {
    walk(root, start, path, true)
}

enum Source<'a> {
    Path(&'a str),
    Link(NodeRef),
}

impl<'a> Source<'a> {
    fn text(&self) -> Result<&str> {
        match self {
            Self::Path(path) => Ok(path),
            Self::Link(node) => node.read_link(),
        }
    }

    fn name(&self, from: usize, to: usize) -> Result<Cow<'a, str>> {
        match self {
            Self::Path(path) => Ok(Cow::Borrowed(&path[from..to])),
            Self::Link(node) => Ok(Cow::Owned(copy_name(&node.read_link()?[from..to])?)),
        }
    }
}

fn walk<'a>(root: &NodeRef, start: &NodeRef, path: &'a str, follow: bool) -> Result<Target<'a>> {
    if path.is_empty() {
        return Err(Error::NotFound);
    }
    if path.len() >= PATH_MAX {
        return Err(Error::NameTooLong);
    }
    if path.contains('\0') {
        return Err(Error::InvalidPath);
    }
    let root_ino = root.ino();
    let mut current = if path.starts_with('/') || start.ino() == root_ino {
        root.clone()
    } else {
        start.clone()
    };
    let mut source = Source::Path(path);
    let mut at = 0;
    // Save suffixes while resolving their preceding links. The original path
    // is borrowed, and link bytes remain owned by their inodes.
    let mut pending = Vec::new();
    let mut trailing_slash = path.ends_with('/');
    let mut followed = 0;
    loop {
        let text = source.text()?;
        let part_and_rest = text[at..].trim_start_matches('/');
        if part_and_rest.is_empty() {
            if let Some((suffix, offset)) = pending.pop() {
                source = suffix;
                at = offset;
                continue;
            }
            require_dir(&current)?;
            return Ok(Target::Node(current));
        }
        let from = text.len() - part_and_rest.len();
        let len = part_and_rest.find('/').unwrap_or(part_and_rest.len());
        at = from + len;
        let part = &text[from..at];
        let has_suffix = !text[at..].trim_start_matches('/').is_empty();
        let last = !has_suffix && pending.is_empty();
        require_dir(&current)?;
        match part {
            "." => continue,
            ".." => {
                if current.ino() != root_ino
                    && let Some(parent) = current.parent()
                {
                    current = if parent.ino() == root_ino {
                        root.clone()
                    } else {
                        parent
                    };
                }
                continue;
            }
            _ => (),
        }
        let missing = || {
            Ok(Target::Entry {
                parent: current.clone(),
                name: source.name(from, at)?,
                trailing_slash,
            })
        };
        if last && !follow {
            return missing();
        }
        let node = match current.lookup(part) {
            Ok(node) => node,
            Err(Error::NotFound) if last => return missing(),
            Err(error) => return Err(error),
        };
        if node.kind() != NodeKind::Symlink {
            if last {
                if trailing_slash {
                    require_dir(&node)?;
                }
                return Ok(Target::Node(node));
            }
            current = node;
            continue;
        }
        if followed == MAX_SYMLINKS {
            return Err(Error::SymlinkLoop);
        }
        followed += 1;
        let target = node.read_link()?;
        if target.is_empty() {
            return Err(Error::NotFound);
        }
        if target.starts_with('/') {
            current = root.clone();
        }
        if last {
            trailing_slash |= target.ends_with('/');
        }
        if has_suffix {
            pending.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            pending.push((source, at));
        }
        source = Source::Link(node);
        at = 0;
    }
}

/// Recover a cwd from directory identities, never from the spelling used to
/// enter it. An unlinked directory is not a valid cwd pathname.
pub(crate) fn getcwd(root: &NodeRef, cwd: &NodeRef) -> Result<String> {
    require_dir(cwd)?;
    let mut reversed = Vec::new();
    let root_ino = root.ino();
    let mut current = cwd.clone();
    while current.ino() != root_ino {
        let parent = current.parent().ok_or(Error::NotFound)?;
        let name = parent.entry_name(&current)?;
        let add = name.len() + 1;
        if add >= PATH_MAX - reversed.len() {
            return Err(Error::NameTooLong);
        }
        reversed.try_reserve(add).map_err(|_| Error::OutOfMemory)?;
        reversed.extend(name.bytes().rev());
        reversed.push(b'/');
        current = parent;
    }
    if reversed.is_empty() {
        return copy_name("/");
    }
    reversed.reverse();
    String::from_utf8(reversed).map_err(|_| Error::InvalidPath)
}

fn require_dir(node: &NodeRef) -> Result<()> {
    if node.kind() != NodeKind::Directory {
        return Err(Error::NotDirectory);
    }
    Ok(())
}
