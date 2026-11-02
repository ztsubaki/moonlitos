//! Local-core roots, TLB invalidation and persistent kernel paging.
//!
//! LoongArch Vol. 1, CSR overview (PGDL=0x19, PGDH=0x1a, ASID=0x18),
//! and §4.2.4.7 INVTLB (op 0x6 includes global entries at the given address):
//! <https://loongson.github.io/LoongArch-Documentation/LoongArch-Vol1-EN.html>.
//!
//! Four-level 4 KiB tables use software refill; PWCH.HPTW_EN stays clear.
//! DMW0 maps VSEG zero for PLV0 only; other windows remain disabled.
//! See also LoongArch Vol. 1, §§4.2.5, 5.2/5.4/6.3 and 7.4/7.5.

use core::arch::{asm, global_asm};
use core::ops::Range;
use core::ptr::addr_of;

use crate::mm::pagetable::{FlushRequest, KernelPageTable, PagingResult, PhysAddr};

/// Return an empty root; low addresses are provided by the PLV0-only DMW0.
///
/// # Safety
/// Requires exclusive PLV0 MMU ownership in direct-address mode, before paging
/// activation. Kernel, RAM and device addresses must lie in VSEG zero.
pub unsafe fn init_kernel_table(_ram: &[Range<usize>]) -> PagingResult<KernelPageTable> {
    let table = KernelPageTable::new()?;
    unsafe {
        configure_direct_window();
    }
    log::info!("Kernel empty root with DMW0: VSEG=0, PLV0 only, strongly ordered uncached");
    Ok(table)
}

/// Point both virtual-address halves at the supplied root on this core.
///
/// This does not configure CRMD.DA/PG, PWCL/PWCH, TLB page sizes, a refill
/// handler, or hardware page walking. Use `enable` to configure and activate
/// persistent kernel paging, rather than only replacing the roots.
/// Call `flush(FlushRequest::All)` before relying on a changed root.
///
/// # Safety
/// The caller must run at sufficient privilege and supply a live, 4 KiB-aligned
/// physical root below 2^48. If paging is active, the caller must also preserve
/// execution/stack/trap mappings and coordinate table lifetimes and shootdowns.
pub unsafe fn install_root(root: PhysAddr) {
    // CSRWR exchanges the source register with the previous CSR value, so each
    // source must be modeled as clobbered and both writes need their own copy.
    unsafe {
        asm!(
            "csrwr {lower}, 0x19",
            "csrwr {upper}, 0x1a",
            lower = inout(reg) root.as_usize() => _,
            upper = inout(reg) root.as_usize() => _,
            options(nostack),
        );
    }
}

/// Apply a pending invalidation on this core, not a remote TLB shootdown.
/// DBAR orders completed page-table stores before subsequent translation use.
pub fn flush(request: FlushRequest) {
    match request {
        FlushRequest::None => {}
        FlushRequest::Page(addr) => unsafe {
            let asid: usize;
            asm!("csrrd {asid}, 0x18", asid = out(reg) asid, options(nostack));
            // The CSR also contains ASIDBITS; INVTLB's ASID operand accepts only
            // bits 9:0. Op 0x6 removes matching-ASID OR global translations.
            asm!(
                "dbar 0",
                "invtlb 0x06, {asid}, {addr}",
                asid = in(reg) (asid & 0x3ff),
                addr = in(reg) addr.as_usize(),
                options(nostack),
            );
        },
        FlushRequest::All => unsafe {
            asm!("dbar 0", "invtlb 0x00, $r0, $r0", options(nostack));
        },
    }
}

// Four 9-bit indices at VA bits 39, 30, 21 and 12; 64-bit entries.
// Dir4_width=0 and HPTW_EN=0 leave exactly four software-walked levels.
const PWCL: usize = 12 | (9 << 5) | (21 << 10) | (9 << 15) | (30 << 20) | (9 << 25);
const PWCH: usize = 39 | (9 << 6);
// VSEG=0, PLV0=1, PLV1/2/3=0, MAT=00. The same window covers
// RAM and MMIO, so use strongly ordered uncached accesses for both.
const KERNEL_DMW: usize = 1;

unsafe fn read_csr<const CSR: u32>() -> usize {
    let value;
    unsafe {
        asm!("csrrd {value}, {csr}", value = out(reg) value, csr = const CSR, options(nostack));
    }
    value
}

unsafe fn write_csr<const CSR: u32>(value: usize) {
    // CSRWR exchanges its register operand with the old CSR value.
    unsafe {
        asm!("csrwr {value}, {csr}", value = inout(reg) value => _, csr = const CSR, options(nostack));
    }
}

