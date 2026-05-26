pub mod allocator;
pub mod log;

use core::cell::UnsafeCell;

pub struct KernelGlobal<T>(UnsafeCell<Option<T>>);

unsafe impl<T: Send + Sync> Sync for KernelGlobal<T> {}

impl<T> KernelGlobal<T> {
    pub const fn new() -> Self {
        Self(UnsafeCell::new(None))
    }

    pub unsafe fn init(&self, value: T) {
        unsafe {
            assert!(
                (*self.0.get()).is_none(),
                "Global data already initialized!"
            );
            *self.0.get() = Some(value)
        };
    }

    pub fn get(&self) -> &T {
        unsafe {
            (*self.0.get())
                .as_ref()
                .expect("Global data not initialized!")
        }
    }

    pub fn get_static(&'static self) -> &'static T {
        unsafe {
            (*self.0.get())
                .as_ref()
                .expect("Global data not initialized!")
        }
    }
}
