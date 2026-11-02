use crate::utils::KernelGlobal;
use core::ffi::{CStr, c_char};
use log::{trace, warn};

pub static FDT: KernelGlobal<Fdt> = KernelGlobal::new();

// FDT token constants per Devicetree Specification
const FDT_MAGIC: u32 = 0xd00dfeed;
const FDT_BEGIN_NODE: u32 = 0x00000001;
const FDT_END_NODE: u32 = 0x00000002;
const FDT_PROP: u32 = 0x00000003;
const FDT_NOP: u32 = 0x00000004;
#[allow(unused)]
const FDT_END: u32 = 0x00000009;

pub struct Fdt {
    header: &'static FdtHeader,
}

#[repr(C)]
pub struct FdtHeader {
    magic: u32,
    total_size: u32,
    off_dt_struct: u32,
    off_dt_strings: u32,
    off_mem_rsvmap: u32,
    version: u32,
    last_comp_version: u32,
    boot_cpuid_phys: u32,
    size_dt_strings: u32,
    size_dt_struct: u32,
}

/// FDT memory reserve map entry (big-endian u64 pair per spec).
#[repr(C)]
pub struct FdtMemReserveEntry {
    address_be: u64,
    size_be: u64,
}

#[repr(C)]
pub struct FdtNode {
    token: u32,
    name: [u8; 0],
}

#[repr(C)]
pub struct FdtProperty {
    token: u32,
    len: u32,
    name_offset: u32,
    value: [u8; 0],
}

impl Fdt {
    pub fn new(fdt_addr: usize) -> Self {
        assert_ne!(fdt_addr, 0, "FDT address must not be null");
        let header = unsafe { &*(fdt_addr as *const FdtHeader) };
        assert_eq!(
            u32::from_be(header.magic),
            FDT_MAGIC,
            "Invalid FDT magic number: {:#x}",
            u32::from_be(header.magic)
        );
        trace!(
            "FDT Header: magic={:#x}, total_size={}, off_dt_struct={:#x}, off_dt_strings={:#x}, off_mem_rsvmap={:#x}, version={}, last_comp_version={}, boot_cpuid_phys={:#x}, size_dt_strings={}, size_dt_struct={}",
            u32::from_be(header.magic),
            u32::from_be(header.total_size),
            u32::from_be(header.off_dt_struct),
            u32::from_be(header.off_dt_strings),
            u32::from_be(header.off_mem_rsvmap),
            u32::from_be(header.version),
            u32::from_be(header.last_comp_version),
            u32::from_be(header.boot_cpuid_phys),
            u32::from_be(header.size_dt_strings),
            u32::from_be(header.size_dt_struct)
        );
        Self { header }
    }
    /// Address of the FDT blob, which must remain reserved while its nodes are in use.
    pub fn address(&self) -> usize {
        self.header as *const FdtHeader as usize
    }
    /// Size in bytes of the complete FDT blob, including its header.
    pub fn total_size(&self) -> usize {
        u32::from_be(self.header.total_size) as usize
    }
    /// Resolve a property name without acquiring the global FDT lock.
    /// Use this method while holding an `FDT.get()` guard.
    pub fn property_name(&self, property: &FdtProperty) -> Option<&'static CStr> {
        self.get_string(u32::from_be(property.name_offset) as usize)
    }
    pub fn get_mem_reserve_entry(&self) -> Option<&'static FdtMemReserveEntry> {
        let mem_rsvmap_addr = (self.header as *const FdtHeader as usize)
            + u32::from_be(self.header.off_mem_rsvmap) as usize;
        let entry = unsafe { &*(mem_rsvmap_addr as *const FdtMemReserveEntry) };
        if entry.is_terminator() {
            return None;
        }
        Some(entry)
    }
    pub fn get_node(&self) -> Option<&'static FdtNode> {
        let mut dt_struct_addr = (self.header as *const FdtHeader as usize)
            + u32::from_be(self.header.off_dt_struct) as usize;
        let mut token = u32::from_be(unsafe { *(dt_struct_addr as *const u32) });
        while token != FDT_BEGIN_NODE {
            if token != FDT_NOP {
                trace!("Unexpected FDT token at start of structure: {:#x}", token);
                return None;
            }
            dt_struct_addr += 4;
            token = u32::from_be(unsafe { *(dt_struct_addr as *const u32) });
        }
        if dt_struct_addr
            >= (self.header as *const FdtHeader as usize)
                + u32::from_be(self.header.total_size) as usize
        {
            return None;
        }
        Some(unsafe { &*(dt_struct_addr as *const FdtNode) })
    }
    pub fn get_string(&self, offset: usize) -> Option<&'static CStr> {
        if offset >= u32::from_be(self.header.size_dt_strings) as usize {
            return None;
        }
        let dt_strings_addr = (self.header as *const FdtHeader as usize)
            + u32::from_be(self.header.off_dt_strings) as usize
            + offset;
        Some(unsafe { CStr::from_ptr(dt_strings_addr as *const u8 as *const c_char) })
    }
    #[allow(unused)]
    pub fn print(&self) {
        if let Some(mem_reserve) = self.get_mem_reserve_entry() {
            let mut entry = mem_reserve;
            loop {
                trace!(
                    "FDT Mem Reserve: address={:#x}, size={:#x}",
                    entry.address(),
                    entry.size()
                );
                if let Some(next_entry) = entry.next() {
                    entry = next_entry;
                } else {
                    break;
                }
            }
        } else {
            trace!("No FDT memory reserve entries found");
        }
        if let Some(root_node) = self.get_node() {
            root_node.print_with_fdt(self);
        } else {
            trace!("No FDT root node found");
        }
    }
}

