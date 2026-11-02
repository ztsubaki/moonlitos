pub mod log;

use core::ops::{Deref, DerefMut};

use spin::Mutex;

pub struct KernelGlobal<T>(Mutex<Option<T>>);

unsafe impl<T: Send> Sync for KernelGlobal<T> {}

impl<T> KernelGlobal<T> {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    pub fn init(&self, value: T) {
        let mut guard = self.0.lock();
        assert!(guard.is_none(), "Global data already initialized!");
        *guard = Some(value);
    }

    pub fn get(&self) -> KernelGlobalGuard<'_, T> {
        KernelGlobalGuard(self.0.lock())
    }
}

pub struct KernelGlobalGuard<'a, T>(spin::MutexGuard<'a, Option<T>>);

impl<'a, T> Deref for KernelGlobalGuard<'a, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("Global data not initialized!")
    }
}

impl<'a, T> DerefMut for KernelGlobalGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("Global data not initialized!")
    }
}
