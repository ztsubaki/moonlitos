//! Import policy checks: owned contents, path/type boundaries and corrupt input.
//! Header field decoding and individual library errors belong to hadris-cpio.

use super::{InitramfsError, unpack};
use crate::vfs::{
    fs::{Error as FsError, FileSystem, NodeKind, ramfs::RamFs},
    path,
};
use alloc::{vec, vec::Vec};
use hadris_cpio::sync::{CpioMagic, HEADER_SIZE, RawNewcHeader};

fn append_record(
    archive: &mut Vec<u8>,
    name: &[u8],
    mode: u32,
    data: &[u8],
    magic: CpioMagic,
    links: u32,
    checksum: u32,
) -> usize {
    let raw = RawNewcHeader::build(
        magic,
        0,
        mode,
        0,
        0,
        links,
        0,
        data.len() as u32,
        0,
        0,
        0,
        0,
        (name.len() + 1) as u32,
        checksum,
    );
    let mut header = [0; HEADER_SIZE];
    raw.write(&mut header.as_mut_slice()).unwrap();
    archive.extend_from_slice(&header);
    archive.extend_from_slice(name);
    archive.push(0);
    while archive.len() % 4 != 0 {
        archive.push(0);
    }
    let data_offset = archive.len();
    archive.extend_from_slice(data);
    while archive.len() % 4 != 0 {
        archive.push(0);
    }
    data_offset
}

fn append_entry(archive: &mut Vec<u8>, name: &[u8], mode: u32, data: &[u8]) -> usize {
    append_record(archive, name, mode, data, CpioMagic::Newc, 1, 0)
}

fn finish(archive: &mut Vec<u8>) {
    append_entry(archive, b"TRAILER!!!", 0, &[]);
}

fn archive_with(name: &[u8], mode: u32, data: &[u8]) -> Vec<u8> {
    let mut archive = Vec::new();
    append_entry(&mut archive, name, mode, data);
    finish(&mut archive);
    archive
}

fn expect_file(filesystem: &RamFs, path: &[&str], expected: &[u8]) {
    let mut node = filesystem.root();
    for name in path {
        node = node.lookup(name).unwrap();
    }
    let mut buffer = vec![0; expected.len() + 4];
    assert_eq!(node.read_at(0, &mut buffer).unwrap(), expected.len());
    assert_eq!(&buffer[..expected.len()], expected);
}

