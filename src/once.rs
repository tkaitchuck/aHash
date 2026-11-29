//! A write-once cell for statics.
//!
//! With `std` this is [`std::sync::OnceLock`]. Without it, core has no thread-safe once-cell, so this module provides
//! one with the subset of `OnceLock`'s API the crate uses. It is lock free: threads that race to initialize it may each
//! run their initializer, but exactly one value is stored and every caller observes that one.

#[cfg(feature = "std")]
pub(crate) use std::sync::OnceLock;

#[cfg(not(feature = "std"))]
pub(crate) use race::OnceLock;

#[cfg(not(feature = "std"))]
mod race {
    extern crate alloc;

    #[cfg(not(feature = "atomic-polyfill"))]
    use core::sync::atomic::{AtomicPtr, Ordering};
    #[cfg(feature = "atomic-polyfill")]
    use portable_atomic::{AtomicPtr, Ordering};

    use alloc::boxed::Box;
    use core::marker::PhantomData;
    use core::ptr;

    /// Holds a heap allocated `T` once set. The pointer is null until then and never changes afterwards.
    pub(crate) struct OnceLock<T> {
        ptr: AtomicPtr<T>,
        _owns: PhantomData<Box<T>>,
    }

    // Safety: `&T` is shared across threads (needs `Sync`), and a value built on one thread may be stored and later
    // dropped by another (needs `Send`). This matches `std::sync::OnceLock`.
    unsafe impl<T: Sync + Send> Sync for OnceLock<T> {}

    impl<T> OnceLock<T> {
        pub(crate) const fn new() -> Self {
            OnceLock {
                ptr: AtomicPtr::new(ptr::null_mut()),
                _owns: PhantomData,
            }
        }

        #[inline]
        pub(crate) fn get(&self) -> Option<&T> {
            // Safety: a non-null pointer came from `Box::into_raw` in `try_store` and is freed only by `drop`.
            unsafe { self.ptr.load(Ordering::Acquire).as_ref() }
        }

        #[inline]
        pub(crate) fn get_or_init(&self, f: impl FnOnce() -> T) -> &T {
            match self.get() {
                Some(value) => value,
                None => self.init(f),
            }
        }

        #[cold]
        fn init(&self, f: impl FnOnce() -> T) -> &T {
            match self.try_store(f()) {
                Ok(stored) => stored,
                // Another thread stored first. Return its value so every caller sees the same one.
                Err((_ours, theirs)) => theirs,
            }
        }

        /// Stores `value` if the cell is empty, otherwise returns it.
        pub(crate) fn set(&self, value: T) -> Result<(), T> {
            self.try_store(value).map(|_| ()).map_err(|(ours, _)| ours)
        }

        /// On failure returns `value` and the value already stored.
        fn try_store(&self, value: T) -> Result<&T, (T, &T)> {
            let new = Box::into_raw(Box::new(value));
            match self
                .ptr
                .compare_exchange(ptr::null_mut(), new, Ordering::AcqRel, Ordering::Acquire)
            {
                // Safety: `new` is now owned by the cell, which never frees it while `&self` is borrowed.
                Ok(_) => Ok(unsafe { &*new }),
                // Safety: `new` was not stored, so it is still uniquely ours. `old` is non-null and owned by the cell.
                Err(old) => Err((*unsafe { Box::from_raw(new) }, unsafe { &*old })),
            }
        }
    }

    impl<T> Drop for OnceLock<T> {
        fn drop(&mut self) {
            let p = *self.ptr.get_mut();
            if !p.is_null() {
                // Safety: the pointer came from `Box::into_raw` and `&mut self` means no references to it remain.
                drop(unsafe { Box::from_raw(p) });
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::OnceLock;
        use std::sync::Barrier;

        #[test]
        fn first_value_wins() {
            let cell = OnceLock::new();
            assert_eq!(cell.get(), None);
            assert_eq!(*cell.get_or_init(|| 1), 1);
            assert_eq!(*cell.get_or_init(|| 2), 1);
            assert_eq!(cell.set(3), Err(3));
            assert_eq!(cell.get(), Some(&1));
        }

        #[test]
        fn racing_initializers_agree() {
            const THREADS: usize = 8;
            let cell = OnceLock::new();
            let barrier = Barrier::new(THREADS);
            let seen: Vec<usize> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..THREADS)
                    .map(|i| {
                        let (cell, barrier) = (&cell, &barrier);
                        s.spawn(move || {
                            barrier.wait();
                            *cell.get_or_init(|| i)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            assert!(seen.iter().all(|&v| v == seen[0]));
            assert_eq!(cell.get(), Some(&seen[0]));
        }
    }
}
