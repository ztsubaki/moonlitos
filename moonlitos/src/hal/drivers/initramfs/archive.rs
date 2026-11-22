//! One-shot newc/newc+CRC import into an owned RamFs. The CPIO library decodes
//! headers, names, alignment and checksums; this module enforces import policy.
//! Failed imports discard their partial tree. File data goes directly into its
//! final allocation, so successful imports retain no source memory or handles.
//! Names (including NUL) are limited to 4096 bytes; paths may not escape the root.

use alloc::vec::Vec;
use hadris_cpio::{FileType, sync::CpioArchiveReader};
use hadris_io::Cursor;

use crate::vfs::fs::{Error as FsError, ramfs::RamFs};

mod tests;

pub(crate) use tests::run_tests;

#[derive(Debug)]
pub enum InitramfsError {
    Archive(hadris_cpio::Error),
    InvalidName,
    InvalidDirectoryData,
    Unsupported { mode: u32, links: u32 },
    TrailingData,
    Filesystem(FsError),
}

impl core::fmt::Display for InitramfsError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Archive(error) => write!(formatter, "invalid CPIO archive: {error:?}"),
            Self::InvalidName => formatter.write_str("invalid entry name"),
            Self::InvalidDirectoryData => formatter.write_str("directory entry contains data"),
            Self::Unsupported { mode, links } => {
                write!(
                    formatter,
                    "unsupported entry (mode {mode:#o}, links {links})"
                )
            }
            Self::TrailingData => formatter.write_str("nonzero data after CPIO trailer"),
            Self::Filesystem(error) => write!(formatter, "filesystem error: {error:?}"),
        }
    }
}

impl From<hadris_cpio::Error> for InitramfsError {
    fn from(error: hadris_cpio::Error) -> Self {
        Self::Archive(error)
    }
}

impl From<FsError> for InitramfsError {
    fn from(error: FsError) -> Self {
        Self::Filesystem(error)
    }
}

/// Consume the archive once, retaining neither its memory nor a source handle.
/// Directories merge, missing parents are created, and duplicate files replace
/// their complete contents. Links and special nodes are unsupported.
pub fn unpack(image: &[u8]) -> Result<RamFs, InitramfsError> {
    let filesystem = RamFs::new();
    let mut reader = CpioArchiveReader::new(Cursor::new(image));
    let mut name_buffer = [0; 4096];
    loop {
        let before = reader.offset();
        let Some(entry) = reader.next_entry_with_buf(&mut name_buffer)? else {
            // The library also accepts EOF at an entry boundary. Boot archives
            // require an explicit trailer; only that case advances the offset.
            if reader.offset() == before {
                return Err(hadris_cpio::Error::MissingTrailer.into());
            }
            if image[reader.offset() as usize..]
                .iter()
                .any(|byte| *byte != 0)
            {
                return Err(InitramfsError::TrailingData);
            }
            return Ok(filesystem);
        };
        let name = entry.name_str().map_err(|_| InitramfsError::InvalidName)?;
        let header = entry.header();
        match entry.file_type() {
            FileType::Directory => {
                if entry.file_size() != 0 {
                    return Err(InitramfsError::InvalidDirectoryData);
                }
                // Also verify CRC on an empty directory and consume its padding.
                reader.read_entry_data(&entry, &mut [])?;
                filesystem.mkdir_all(name)?;
            }
            FileType::Regular if !header.is_hard_link() => {
                let size = entry.file_size() as usize;
                // Header sizes are untrusted. Bound allocation by actual input,
                // then let the library validate payload, CRC and all padding.
                if size > image.len().saturating_sub(reader.offset() as usize) {
                    return Err(hadris_cpio::Error::Io(hadris_io::Error::from_kind(
                        hadris_io::ErrorKind::UnexpectedEof,
                    ))
                    .into());
                }
                let mut contents = Vec::new();
                contents
                    .try_reserve_exact(size)
                    .map_err(|_| FsError::OutOfMemory)?;
                contents.resize(size, 0);
                reader.read_entry_data(&entry, &mut contents)?;
                filesystem.insert_file(name, contents)?;
            }
            _ => {
                return Err(InitramfsError::Unsupported {
                    mode: header.mode,
                    links: header.nlink,
                });
            }
        }
    }
}
