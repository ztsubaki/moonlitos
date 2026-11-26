//! Boot-time checks of file I/O, node lifetime and directory boundaries.
//! Private filesystems leave the system registry untouched.

use super::path::{self, Target};
use super::{
    file::{File, SeekFrom},
    fs::{Error, FileSystem, NodeKind, ramfs::RamFs},
};

pub(crate) fn run() {
    test_files();
    test_directories();
    test_symlinks();
    log::info!("VFS suite PASS");
}

fn test_files() {
    let root = RamFs::new().root();
    let mut file = File::new(root.create("data", NodeKind::File).unwrap()).unwrap();
    assert_eq!(file.write(b"hello"), Ok(5));
    let mut other = File::new(root.lookup("data").unwrap()).unwrap();
    let mut buffer = [0xa5; 8];
    assert_eq!(other.read(&mut buffer[..2]), Ok(2));
    assert_eq!(&buffer[..2], b"he");
    assert_eq!(file.offset(), 5);
    assert_eq!(other.offset(), 2);
    assert_eq!(other.read(&mut buffer), Ok(3));
    assert_eq!(&buffer[..3], b"llo");
    assert_eq!(buffer[3], 0xa5);
    assert_eq!(other.read(&mut buffer), Ok(0));

    assert_eq!(file.seek(SeekFrom::End(-2)), Ok(3));
    assert_eq!(file.write(b"!"), Ok(1));
    assert_eq!(file.seek(SeekFrom::Current(-10)), Err(Error::InvalidOffset));
    assert_eq!(file.offset(), 4);
    file.seek(SeekFrom::Start(7)).unwrap();
    assert_eq!(file.write(b"X"), Ok(1));
    other.seek(SeekFrom::Start(0)).unwrap();
    assert_eq!(other.read(&mut buffer), Ok(8));
    assert_eq!(&buffer, b"hel!o\0\0X");

    file.truncate(2).unwrap();
    assert_eq!(file.offset(), 8);
    assert_eq!(other.metadata().size, 2);
    assert_eq!(other.read(&mut buffer), Ok(0));
    file.truncate(8).unwrap();
    other.seek(SeekFrom::Start(0)).unwrap();
    assert_eq!(other.read(&mut buffer), Ok(8));
    assert_eq!(&buffer, b"he\0\0\0\0\0\0");

    file.seek(SeekFrom::Start(usize::MAX)).unwrap();
    assert_eq!(file.seek(SeekFrom::Current(1)), Err(Error::InvalidOffset));
    assert_eq!(file.write(b""), Ok(0));
    assert_eq!(file.read(&mut buffer), Ok(0));
    assert_eq!(file.write(b"x"), Err(Error::FileTooLarge));
    assert_eq!(
        file.truncate(isize::MAX as usize + 1),
        Err(Error::FileTooLarge)
    );
    assert_eq!(file.metadata().size, 8);
    assert_eq!(file.offset(), usize::MAX);

    // Unlink and name reuse must not invalidate or alias an already open file.
    root.unlink("data", NodeKind::File).unwrap();
    assert_eq!(root.lookup("data").err(), Some(Error::NotFound));
    let mut replacement = File::new(root.create("data", NodeKind::File).unwrap()).unwrap();
    replacement.write(b"new").unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    assert_eq!(file.read(&mut buffer), Ok(8));
    assert_eq!(&buffer, b"he\0\0\0\0\0\0");
    file.write(b"old").unwrap();
    replacement.seek(SeekFrom::Start(0)).unwrap();
    assert_eq!(replacement.read(&mut buffer), Ok(3));
    assert_eq!(&buffer[..3], b"new");
}

