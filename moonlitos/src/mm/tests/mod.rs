//! Common startup checks after architecture paging activation.
//! RAM access is sampled per page; allocator and translation checks keep their
//! data, invalidation and recovery assertions without retesting standard containers.

mod buddy;
mod heap;
mod identity;
mod pagetable;
mod tlb;

/// Run sequentially: every case owns the allocator until its recovery check.
pub(crate) fn run() {
    run_case("Kernel identity access tests", identity::test_identity);
    run_case("Buddy tests", buddy::test_buddy);
    run_case("Heap tests", heap::test_heap);
    run_case("Software page-table tests", pagetable::test_pagetable);
    run_case("Hardware page-table/TLB tests", tlb::test_tlb);
    run_case("Process address-space tests", super::user::test_isolation);
    crate::mm::PAGE_MGR.get().counts();
    log::info!("Memory suite PASS (kernel paging remains enabled)");
}

fn run_case(name: &str, test: fn()) {
    let before = crate::mm::PAGE_MGR.get().free_pages();
    test();
    assert_eq!(
        crate::mm::PAGE_MGR.get().free_pages(),
        before,
        "{} leaked pages",
        name
    );
    log::info!("{} PASS", name);
}
