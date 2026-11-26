//! ELF64 loader for fixed-address, statically linked user executables.

use alloc::vec::Vec;

use crate::mm::{
    PAGE_SIZE,
    user::{
        SIGNAL_TRAMPOLINE, USER_BASE, USER_IMAGE_END, USER_INITIAL_STACK_BASE, USER_STACK_TOP,
        UserMemory, UserStack,
    },
};
use crate::paging::{MapFlags, PagingError};
use crate::vfs::fs::{self, Node, NodeKind};

pub(super) const STACK_START: usize = USER_STACK_TOP - PAGE_SIZE;

const EHDR_SIZE: usize = 64;
pub(super) const PHDR_SIZE: usize = 56;
const SHDR_SIZE: usize = 64;
// Bound metadata and parsing work independently of the VFS file size.
const MAX_PHDRS: usize = 64;

#[cfg(target_arch = "riscv64")]
const MACHINE: u16 = 243;
#[cfg(target_arch = "riscv64")]
const ENTRY_ALIGN: usize = 2; // The target supports compressed instructions.
#[cfg(target_arch = "loongarch64")]
const MACHINE: u16 = 258;
#[cfg(target_arch = "loongarch64")]
const ENTRY_ALIGN: usize = 4;

const PT_NULL: u32 = 0;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_NOTE: u32 = 4;
const PT_PHDR: u32 = 6;
const PT_TLS: u32 = 7;
const PT_GNU_EH_FRAME: u32 = 0x6474_e550;
const PT_GNU_STACK: u32 = 0x6474_e551;
const PT_GNU_RELRO: u32 = 0x6474_e552;
const PT_GNU_PROPERTY: u32 = 0x6474_e553;
#[cfg(target_arch = "riscv64")]
const PT_RISCV_ATTRIBUTES: u32 = 0x7000_0003;

const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    InvalidElf,
    Fs(fs::Error),
    Paging(PagingError),
}

pub(super) struct Image {
    pub(super) entry: usize,
    pub(super) phdr: usize,
    pub(super) phnum: usize,
    pub(super) memory: UserMemory,
    pub(super) user_stack: UserStack,
}

struct Segment {
    addr: usize,
    offset: usize,
    file_end: usize, // Virtual end of the initialized bytes.
    page_end: usize, // Exclusive rounded end of the memory image.
    flags: MapFlags,
}

impl Segment {
    fn page_start(&self) -> usize {
        self.addr & !(PAGE_SIZE - 1)
    }

    fn file_address(&self, offset: usize, size: usize) -> Option<usize> {
        if !self.flags.contains(MapFlags::READ) {
            return None;
        }
        let addr = self.addr.checked_add(offset.checked_sub(self.offset)?)?;
        (addr.checked_add(size)? <= self.file_end).then_some(addr)
    }
}

struct Region {
    offset: usize,
    addr: usize,
    filesz: usize,
    memsz: usize,
}

impl Region {
    fn parse(phdr: &[u8; PHDR_SIZE], file_size: usize) -> Result<Self, Error> {
        let region = Self {
            offset: usize_at(phdr, 8)?,
            addr: usize_at(phdr, 16)?,
            filesz: usize_at(phdr, 32)?,
            memsz: usize_at(phdr, 40)?,
        };
        if region.filesz > region.memsz {
            return Err(Error::InvalidElf);
        }
        span(region.offset, region.filesz, file_size)?;
        if region.memsz != 0 {
            if region.addr < USER_BASE {
                return Err(Error::InvalidElf);
            }
            span(region.addr, region.memsz, USER_IMAGE_END)?;
        }
        Ok(region)
    }
}