/// Kernel-callable behavior checks; the integration runner owns invocation.
pub(crate) fn run_tests() {
    // Automatic parents, ./ paths, directory merging and duplicate truncation.
    let filesystem = {
        let mut archive = Vec::new();
        append_entry(
            &mut archive,
            b"./etc/config",
            0o100644,
            b"old content longer",
        );
        append_entry(&mut archive, b"etc", 0o040755, &[]);
        append_entry(&mut archive, b"./", 0o040755, &[]);
        append_entry(&mut archive, b"etc/config", 0o100644, b"new");
        append_entry(&mut archive, b"empty", 0o100644, &[]);
        append_entry(&mut archive, b"bytes", 0o100644, b"\0\xff\x80");
        finish(&mut archive);
        archive.extend_from_slice(&[0; 17]);
        let filesystem = unpack(&archive).unwrap();
        archive.fill(0xff);
        filesystem
    }; // Source is overwritten and freed; only independently owned files remain.
    expect_file(&filesystem, &["etc", "config"], b"new");
    expect_file(&filesystem, &["empty"], &[]);
    expect_file(&filesystem, &["bytes"], b"\0\xff\x80");
    let file = filesystem
        .root()
        .lookup("etc")
        .unwrap()
        .lookup("config")
        .unwrap();
    assert_eq!(file.metadata().mtime, Some(0));
    file.write_at(3, b"!").unwrap();
    assert_eq!(file.metadata().mtime, None);
    expect_file(&filesystem, &["etc", "config"], b"new!");

    let valid = archive_with(b"file", 0o100644, b"payload");
    // Keep the two import boundaries we own: an incomplete payload and an
    // incomplete trailer. Header decoding is delegated to the CPIO library.
    let mut truncated = Vec::new();
    let payload_start = append_entry(&mut truncated, b"file", 0o100644, b"payload");
    let trailer_start = truncated.len();
    finish(&mut truncated);
    for end in [payload_start + 3, trailer_start + HEADER_SIZE - 1] {
        assert!(unpack(&truncated[..end]).is_err());
    }
    let mut invalid = valid.clone();
    invalid[0] = b'X';
    assert!(unpack(&invalid).is_err());
    let mut invalid = valid.clone();
    invalid[54..62].copy_from_slice(b"ffffffff");
    assert!(unpack(&invalid).is_err());
    let mut invalid = valid.clone();
    invalid.push(1);
    assert!(matches!(
        unpack(&invalid),
        Err(InitramfsError::TrailingData)
    ));

    for path in [b"/escape".as_slice(), b"a/../../escape", b"file/", b"."] {
        assert!(matches!(
            unpack(&archive_with(path, 0o100644, b"bad")),
            Err(InitramfsError::Filesystem(FsError::InvalidPath))
        ));
    }
    assert!(matches!(
        unpack(&archive_with(b"\xff", 0o100644, &[])),
        Err(InitramfsError::InvalidName)
    ));
    assert!(matches!(
        unpack(&archive_with(b"dir", 0o040755, b"bad")),
        Err(InitramfsError::InvalidDirectoryData)
    ));
    let mut missing_trailer = Vec::new();
    append_entry(&mut missing_trailer, b"file", 0o100644, b"ok");
    assert!(unpack(&missing_trailer).is_err());
    assert!(unpack(&[]).is_err());

    for target in [b"".as_slice(), b"bad\0path", b"\xff"] {
        assert!(matches!(
            unpack(&archive_with(b"link", 0o120777, target)),
            Err(InitramfsError::InvalidSymlinkTarget)
        ));
    }
    let mut links = Vec::new();
    append_entry(&mut links, b"dir/link", 0o120777, b"/bin/tool");
    append_entry(&mut links, b"bin/tool", 0o100751, b"binary");
    links[22..30].copy_from_slice(b"0000007b");
    links[30..38].copy_from_slice(b"000001c8");
    links[46..54].copy_from_slice(b"6553f107");
    finish(&mut links);
    let filesystem = unpack(&links).unwrap();
    links.fill(0xff);
    let root = filesystem.root();
    let link = root.lookup("dir").unwrap().lookup("link").unwrap();
    assert_eq!(link.read_link(), Ok("/bin/tool"));
    let metadata = link.metadata();
    assert_eq!(metadata.kind, NodeKind::Symlink);
    assert_eq!(metadata.mode, 0o120777);
    assert_eq!(metadata.size, 9);
    assert_eq!(
        (metadata.uid, metadata.gid, metadata.mtime),
        (123, 456, Some(1_700_000_007))
    );
    let file = path::resolve_follow(&root, &root, "/dir/link")
        .unwrap()
        .lookup()
        .unwrap();
    assert_eq!(file.metadata().mode, 0o100751);
    assert_eq!(file.metadata().size, 6);

    let mut collision = Vec::new();
    append_entry(&mut collision, b"link", 0o120777, b"/elsewhere");
    append_entry(&mut collision, b"link/file", 0o100644, b"bad");
    finish(&mut collision);
    assert!(matches!(
        unpack(&collision),
        Err(InitramfsError::Filesystem(FsError::NotDirectory))
    ));
    let mut hardlink = Vec::new();
    append_record(
        &mut hardlink,
        b"link",
        0o100644,
        b"data",
        CpioMagic::Newc,
        2,
        0,
    );
    finish(&mut hardlink);
    assert!(matches!(
        unpack(&hardlink),
        Err(InitramfsError::Unsupported { .. })
    ));
    let mut collision = Vec::new();
    append_entry(&mut collision, b"file", 0o100644, b"ok");
    append_entry(&mut collision, b"file/child", 0o100644, b"bad");
    finish(&mut collision);
    assert!(matches!(
        unpack(&collision),
        Err(InitramfsError::Filesystem(FsError::NotDirectory))
    ));
    let mut collision = Vec::new();
    append_entry(&mut collision, b"dir", 0o040755, &[]);
    append_entry(&mut collision, b"dir", 0o100644, b"bad");
    finish(&mut collision);
    assert!(matches!(
        unpack(&collision),
        Err(InitramfsError::Filesystem(FsError::IsDirectory))
    ));

    // Exercise CRC through the importer without depending on library error fields.
    let mut crc = Vec::new();
    let payload = b"crc payload\0\xff";
    let checksum = payload
        .iter()
        .fold(0u32, |sum, byte| sum.wrapping_add(u32::from(*byte)));
    let data_offset = append_record(
        &mut crc,
        b"crc",
        0o100644,
        payload,
        CpioMagic::NewcCrc,
        1,
        checksum,
    );
    append_record(&mut crc, b"TRAILER!!!", 0, &[], CpioMagic::NewcCrc, 1, 0);
    let filesystem = unpack(&crc).unwrap();
    expect_file(&filesystem, &["crc"], payload);
    crc[data_offset] ^= 1;
    assert!(unpack(&crc).is_err());
}