impl FdtMemReserveEntry {
    pub fn address(&self) -> u64 {
        u64::from_be(self.address_be)
    }
    pub fn size(&self) -> u64 {
        u64::from_be(self.size_be)
    }
    pub fn is_terminator(&self) -> bool {
        self.address_be == 0 && self.size_be == 0
    }
    pub fn next(&self) -> Option<&'static FdtMemReserveEntry> {
        let next_entry_addr = (self as *const FdtMemReserveEntry as usize)
            + core::mem::size_of::<FdtMemReserveEntry>();
        let next_entry = unsafe { &*(next_entry_addr as *const FdtMemReserveEntry) };
        if next_entry.is_terminator() {
            return None;
        }
        Some(next_entry)
    }
}

impl FdtNode {
    pub fn get_name(&self) -> &'static CStr {
        unsafe { CStr::from_ptr((&self.name) as *const u8 as *const c_char) }
    }
    #[allow(unused)]
    pub fn print(&self) {
        let fdt = FDT.get();
        self.print_with_fdt(&fdt);
    }
    fn print_with_fdt(&self, fdt: &Fdt) {
        trace!(
            "FDT Node: {}",
            self.get_name().to_str().unwrap_or("<invalid UTF-8>")
        );
        let mut property = self.get_property();
        while let Some(prop) = property {
            trace!(
                "  Property: {} (length={})",
                fdt.property_name(prop)
                    .unwrap_or(CStr::from_bytes_with_nul(b"<invalid name>\0").unwrap())
                    .to_str()
                    .unwrap_or("<invalid UTF-8>"),
                u32::from_be(prop.len)
            );
            property = prop.next();
        }
        if let Some(child) = self.get_child() {
            child.print_with_fdt(fdt);
            let mut sibling = child.get_next();
            while let Some(sib) = sibling {
                sib.print_with_fdt(fdt);
                sibling = sib.get_next();
            }
        }
    }
    pub fn get_property(&self) -> Option<&'static FdtProperty> {
        let mut offset = 4usize; // Skip node token
        offset += self.get_name().count_bytes() + 1; // Skip node name
        offset = (offset + 3) & !3; // Align to 4 bytes
        loop {
            let token = u32::from_be(unsafe {
                *((self as *const FdtNode as usize + offset) as *const u32)
            });
            match token {
                FDT_BEGIN_NODE => {
                    return None;
                }
                FDT_END_NODE => {
                    return None;
                }
                FDT_PROP => {
                    return Some(unsafe {
                        &*((self as *const FdtNode as usize + offset) as *const FdtProperty)
                    });
                }
                FDT_NOP => {
                    offset += 4;
                }
                _ => {
                    warn!(
                        "Unexpected FDT token while parsing node properties: {:#x} at {:#x}",
                        token, offset
                    );
                    return None;
                }
            }
        }
    }
    pub fn get_child(&self) -> Option<&'static FdtNode> {
        let base_addr = self.get_property_end(); // Start of child nodes, after properties
        let mut offset = 0;
        loop {
            let token = u32::from_be(unsafe { *((base_addr + offset) as *const u32) });
            match token {
                FDT_BEGIN_NODE => {
                    return Some(unsafe { &*((base_addr + offset) as *const FdtNode) });
                }
                FDT_END_NODE => {
                    return None;
                }
                FDT_NOP => {
                    offset += 4;
                }
                _ => {
                    warn!(
                        "Unexpected FDT token while searching for child node: {:#x} at {:#x}",
                        token, offset
                    );
                    return None;
                }
            }
        }
    }
    pub fn get_property_end(&self) -> usize {
        let mut property = self.get_property();
        let mut addr =
            ((self.get_name().as_ptr() as usize) + self.get_name().count_bytes() + 1 + 3) & !3; // Start of properties, aligned to 4 bytes
        while let Some(prop) = property {
            addr = ((prop.value.as_ptr() as usize) + (u32::from_be(prop.len) as usize) + 3) & !3;
            property = prop.next();
        }
        addr
    }
    pub fn get_end(&self) -> usize {
        let mut addr = self.get_property_end(); // Start of child nodes, after properties
        let child = self.get_child();
        if let Some(child_node) = child {
            addr = child_node.get_end();
            let mut sibling = child_node.get_next();
            while let Some(sib) = sibling {
                addr = sib.get_end();
                sibling = sib.get_next();
            }
        }
        loop {
            let token = u32::from_be(unsafe { *(addr as *const u32) });
            if token == FDT_END_NODE {
                return addr + 4;
            } else if token == FDT_NOP {
                addr += 4;
            } else {
                warn!(
                    "Unexpected FDT token while searching for end of node: {:#x} at {:#x}",
                    token, addr
                );
                return addr + 4;
            }
        }
    }
    pub fn get_next(&self) -> Option<&'static FdtNode> {
        let base_addr = self.get_end();
        let mut offset = 0;
        loop {
            let token = u32::from_be(unsafe { *((base_addr + offset) as *const u32) });
            match token {
                FDT_BEGIN_NODE => {
                    return Some(unsafe { &*((base_addr + offset) as *const FdtNode) });
                }
                FDT_END_NODE => {
                    return None;
                }
                FDT_NOP => {
                    offset += 4;
                }
                _ => {
                    warn!(
                        "Unexpected FDT token while searching for sibling node: {:#x} at {:#x}",
                        token,
                        base_addr + offset
                    );
                    return None;
                }
            }
        }
    }
}

impl FdtProperty {
    pub fn get_value(&self) -> &'static [u8] {
        unsafe {
            core::slice::from_raw_parts((&self.value) as *const u8, u32::from_be(self.len) as usize)
        }
    }
    pub fn next(&self) -> Option<&'static FdtProperty> {
        let mut next_prop_addr =
            (self.value.as_ptr() as usize) + ((u32::from_be(self.len) as usize + 3) & !3);
        loop {
            let token = u32::from_be(unsafe { *(next_prop_addr as *const u32) });
            match token {
                FDT_PROP => {
                    return Some(unsafe { &*(next_prop_addr as *const FdtProperty) });
                }
                FDT_NOP => {
                    next_prop_addr += 4;
                }
                _ => {
                    return None;
                }
            }
        }
    }
}

pub fn fdt_init(fdt_addr: usize) {
    FDT.init(Fdt::new(fdt_addr));
    return;
}