pub(super) fn load(node: &dyn Node) -> Result<Image, Error> {
    let metadata = node.metadata();
    if metadata.kind != NodeKind::File {
        return Err(Error::Fs(fs::Error::IsDirectory));
    }
    let file_size = metadata.size;
    span(0, EHDR_SIZE, file_size)?;
    let mut ehdr = [0; EHDR_SIZE];
    read_exact(node, 0, &mut ehdr)?;
    if &ehdr[..7] != b"\x7fELF\x02\x01\x01" // ELF64, little endian, EV_CURRENT
        || !matches!(ehdr[7], 0 | 3) // System V or GNU/Linux
        || ehdr[8] != 0
        || u16_at(&ehdr, 16) != 2 // ET_EXEC
        || u16_at(&ehdr, 18) != MACHINE
        || u32_at(&ehdr, 20) != 1 // EV_CURRENT
        || usize::from(u16_at(&ehdr, 52)) != EHDR_SIZE
    {
        return Err(Error::InvalidElf);
    }

    let entry = usize_at(&ehdr, 24)?;
    if entry % ENTRY_ALIGN != 0 {
        return Err(Error::InvalidElf);
    }
    let phoff = usize_at(&ehdr, 32)?;
    let phnum = usize::from(u16_at(&ehdr, 56));
    if phoff < EHDR_SIZE
        || phoff % align_of::<u64>() != 0
        || !(1..=MAX_PHDRS).contains(&phnum)
        || usize::from(u16_at(&ehdr, 54)) != PHDR_SIZE
    {
        return Err(Error::InvalidElf);
    }
    let phsize = phnum * PHDR_SIZE;
    span(phoff, phsize, file_size)?;
    validate_sections(&ehdr, file_size)?;

    // Validate and retain the mapping plan before allocating any user pages.
    // In particular, never re-read program headers from a writable node.
    // Exec runs on a one-page kernel stack; the bounded mapping plan must
    // not consume most of that stack.
    let mut segments: Vec<Segment> = Vec::new();
    segments
        .try_reserve_exact(phnum)
        .map_err(|_| Error::Paging(PagingError::OutOfMemory))?;
    let mut entry_found = false;
    let (mut declared_phdr, mut tls, mut relro) = (None, None, None);
    let mut stack_seen = false;
    let mut phdr = [0; PHDR_SIZE];
    for index in 0..phnum {
        read_exact(node, phoff + index * PHDR_SIZE, &mut phdr)?;
        match u32_at(&phdr, 0) {
            PT_LOAD => {
                let Some(segment) = parse_segment(&phdr, file_size)? else {
                    continue;
                };
                let page_start = segment.page_start();
                if segments.iter().any(|previous| {
                    previous.page_start() < segment.page_end && page_start < previous.page_end
                }) {
                    return Err(Error::InvalidElf);
                }
                if segment.flags.contains(MapFlags::EXEC)
                    && (segment.addr..segment.file_end).contains(&entry)
                {
                    entry_found = true;
                }
                segments.push(segment);
            }
            PT_NULL => (),
            PT_DYNAMIC | PT_INTERP => return Err(Error::InvalidElf),
            PT_NOTE | PT_GNU_EH_FRAME | PT_GNU_PROPERTY => validate_file_range(&phdr, file_size)?,
            PT_PHDR if declared_phdr.is_none() => {
                let region = Region::parse(&phdr, file_size)?;
                // LLD can reserve extra PHDR space for omitted empty segments.
                if region.offset != phoff || region.filesz < phsize || region.memsz != region.filesz
                {
                    return Err(Error::InvalidElf);
                }
                declared_phdr = Some(region);
            }
            PT_TLS if tls.is_none() => {
                let region = Region::parse(&phdr, file_size)?;
                let align = usize_at(&phdr, 48)?;
                if align > 1
                    && (!align.is_power_of_two()
                        || align > USER_IMAGE_END - USER_BASE
                        || region.addr % align != region.offset % align)
                {
                    return Err(Error::InvalidElf);
                }
                tls = Some(region);
            }
            PT_GNU_RELRO if relro.is_none() => relro = Some(Region::parse(&phdr, file_size)?),
            #[cfg(target_arch = "riscv64")]
            PT_RISCV_ATTRIBUTES => validate_file_range(&phdr, file_size)?,
            PT_GNU_STACK if !stack_seen && u32_at(&phdr, 4) & !(PF_R | PF_W) == 0 => {
                stack_seen = true;
            }
            // Executable stacks, duplicates and unknown extensions are unsupported.
            _ => return Err(Error::InvalidElf),
        }
    }
    if !entry_found {
        return Err(Error::InvalidElf);
    }
    // Static libc walks these headers in place. Derive the address from the
    // actual readable PT_LOAD mapping, not an untrusted PT_PHDR address.
    let mapped_phsize = declared_phdr
        .as_ref()
        .map_or(phsize, |region| region.filesz);
    let phdr = segments
        .iter()
        .find_map(|segment| segment.file_address(phoff, mapped_phsize))
        .ok_or(Error::InvalidElf)?;
    if declared_phdr.is_some_and(|region| region.addr != phdr) {
        return Err(Error::InvalidElf);
    }
    if let Some(tls) = tls {
        // libc allocates each TLS instance. Only the initialized template must
        // be in a PT_LOAD; the zero-fill TLS tail is not process image memory.
        if tls.filesz != 0
            && !segments
                .iter()
                .any(|segment| segment.file_address(tls.offset, tls.filesz) == Some(tls.addr))
        {
            return Err(Error::InvalidElf);
        }
    }
    if let Some(relro) = relro {
        // Like the Linux kernel, leave RELRO sealing to user startup.
        if relro.memsz != 0
            && !segments.iter().any(|segment| {
                segment.flags.contains(MapFlags::READ)
                    && segment.page_start() <= relro.addr
                    && relro.addr + relro.memsz <= segment.page_end
            })
        {
            return Err(Error::InvalidElf);
        }
    }

    // Page disjointness and the fixed aperture cap total allocations, including
    // the stack. UserMemory reclaims all pages if mapping or I/O fails.
    let mut memory = UserMemory::new().map_err(Error::Paging)?;
    for segment in &segments {
        for va in (segment.page_start()..segment.page_end).step_by(PAGE_SIZE) {
            let page = memory.map_page(va, segment.flags).map_err(Error::Paging)?;
            let start = va.max(segment.addr);
            let end = (va + PAGE_SIZE).min(segment.file_end);
            if start < end {
                let offset = segment.offset + (start - segment.addr);
                read_exact(node, offset, &mut page[start - va..end - va])?;
            }
        }
    }
    memory.finish_image();
    let trampoline = super::signal::TRAMPOLINE;
    memory
        .map_page(SIGNAL_TRAMPOLINE, MapFlags::READ | MapFlags::EXEC)
        .map_err(Error::Paging)?[..trampoline.len()]
        .copy_from_slice(trampoline);
    for va in (USER_INITIAL_STACK_BASE..STACK_START).step_by(PAGE_SIZE) {
        memory
            .map_page(va, MapFlags::READ | MapFlags::WRITE)
            .map_err(Error::Paging)?;
    }
    let user_stack = UserStack::new(STACK_START).map_err(Error::Paging)?;
    // Image drops the root before the stack; the scheduler preserves that
    // ordering when committing the pair or tears down the mapping first.
    unsafe { user_stack.map(&mut memory) }.map_err(Error::Paging)?;
    Ok(Image {
        entry,
        phdr,
        phnum,
        memory,
        user_stack,
    })
}

