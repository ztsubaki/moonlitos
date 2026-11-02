use spin::Mutex;

use super::{PAGE_SIZE, PageNumber, bitmap::FrameBitmap};

/// Linux's usual 4 KiB-page configuration: orders 0..=10 (up to 4 MiB).
pub const MAX_ORDER: usize = 10;

#[repr(C)]
struct FreeNode {
    next: usize,
}

/// List heads and the bitmap descriptor live in kernel static storage.
pub struct PageManager {
    state: Mutex<Buddy>,
}

struct Buddy {
    heads: [usize; MAX_ORDER + 1],
    free_pages: usize,
    bitmap: Option<FrameBitmap>,
}

impl Buddy {
    const fn new() -> Self {
        Self {
            heads: [0; MAX_ORDER + 1],
            free_pages: 0,
            bitmap: None,
        }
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
    fn insert(&mut self, order: usize, addr: usize) {
        let mut prev = 0;
        let mut current = self.heads[order];
        while current != 0 && current < addr {
            prev = current;
            current = Self::next(current);
        }
        assert_ne!(current, addr, "Block already free");
        Self::set_next(addr, current);
        if prev == 0 {
            self.heads[order] = addr;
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
        if order > MAX_ORDER {
            return None;
        }
        let found = (order..=MAX_ORDER)
            .find(|&i| self.heads[i] != 0)
            .or_else(|| {
                self.compact();
                (order..=MAX_ORDER).find(|&i| self.heads[i] != 0)
            })?;
        let addr = self.heads[found];
        let bitmap = self.bitmap.as_mut().expect("Buddy bitmap not initialized");
        let first = addr / PAGE_SIZE;
        let end = first.checked_add(1 << order).expect("Block PFN overflow");
        for pfn in first..end {
            assert_eq!(
                bitmap.occupied(pfn),
                Some(false),
                "Allocating an occupied page"
            );
        }
        bitmap.set_range(first..end, true);
        self.heads[found] = Self::next(addr);
        for split in (order..found).rev() {
            self.insert(split, addr + (PAGE_SIZE << split));
        }
        self.free_pages -= 1 << order;
        Some(PageNumber::from_index(addr / PAGE_SIZE))
    }

    fn free(&mut self, page: PageNumber, order: usize) {
        assert!(order <= MAX_ORDER, "Invalid buddy order");
        let addr = usize::from(page);
        assert_eq!(addr & ((PAGE_SIZE << order) - 1), 0, "Unaligned block");
        let bitmap = self.bitmap.as_mut().expect("Buddy bitmap not initialized");
        let first = page.index();
        let end = first.checked_add(1 << order).expect("Block PFN overflow");
        for pfn in first..end {
            assert_eq!(
                bitmap.occupied(pfn),
                Some(true),
                "Freeing an unoccupied page"
            );
        }
        bitmap.set_range(first..end, false);
        self.free_pages += 1 << order;
        self.insert(order, addr);
    }
}

impl PageManager {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(Buddy::new()),
        }
    }

    /// Only pages marked free may be overwritten with buddy list nodes. Boot
    /// descriptors may still be read if all of their backing pages are reserved.
    pub(super) unsafe fn initialize(&self, bitmap: FrameBitmap) {
        let mut state = self.state.lock();
        assert!(state.bitmap.is_none(), "Buddy already initialized");
        assert_eq!(state.free_pages, 0);
        for pfn in bitmap.pfn_range().rev() {
            if bitmap.occupied(pfn) == Some(false) {
                let addr = pfn * PAGE_SIZE;
                assert_ne!(addr, 0, "Physical page zero must stay reserved");
                Buddy::set_next(addr, state.heads[0]);
                state.heads[0] = addr;
                state.free_pages += 1;
            }
        }
        assert_eq!(state.free_pages, bitmap.free_pages());
        state.bitmap = Some(bitmap);
        state.compact();
    }

    pub fn occupied(&self, pfn: usize) -> Option<bool> {
        self.state
            .lock()
            .bitmap
            .as_ref()
            .expect("Buddy bitmap not initialized")
            .occupied(pfn)
    }

    pub fn alloc(&self, order: usize) -> Option<PageNumber> {
        self.state.lock().alloc(order)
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

    pub fn counts(&self) -> [usize; MAX_ORDER + 1] {
        let state = self.state.lock();
        let mut counts = [0; MAX_ORDER + 1];
        for (order, count) in counts.iter_mut().enumerate() {
            let mut addr = state.heads[order];
            let mut previous = 0;
            while addr != 0 {
                assert!(addr > previous, "Free list cycle or ordering error");
                assert_eq!(addr & ((PAGE_SIZE << order) - 1), 0);
                let bitmap = state.bitmap.as_ref().unwrap();
                let first = addr / PAGE_SIZE;
                let end = first.checked_add(1 << order).expect("Block PFN overflow");
                for pfn in first..end {
                    assert_eq!(
                        bitmap.occupied(pfn),
                        Some(false),
                        "Occupied page in free list"
                    );
                }
                previous = addr;
                *count += 1;
                addr = Buddy::next(addr);
            }
        }
        assert_eq!(
            counts
                .iter()
                .enumerate()
                .map(|(o, n)| n << o)
                .sum::<usize>(),
            state.free_pages
        );
        assert_eq!(
            state.bitmap.as_ref().unwrap().free_pages(),
            state.free_pages
        );
        counts
    }
}