/// Prepare the boot direct window without enabling paged-address mode.
/// Caller exclusively owns PLV0 MMU state and is still in direct mode.
unsafe fn configure_direct_window() {
    unsafe {
        write_csr::<0x180>(KERNEL_DMW);
        write_csr::<0x181>(0);
        write_csr::<0x182>(0);
        write_csr::<0x183>(0);
    }
}

unsafe extern "C" {
    static __moonlit_la_mmu_refill: u8;
}

global_asm!(
    r#"
    .section .text.mmu_context, "ax"
    # Refill enters DA=1, PG=0. Only t0 is used, saved in TLBRSAVE;
    # all directories are physical and no virtual stack is needed. Walk the
    # three directories, then load the paired 4 KiB leaf entries. A missing
    # directory must not cause a subsequent walk through physical address zero.
    .balign 4096
    .global __moonlit_la_mmu_refill
__moonlit_la_mmu_refill:
    csrwr $t0, 0x8b
    csrrd $t0, 0x1b
    lddir $t0, $t0, 3
    beqz $t0, .Lmoonlit_la_refill_missing
    lddir $t0, $t0, 2
    beqz $t0, .Lmoonlit_la_refill_missing
    lddir $t0, $t0, 1
    beqz $t0, .Lmoonlit_la_refill_missing
    ldpte $t0, 0
    ldpte $t0, 1
    b .Lmoonlit_la_refill_fill
.Lmoonlit_la_refill_missing:
    # Cache an invalid pair: the retried access raises a normal page-invalid
    # fault. Tests neither intercept nor recover from that fault.
    csrwr $zero, 0x8c
    csrwr $zero, 0x8d
.Lmoonlit_la_refill_fill:
    tlbfill
    csrrd $t0, 0x8b
    ertn
    "#,
);

/// Permanently enable four-level, software-refilled paging on this core.
///
/// Interrupts remain masked. DMW0 supplies low kernel/RAM/device addresses;
/// other addresses use the four-level software refill entry, with absent
/// directories producing invalid TLB entries rather than physical-zero reads.
///
/// # Safety
/// The caller must exclusively own this core's MMU state and supply a live,
/// 4 KiB-aligned physical root below 2^48. The root and every table frame must
/// remain live permanently. Kernel code, stack, exception handlers, devices and
/// all allocator RAM must lie in VSEG zero. `init_kernel_table` must have
/// configured the PLV0-only DMW0 before activation.
pub unsafe fn enable(root: PhysAddr) {
    unsafe {
        // Stop translating before changing roots; preserve the prepared DMW0.
        // PLV0, IE=0 and WE=0 also keep activation and refill non-preemptible.
        let crmd = read_csr::<0>();
        write_csr::<0>((crmd & !0x21f) | 8);
        write_csr::<0x4>(0); // ECFG.VS=0; all IRQ sources masked
        write_csr::<0x88>(addr_of!(__moonlit_la_mmu_refill) as usize);
        write_csr::<0x1c>(PWCL);
        write_csr::<0x1d>(PWCH); // HPTW_EN=0: software refill only
        write_csr::<0x1e>(12); // STLB page size: 4 KiB
        write_csr::<0x1f>(0); // full virtual-address geometry
        write_csr::<0x8e>(12); // refill entry page size: 4 KiB
        write_csr::<0x8a>(0); // no refill exception in progress
        write_csr::<0x18>(0); // ASID zero; ASIDBITS is read-only
        install_root(root);
        flush(FlushRequest::All);
        // PLV0, IE=0, DA=0, PG=1, WE=0; DATF=DATM=01 for refill.
        // From this write onward, low kernel addresses use DMW0.
        write_csr::<0>((crmd & !0x3ff) | 0x10 | (1 << 5) | (1 << 7));
    }
}

/// Check the root, paging mode, refill setup and exact PLV0-only DMW setup.
pub fn is_enabled(root: PhysAddr) -> bool {
    unsafe {
        read_csr::<0>() & 0x3ff == 0x10 | (1 << 5) | (1 << 7)
            && read_csr::<0x4>() == 0
            && read_csr::<0x88>() == addr_of!(__moonlit_la_mmu_refill) as usize
            && read_csr::<0x18>() & 0x3ff == 0
            && read_csr::<0x19>() == root.as_usize()
            && read_csr::<0x1a>() == root.as_usize()
            && read_csr::<0x1c>() == PWCL
            && read_csr::<0x1d>() == PWCH
            && read_csr::<0x1e>() == 12
            && read_csr::<0x1f>() == 0
            && read_csr::<0x8e>() & 0x3f == 12
            && read_csr::<0x180>() == KERNEL_DMW
            && (read_csr::<0x181>() | read_csr::<0x182>() | read_csr::<0x183>()) == 0
    }
}
