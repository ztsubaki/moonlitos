mod bump;
mod page;
mod slab;

pub use page::init;

pub struct Address {
    addr: usize,
}
pub struct PageNumber {
    page: usize,
}

impl From<Address> for PageNumber {
    fn from(addr: Address) -> Self {
        PageNumber {
            page: addr.addr >> 12,
        }
    }
}

impl From<PageNumber> for Address {
    fn from(page: PageNumber) -> Self {
        Address {
            addr: page.page << 12,
        }
    }
}

impl From<usize> for Address {
    fn from(addr: usize) -> Self {
        Address { addr }
    }
}

impl From<Address> for usize {
    fn from(addr: Address) -> Self {
        addr.addr
    }
}

impl From<usize> for PageNumber {
    fn from(addr: usize) -> Self {
        PageNumber { page: addr >> 12 }
    }
}

impl From<PageNumber> for usize {
    fn from(page: PageNumber) -> Self {
        page.page << 12
    }
}