fn test_directories() {
    let root = RamFs::new().root();
    let directory = root.create("a", NodeKind::Directory).unwrap();
    let file = directory.create("file", NodeKind::File).unwrap();
    assert_eq!(file.lookup("child").err(), Some(Error::NotDirectory));
    assert_eq!(File::new(directory.clone()).err(), Some(Error::IsDirectory));
    assert_eq!(
        directory.create("file", NodeKind::Directory).err(),
        Some(Error::AlreadyExists)
    );
    assert_eq!(
        root.unlink("a", NodeKind::Directory),
        Err(Error::DirectoryNotEmpty)
    );
    let entries = directory.read_dir().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "file");
    assert_eq!(entries[0].kind, NodeKind::File);
    directory.unlink("file", NodeKind::File).unwrap();
    root.unlink("a", NodeKind::Directory).unwrap();
    assert_eq!(root.lookup("a").err(), Some(Error::NotFound));
    for name in ["", ".", "..", "a/b", "bad\0name"] {
        assert_eq!(
            root.create(name, NodeKind::File).err(),
            Some(Error::InvalidName)
        );
    }
    assert_eq!(root.write_at(0, b""), Err(Error::IsDirectory));
}

fn test_symlinks() {
    let root = RamFs::new().root();
    let parent = root.create("tree", NodeKind::Directory).unwrap();
    let dir = parent.create("葉", NodeKind::Directory).unwrap();
    let file = dir.create_with_mode("file", NodeKind::File, 0o750).unwrap();
    let rel = parent.symlink("relative", "葉").unwrap();
    let abs = root.symlink("absolute", "/tree/relative").unwrap();
    root.symlink("nested", "absolute/../relative").unwrap();
    let follow =
        |path: &str| path::resolve_follow(&root, &root, path).and_then(|entry| entry.lookup());
    assert_eq!(follow("nested/file").unwrap().ino(), file.ino());
    assert_eq!(follow("absolute/").unwrap().ino(), dir.ino());
    assert_eq!(follow("/../absolute").unwrap().ino(), dir.ino());
    assert_eq!(follow("absolute/file/").err(), Some(Error::NotDirectory));
    assert_eq!(follow("absolute/file/..").err(), Some(Error::NotDirectory));
    assert_eq!(
        path::getcwd(&root, &follow("absolute").unwrap()).unwrap(),
        "/tree/葉"
    );
    assert_eq!(path::getcwd(&root, &root).unwrap(), "/");
    assert_eq!(file.metadata().mode, 0o100750);
    assert_eq!(rel.metadata().size, "葉".len());
    assert_eq!(rel.metadata().mode, 0o120777);
    assert_eq!(
        path::resolve(&root, &root, "absolute")
            .unwrap()
            .lookup()
            .unwrap()
            .ino(),
        abs.ino()
    );

    root.symlink("dangling", "tree/missing").unwrap();
    let Target::Entry {
        parent: resolved,
        name,
        trailing_slash: false,
    } = path::resolve_follow(&root, &root, "dangling").unwrap()
    else {
        panic!("expected missing final entry")
    };
    assert_eq!(resolved.ino(), parent.ino());
    assert_eq!(name, "missing");
    assert_eq!(follow("dangling").err(), Some(Error::NotFound));
    root.symlink("cycle", "/cycle").unwrap();
    assert_eq!(follow("cycle/x").err(), Some(Error::SymlinkLoop));
    root.symlink("stay", ".").unwrap();
    assert_eq!(follow(&"stay/".repeat(40)).unwrap().ino(), root.ino());
    assert_eq!(follow(&"stay/".repeat(41)).err(), Some(Error::SymlinkLoop));

    let Target::Entry {
        parent: unlink_parent,
        name,
        ..
    } = path::resolve(&root, &root, "tree/relative").unwrap()
    else {
        panic!("expected raw link name")
    };
    assert_eq!(
        unlink_parent.unlink(&name, NodeKind::Directory),
        Err(Error::NotDirectory)
    );
    unlink_parent.unlink(&name, NodeKind::File).unwrap();
    assert_eq!(rel.metadata().nlink, 0);
    assert_eq!(rel.read_link(), Ok("葉"));
    assert_eq!(dir.lookup("file").unwrap().ino(), file.ino());
    dir.unlink("file", NodeKind::File).unwrap();
    parent.unlink("葉", NodeKind::Directory).unwrap();
    assert_eq!(dir.metadata().nlink, 0);
    assert_eq!(
        dir.create("orphan", NodeKind::File).err(),
        Some(Error::NotFound)
    );
    let replacement = parent.create("葉", NodeKind::Directory).unwrap();
    assert_ne!(replacement.ino(), dir.ino());
    assert_eq!(path::getcwd(&root, &dir), Err(Error::NotFound));
}
