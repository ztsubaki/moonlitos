use core::ops::Range;
use spin::Mutex;

use super::{PAGE_SIZE, PageNumber, bitmap::FrameBitmap};

/// Linux's usual 4 KiB-page configuration: orders 0..=10 (up to 4 MiB).
pub const MAX_ORDER: usize = 10;

#[repr(C)]
struct FreeNode {
    next: usize,
}

/// One buddy owns the free lists; RAM regions only store bitmap metadata.
pub struct PageManager<'a> {
    state: Mutex<Buddy<'a>>,
}

struct Region<'a> {
    next: Option<&'a mut Region<'a>>,
    bitmap: FrameBitmap,
}

struct Buddy<'a> {
    heads: [usize; MAX_ORDER + 1],
    free_pages: usize,
    first: Option<&'a mut Region<'a>>,
}

impl<'a> Buddy<'a> {
    fn regions(&self) -> impl Iterator<Item = &Region<'a>> {
        core::iter::successors(self.first.as_deref(), |region| region.next.as_deref())
    }

    fn occupied(&self, pfn: usize) -> Option<bool> {
        self.regions()
            .find_map(|region| region.bitmap.occupied(pfn))
    }

    fn set_block(&mut self, range: Range<usize>, occupied: bool) {
        let mut cursor = range.start;
        let mut next = self.first.as_deref_mut();
        while let Some(region) = next {
            let bounds = region.bitmap.pfn_range();
            if cursor < bounds.end {
                assert!(cursor >= bounds.start, "Buddy block crosses a RAM hole");
                let end = range.end.min(bounds.end);
                for pfn in cursor..end {
                    assert_eq!(region.bitmap.occupied(pfn), Some(!occupied));
                }
                region.bitmap.set_range(cursor..end, occupied);
                cursor = end;
                if cursor == range.end {
                    return;
                }
            }
            next = region.next.as_deref_mut();
        }
        panic!("Buddy block outside managed RAM");
    }

    fn next(addr: usize) -> usize {
        unsafe { (*(addr as *const FreeNode)).next }
    }

    fn set_next(addr: usize, next: usize) {
        unsafe {
            (addr as *mut FreeNode).write(FreeNode { next });
        }
    }

    // Lists are address ordered; only list members may be interpreted as nodes.
    fn insert(head: &mut usize, addr: usize) {
        let mut prev = 0;
        let mut current = *head;
        while current != 0 && current < addr {
            prev = current;
            current = Self::next(current);
        }
        assert_ne!(current, addr, "Block already free");
        Self::set_next(addr, current);
        if prev == 0 {
            *head = addr;
        } else {
            Self::set_next(prev, addr);
        }
    }

    /// Merge disjoint address-ordered lists without losing existing higher-order
    /// blocks. Promoted blocks must be interleaved, not appended or substituted.
    fn merge_lists(mut left: usize, mut right: usize) -> usize {
        let mut head = 0;
        let mut tail = 0;
        while left != 0 && right != 0 {
            assert_ne!(left, right, "Overlapping free lists");
            let node = if left < right {
                let node = left;
                left = Self::next(left);
                node
            } else {
                let node = right;
                right = Self::next(right);
                node
            };
            if tail == 0 {
                head = node;
            } else {
                Self::set_next(tail, node);
            }
            tail = node;
        }
        let remaining = if left != 0 { left } else { right };
        if tail == 0 {
            remaining
        } else {
            Self::set_next(tail, remaining);
            head
        }
    }

    /// Bottom-up coalescing works both at boot and with populated higher orders.
    fn compact(&mut self) {
        for order in 0..MAX_ORDER {
            let size = PAGE_SIZE << order;
            let mut current = self.heads[order];
            self.heads[order] = 0;
            let mut kept_tail = 0;
            let mut merged_head = 0;
            let mut merged_tail = 0;
            while current != 0 {
                let next = Self::next(current);
                if current & (size * 2 - 1) == 0 && next == current + size {
                    let after = Self::next(next);
                    Self::set_next(current, 0);
                    if merged_tail == 0 {
                        merged_head = current;
                    } else {
                        Self::set_next(merged_tail, current);
                    }
                    merged_tail = current;
                    current = after;
                } else {
                    Self::set_next(current, 0);
                    if kept_tail == 0 {
                        self.heads[order] = current;
                    } else {
                        Self::set_next(kept_tail, current);
                    }
                    kept_tail = current;
                    current = next;
                }
            }
            self.heads[order + 1] = Self::merge_lists(self.heads[order + 1], merged_head);
        }
    }

    fn alloc(&mut self, order: usize) -> Option<PageNumber> {
        let found = (order..=MAX_ORDER).find(|&i| self.heads[i] != 0)?;
        let addr = self.heads[found];
        let first = addr / PAGE_SIZE;
        let end = first.checked_add(1 << order).expect("Block PFN overflow");
        self.set_block(first..end, true);
        self.heads[found] = Self::next(addr);
        for split in (order..found).rev() {
            Self::insert(&mut self.heads[split], addr + (PAGE_SIZE << split));
        }
        self.free_pages -= 1 << order;
        Some(PageNumber::from_index(addr / PAGE_SIZE))
    }

    fn free(&mut self, page: PageNumber, order: usize) {
        assert!(order <= MAX_ORDER, "Invalid buddy order");
        let addr = usize::from(page);
        assert_eq!(addr & ((PAGE_SIZE << order) - 1), 0, "Unaligned block");
        let first = page.index();
        let end = first.checked_add(1 << order).expect("Block PFN overflow");
        self.set_block(first..end, false);
        self.free_pages += 1 << order;
        Self::insert(&mut self.heads[order], addr);
    }
}

