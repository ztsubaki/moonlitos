//! Boot-time checks of file I/O, node lifetime and directory boundaries.
//! Private filesystems leave the system registry untouched.

use super::{
    file::{File, SeekFrom},
    fs::{Error, FileSystem, NodeKind, ramfs::RamFs},
};

pub(crate) fn run() {
    test_files();
    test_directories();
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
    root.unlink("data").unwrap();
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
    assert_eq!(root.unlink("a"), Err(Error::DirectoryNotEmpty));
    let entries = directory.read_dir().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "file");
    assert_eq!(entries[0].kind, NodeKind::File);
    directory.unlink("file").unwrap();
    root.unlink("a").unwrap();
    assert_eq!(root.lookup("a").err(), Some(Error::NotFound));
    for name in ["", ".", "..", "a/b", "bad\0name"] {
        assert_eq!(
            root.create(name, NodeKind::File).err(),
            Some(Error::InvalidName)
        );
    }
    assert_eq!(root.write_at(0, b""), Err(Error::IsDirectory));
}
