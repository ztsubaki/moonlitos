//! Stage a new image without changing the calling process until commit.

use alloc::{sync::Arc, vec::Vec};

use crate::{
    mm::{
        PAGE_SIZE,
        user::{UserMemory, UserStack},
    },
    paging::PagingError,
    vfs::fs::{self, Node},
};

use super::{elf, fd, fsabi};

const E2BIG: isize = 7;
const ENOEXEC: isize = 8;
const ENOMEM: isize = 12;
const EACCES: isize = 13;
const EFAULT: isize = 14;
const WORD: usize = size_of::<usize>();

pub(super) struct Image {
    pub(super) entry: usize,
    pub(super) stack: usize,
    pub(super) memory: UserMemory,
    pub(super) user_stack: UserStack,
    pub(super) cmdline: Arc<Vec<u8>>,
    name: [u8; 16],
}

impl Image {
    pub(super) fn name(&self) -> &str {
        let end = self
            .name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..end]).expect("executable basename is UTF-8")
    }
}

struct Arguments<'a> {
    memory: &'a UserMemory,
    argv: usize,
    envp: usize,
}

pub(super) fn boot_image(node: &dyn Node) -> Result<Image, elf::Error> {
    let image = elf::load(node)?;
    start(image, "/init", None).map_err(|error| {
        if error == ENOMEM {
            elf::Error::Paging(PagingError::OutOfMemory)
        } else {
            unreachable!("fixed /init arguments fit the stack")
        }
    })
}

pub(super) fn load(
    files: &fd::FdTable,
    memory: &UserMemory,
    path: usize,
    argv: usize,
    envp: usize,
) -> Result<Image, isize> {
    let path = fd::user_path(memory, path)?;
    let node = files.exec_node(&path)?;
    let image = elf::load(node.as_ref()).map_err(|error| match error {
        elf::Error::InvalidElf => ENOEXEC,
        elf::Error::Fs(fs::Error::IsDirectory) => EACCES,
        elf::Error::Fs(error) => fsabi::errno(error),
        elf::Error::Paging(PagingError::OutOfMemory) => ENOMEM,
        elf::Error::Paging(_) => ENOEXEC,
    })?;
    start(image, &path, Some(Arguments { memory, argv, envp }))
}

fn start(mut image: elf::Image, path: &str, args: Option<Arguments<'_>>) -> Result<Image, isize> {
    let page = image
        .memory
        .writable_chunk(elf::STACK_START)
        .expect("ELF loader mapped an initial stack");
    let mut stack = Stack {
        page,
        table: WORD, // argc, initially zero.
        strings: PAGE_SIZE,
    };
    let execfn = stack.cstring(path.as_bytes())?;
    let before_argv = stack.strings;
    let argc = if let Some(args) = &args {
        let count = stack.vector(args.memory, args.argv)?;
        if count == 0 {
            // Linux supplies an empty argv[0] for execve with no arguments.
            let empty = stack.cstring(b"")?;
            stack.word(empty)?;
            1
        } else {
            count
        }
    } else {
        stack.word(execfn)?;
        1
    };
    // argv strings grow down while the pointer vector grows up. Preserve the
    // original argument order for procfs instead of exposing the vector, the
    // auxiliary values or adjacent environment bytes.
    let argv_bytes = if args.is_some() {
        before_argv - stack.strings
    } else {
        path.len() + 1
    };
    let mut cmdline = Vec::new();
    cmdline.try_reserve_exact(argv_bytes).map_err(|_| ENOMEM)?;
    for i in 0..argc {
        let word = (i + 1) * WORD;
        let addr = usize::from_ne_bytes(stack.page[word..word + WORD].try_into().unwrap());
        let start = addr - elf::STACK_START;
        let bytes = &stack.page[start..];
        let end = bytes.iter().position(|&b| b == 0).expect("staged C string");
        cmdline.extend_from_slice(&bytes[..=end]);
    }
    stack.word(0)?;
    if let Some(args) = args {
        stack.vector(args.memory, args.envp)?;
    }
    stack.word(0)?;
    stack.page[..WORD].copy_from_slice(&argc.to_ne_bytes());
    for (tag, value) in [
        (3, image.phdr),     // AT_PHDR
        (4, elf::PHDR_SIZE), // AT_PHENT
        (5, image.phnum),    // AT_PHNUM
        (6, PAGE_SIZE),      // AT_PAGESZ
        (7, 0),              // AT_BASE: no interpreter
        (9, image.entry),    // AT_ENTRY
        (31, execfn),        // AT_EXECFN
        (0, 0),              // AT_NULL
    ] {
        stack.word(tag)?;
        stack.word(value)?;
    }
    let sp = (stack.strings - stack.table) & !15;
    stack.page.copy_within(..stack.table, sp);
    let basename = path.rsplit('/').next().unwrap_or(path);
    let mut name = [0; 16];
    let mut end = basename.len().min(name.len() - 1);
    while !basename.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].copy_from_slice(&basename.as_bytes()[..end]);
    Ok(Image {
        entry: image.entry,
        stack: elf::STACK_START + sp,
        memory: image.memory,
        user_stack: image.user_stack,
        cmdline: Arc::new(cmdline),
        name,
    })
}