impl<'a> PageManager<'a> {
    pub(super) const BITMAP_OFFSET: usize = core::mem::size_of::<Region<'a>>();

    pub const fn new() -> Self {
        Self {
            state: Mutex::new(Buddy {
                heads: [0; MAX_ORDER + 1],
                free_pages: 0,
                first: None,
            }),
        }
    }

    /// Prepend a region during initialization, in descending physical order.
    ///
    /// # Safety
    /// The page-aligned header, bitmap backing and free pages must be exclusive
    /// to this allocator for `'a`. Header and bitmap pages must not be free.
    pub(super) unsafe fn add_region(&mut self, storage: usize, bitmap: FrameBitmap) {
        let buddy = self.state.get_mut();
        if let Some(first) = &buddy.first {
            assert!(bitmap.pfn_range().end <= first.bitmap.pfn_range().start);
        }
        for pfn in bitmap.pfn_range().rev() {
            if bitmap.occupied(pfn) == Some(false) {
                let addr = pfn * PAGE_SIZE;
                assert_ne!(addr, 0, "Physical page zero must stay reserved");
                Buddy::set_next(addr, buddy.heads[0]);
                buddy.heads[0] = addr;
                buddy.free_pages += 1;
            }
        }
        let header = storage as *mut Region<'a>;
        unsafe {
            header.write(Region {
                next: buddy.first.take(),
                bitmap,
            });
            buddy.first = Some(&mut *header);
        }
    }

    pub(super) fn finish_init(&mut self) {
        self.state.get_mut().compact();
    }

    /// Copy bounds so paging never holds the allocator lock while mapping.
    pub(crate) fn next_pfn_range(&self, from: usize) -> Option<Range<usize>> {
        let buddy = self.state.lock();
        for region in buddy.regions() {
            let range = region.bitmap.pfn_range();
            if range.end > from {
                return Some(range);
            }
        }
        None
    }

    pub fn occupied(&self, pfn: usize) -> Option<bool> {
        self.state.lock().occupied(pfn)
    }

    pub fn alloc(&self, order: usize) -> Option<PageNumber> {
        if order > MAX_ORDER {
            return None;
        }
        let mut buddy = self.state.lock();
        if let Some(page) = buddy.alloc(order) {
            return Some(page);
        }
        if buddy.free_pages >= 1 << order {
            buddy.compact();
            return buddy.alloc(order);
        }
        None
    }

    /// Return occupied pages in managed RAM as order-0 blocks.
    ///
    /// # Safety
    /// Every occupied managed page in this range must belong to the finished
    /// buffer. Occupancy alone cannot distinguish a buffer from a reservation.
    pub(super) unsafe fn release_pages(&self, pages: Range<usize>) -> usize {
        let mut buddy = self.state.lock();
        let buddy = &mut *buddy;
        let mut freed = 0;
        let mut next = buddy.first.as_deref_mut();
        while let Some(region) = next {
            let managed = region.bitmap.pfn_range();
            for pfn in pages.start.max(managed.start)..pages.end.min(managed.end) {
                if region.bitmap.occupied(pfn) == Some(true) {
                    assert_ne!(pfn, 0, "Cannot release physical page zero");
                    region.bitmap.set_range(pfn..pfn + 1, false);
                    Buddy::insert(&mut buddy.heads[0], pfn * PAGE_SIZE);
                    freed += 1;
                }
            }
            next = region.next.as_deref_mut();
        }
        buddy.free_pages += freed;
        freed
    }

    /// The caller must return exactly one live allocation with its original order,
    /// after all users and ownership-dependent hardware mappings have ceased.
    /// The permanent kernel identity map may remain. The bitmap detects free
    /// pages but cannot distinguish allocations from permanent reservations.
    pub unsafe fn free(&self, page: PageNumber, order: usize) {
        self.state.lock().free(page, order);
    }

    pub fn alloc_page(&self) -> Option<PageNumber> {
        self.alloc(0)
    }

    /// Return one page originally obtained through an order-0 allocation.
    ///
    /// # Safety
    /// The caller must own the live allocation and end all users and temporary
    /// mappings first. An occupied bit alone does not establish ownership.
    pub unsafe fn free_page(&self, page: PageNumber) {
        unsafe {
            self.free(page, 0);
        }
    }
    pub fn free_pages(&self) -> usize {
        self.state.lock().free_pages
    }

    pub(super) fn page_counts(&self) -> (usize, usize) {
        let buddy = self.state.lock();
        let total = buddy
            .regions()
            .map(|region| region.bitmap.pfn_range().len())
            .sum();
        (total, buddy.free_pages)
    }

    pub fn counts(&self) -> [usize; MAX_ORDER + 1] {
        let buddy = self.state.lock();
        let mut counts = [0; MAX_ORDER + 1];
        let mut free_pages = 0;
        for (order, count) in counts.iter_mut().enumerate() {
            let mut addr = buddy.heads[order];
            let mut previous = 0;
            while addr != 0 {
                assert!(addr > previous, "Free list cycle or ordering error");
                assert_eq!(addr & ((PAGE_SIZE << order) - 1), 0);
                let first = addr / PAGE_SIZE;
                for pfn in first..first + (1 << order) {
                    assert_eq!(
                        buddy.occupied(pfn),
                        Some(false),
                        "Occupied page in free list"
                    );
                }
                previous = addr;
                *count += 1;
                free_pages += 1 << order;
                addr = Buddy::next(addr);
            }
        }
        assert_eq!(free_pages, buddy.free_pages);
        assert_eq!(
            free_pages,
            buddy
                .regions()
                .map(|r| r.bitmap.free_pages())
                .sum::<usize>()
        );
        counts
    }
}
