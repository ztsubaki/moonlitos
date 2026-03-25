use log::trace;

struct FdtHeader {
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

struct FdtMemReserveEntry {
    address: u64,
    size: u64,
}

pub fn fdt_init(fdt_addr: usize) {
    let header = unsafe { &*(fdt_addr as *const FdtHeader) };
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
    let mem_rsvmap_addr = fdt_addr + u32::from_be(header.off_mem_rsvmap) as usize;
    loop {
        let entry = unsafe { &*(mem_rsvmap_addr as *const FdtMemReserveEntry) };
        let address = u64::from_be(entry.address);
        let size = u64::from_be(entry.size);
        if address == 0 && size == 0 {
            break;
        }
        trace!("FDT Mem Reserve: address={:#x}, size={:#x}", address, size);
        let next_entry_addr = mem_rsvmap_addr + core::mem::size_of::<FdtMemReserveEntry>();
        if next_entry_addr >= fdt_addr + u32::from_be(header.total_size) as usize {
            break;
        }
    }
    parse_fdt_node(
        fdt_addr + u32::from_be(header.off_dt_struct) as usize,
        fdt_addr + u32::from_be(header.off_dt_strings) as usize,
    );
    return;
}

fn parse_fdt_node(fdt_node_addr: usize, fdt_strings_addr: usize) {
    let mut offset = 0usize;
    #[allow(unused_variables)]
    let mut depth = 0usize;
    loop {
        let token = unsafe { ((fdt_node_addr + offset) as *const u32).read_volatile() };
        match u32::from_be(token) {
            0x00000001 => {
                // FDT_BEGIN_NODE
                offset += 4;
                let name_ptr = (fdt_node_addr + offset) as *const u8;
                let mut name_len = 0;
                while unsafe { name_ptr.add(name_len).read_volatile() } != 0 {
                    name_len += 1;
                }
                let name = unsafe {
                    core::str::from_utf8_unchecked(core::slice::from_raw_parts(name_ptr, name_len))
                };
                trace!("FDT Node: {}", name);
                depth += 1;
                offset += (name_len + 1 + 3) & !3; // Align to 4 bytes
            }
            0x00000002 => {
                // FDT_END_NODE
                offset += 4;
                depth -= 1;
                // trace!("End of FDT Node");
            }
            0x00000003 => {
                // FDT_PROP
                offset += 4;
                let prop_len =
                    unsafe { ((fdt_node_addr + offset) as *const u32).read_volatile() }.to_be();
                offset += 4;
                let prop_name_offset =
                    unsafe { ((fdt_node_addr + offset) as *const u32).read_volatile() }.to_be();
                let prop_name_ptr = (fdt_strings_addr + prop_name_offset as usize) as *const u8;
                let mut prop_name_len = 0usize;
                while unsafe { prop_name_ptr.add(prop_name_len).read_volatile() } != 0 {
                    prop_name_len += 1;
                }
                #[allow(unused_variables)]
                let prop_name = unsafe {
                    core::str::from_utf8_unchecked(core::slice::from_raw_parts(
                        prop_name_ptr,
                        prop_name_len,
                    ))
                };
                //trace!("FDT Property: {} (length={})", prop_name, prop_len);
                offset += 4 + ((prop_len as usize + 3) & !3); // Align to 4 bytes
            }
            0x00000004 => {
                // FDT_NOP
                offset += 4;
            }
            0x00000009 => {
                // FDT_END
                trace!("End of FDT");
                break;
            }
            _ => {
                trace!("[{:#016x}] Unknown FDT token: {:#x}", offset, token.to_be());
                break;
            }
        }
    }
}