/// Build the pointer table upward and copy the strings downward in the new
/// stack page. This bounds work and memory even for an unterminated vector.
struct Stack<'a> {
    page: &'a mut [u8],
    table: usize,
    strings: usize,
}

impl Stack<'_> {
    fn word(&mut self, word: usize) -> Result<(), isize> {
        let end = self.table + WORD;
        if end > self.strings {
            return Err(E2BIG);
        }
        self.page[self.table..end].copy_from_slice(&word.to_ne_bytes());
        self.table = end;
        Ok(())
    }

    fn cstring(&mut self, bytes: &[u8]) -> Result<usize, isize> {
        let len = bytes.len() + 1;
        if len > self.strings - self.table {
            return Err(E2BIG);
        }
        self.strings -= len;
        self.page[self.strings..self.strings + bytes.len()].copy_from_slice(bytes);
        self.page[self.strings + bytes.len()] = 0;
        Ok(elf::STACK_START + self.strings)
    }

    fn vector(&mut self, memory: &UserMemory, mut addr: usize) -> Result<usize, isize> {
        let mut count = 0;
        if addr != 0 {
            loop {
                let pointer = user_word(memory, addr)?;
                if pointer == 0 {
                    break;
                }
                let string = self.string(memory, pointer)?;
                self.word(elf::STACK_START + string)?;
                count += 1;
                addr = addr.checked_add(WORD).ok_or(EFAULT)?;
            }
        }
        Ok(count)
    }

    fn string(&mut self, memory: &UserMemory, addr: usize) -> Result<usize, isize> {
        let limit = self.strings - self.table;
        let first = memory.readable_chunk(addr).ok_or(EFAULT)?;
        let first = &first[..first.len().min(limit)];
        if let Some(end) = first.iter().position(|&byte| byte == 0) {
            let end = end + 1;
            self.strings -= end;
            self.page[self.strings..self.strings + end].copy_from_slice(&first[..end]);
            return Ok(self.strings);
        }
        if first.len() == limit {
            return Err(E2BIG);
        }
        // At most one stack page's worth of bytes, so at most two source pages.
        let next = addr.checked_add(first.len()).ok_or(EFAULT)?;
        let second = memory.readable_chunk(next).ok_or(EFAULT)?;
        let second = &second[..limit - first.len()];
        let end = second.iter().position(|&byte| byte == 0).ok_or(E2BIG)? + 1;
        let top = self.strings;
        self.strings -= first.len() + end;
        self.page[self.strings..top - end].copy_from_slice(first);
        self.page[top - end..top].copy_from_slice(&second[..end]);
        Ok(self.strings)
    }
}

fn user_word(memory: &UserMemory, addr: usize) -> Result<usize, isize> {
    let first = memory.readable_chunk(addr).ok_or(EFAULT)?;
    if let Some(word) = first.first_chunk::<WORD>() {
        return Ok(usize::from_ne_bytes(*word));
    }
    let next = addr.checked_add(first.len()).ok_or(EFAULT)?;
    let second = memory.readable_chunk(next).ok_or(EFAULT)?;
    let mut word = [0; WORD];
    word[..first.len()].copy_from_slice(first);
    word[first.len()..].copy_from_slice(&second[..WORD - first.len()]);
    Ok(usize::from_ne_bytes(word))
}