fn parse_segment(phdr: &[u8; PHDR_SIZE], file_size: usize) -> Result<Option<Segment>, Error> {
    let elf_flags = u32_at(phdr, 4);
    if elf_flags == 0
        || elf_flags & !(PF_R | PF_W | PF_X) != 0
        || elf_flags & PF_W != 0 && (elf_flags & PF_R == 0 || elf_flags & PF_X != 0)
    {
        // Write-only mappings cannot be represented on Sv48, and the loader
        // never grants writable and executable permissions to the same page.
        return Err(Error::InvalidElf);
    }
    let mut flags = MapFlags(0);
    if elf_flags & PF_R != 0 {
        flags = flags | MapFlags::READ;
    }
    if elf_flags & PF_W != 0 {
        flags = flags | MapFlags::WRITE;
    }
    if elf_flags & PF_X != 0 {
        flags = flags | MapFlags::EXEC;
    }

    let offset = usize_at(phdr, 8)?;
    let addr = usize_at(phdr, 16)?;
    let filesz = usize_at(phdr, 32)?;
    let memsz = usize_at(phdr, 40)?;
    let align = usize_at(phdr, 48)?;
    if filesz > memsz
        || offset % PAGE_SIZE != addr % PAGE_SIZE
        || align > 1 && (!align.is_power_of_two() || offset % align != addr % align)
    {
        return Err(Error::InvalidElf);
    }
    span(offset, filesz, file_size)?;
    if memsz == 0 {
        return Ok(None);
    }
    if addr < USER_BASE {
        return Err(Error::InvalidElf);
    }
    let mem_end = span(addr, memsz, USER_IMAGE_END)?;
    // mem_end is bounded by the small, page-aligned USER_IMAGE_END, and the
    // file-backed range cannot extend beyond mem_end.
    Ok(Some(Segment {
        addr,
        offset,
        file_end: addr + filesz,
        page_end: (mem_end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1),
        flags,
    }))
}

fn validate_file_range(phdr: &[u8; PHDR_SIZE], file_size: usize) -> Result<(), Error> {
    span(usize_at(phdr, 8)?, usize_at(phdr, 32)?, file_size)?;
    Ok(())
}

fn validate_sections(ehdr: &[u8; EHDR_SIZE], file_size: usize) -> Result<(), Error> {
    // Sections do not participate in loading, but a declared table must fit in
    // the file. Extended numbering isn't part of this executable format.
    let shoff = usize_at(ehdr, 40)?;
    let shnum = usize::from(u16_at(ehdr, 60));
    let shstrndx = usize::from(u16_at(ehdr, 62));
    if shoff == 0 {
        if shnum != 0 || shstrndx != 0 {
            return Err(Error::InvalidElf);
        }
    } else {
        if shoff < EHDR_SIZE
            || shnum == 0
            || shnum >= 0xff00
            || shstrndx >= shnum
            || usize::from(u16_at(ehdr, 58)) != SHDR_SIZE
        {
            return Err(Error::InvalidElf);
        }
        span(shoff, shnum * SHDR_SIZE, file_size)?;
    }
    Ok(())
}

fn span(start: usize, len: usize, limit: usize) -> Result<usize, Error> {
    start
        .checked_add(len)
        .filter(|&end| end <= limit)
        .ok_or(Error::InvalidElf)
}

fn read_exact(node: &dyn Node, mut offset: usize, mut buf: &mut [u8]) -> Result<(), Error> {
    while !buf.is_empty() {
        let read = node.read_at(offset, buf).map_err(Error::Fs)?;
        if read == 0 || read > buf.len() {
            return Err(Error::InvalidElf);
        }
        offset = offset.checked_add(read).ok_or(Error::InvalidElf)?;
        buf = &mut buf[read..];
    }
    Ok(())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn usize_at(bytes: &[u8], offset: usize) -> Result<usize, Error> {
    let value = u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
    usize::try_from(value).map_err(|_| Error::InvalidElf)
}
