//! IRQ-safe ticket spinlock for SMP kernel synchronization.
#![expect(
    unsafe_code,
    reason = "Spinlock interior mutability requires UnsafeCell and Send/Sync proofs"
)]

#[cfg(target_arch = "aarch64")]
use crate::arch;
use core::{
    cell::UnsafeCell,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicU32, Ordering},
};

/// A fair ticket spinlock that masks local CPU IRQs while held to prevent
/// interrupt-handler re-entrancy deadlocks.
#[cfg(target_arch = "aarch64")]
pub struct IrqSpinLock<T> {
    next_ticket: AtomicU32,
    now_serving: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: Access to `T` is serialized by the ticket spinlock with Acquire/Release ordering.
#[cfg(target_arch = "aarch64")]
unsafe impl<T: Send> Sync for IrqSpinLock<T> {}
// SAFETY: Moving the lock transfers ownership of `T` safely when `T: Send`.
#[cfg(target_arch = "aarch64")]
unsafe impl<T: Send> Send for IrqSpinLock<T> {}

#[cfg(target_arch = "aarch64")]
impl<T> IrqSpinLock<T> {
    /// Construct a new unlocked spinlock.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self {
            next_ticket: AtomicU32::new(0),
            now_serving: AtomicU32::new(0),
            value: UnsafeCell::new(value),
        }
    }

    /// Mask local IRQs and acquire the spinlock.
    pub fn lock(&self) -> IrqSpinGuard<'_, T> {
        let saved_daif = arch::irq_save_disable();
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        while self.now_serving.load(Ordering::Acquire) != ticket {
            core::hint::spin_loop();
        }
        IrqSpinGuard {
            lock: self,
            saved_daif,
        }
    }

    /// Try to acquire the spinlock without waiting, restoring IRQs if it is busy.
    pub fn try_lock(&self) -> Option<IrqSpinGuard<'_, T>> {
        let saved_daif = arch::irq_save_disable();
        let ticket = self.now_serving.load(Ordering::Acquire);
        if self
            .next_ticket
            .compare_exchange(
                ticket,
                ticket.wrapping_add(1),
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_err()
        {
            arch::irq_restore(saved_daif);
            return None;
        }
        Some(IrqSpinGuard {
            lock: self,
            saved_daif,
        })
    }

    /// Acquire the spinlock and return `(raw_ptr, saved_daif)` for manual lock handoff across
    /// context switches (xv6 scheduler pattern).
    pub fn lock_raw(&self) -> (*mut T, u64) {
        let saved_daif = arch::irq_save_disable();
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        while self.now_serving.load(Ordering::Acquire) != ticket {
            core::hint::spin_loop();
        }
        (self.value.get(), saved_daif)
    }

    /// Release a lock previously acquired with [`Self::lock_raw`] and restore `saved_daif`.
    ///
    /// # Safety
    /// Caller must currently own this spinlock via [`Self::lock_raw`].
    pub unsafe fn unlock_raw(&self, saved_daif: u64) {
        self.now_serving.fetch_add(1, Ordering::Release);
        arch::irq_restore(saved_daif);
    }
}

/// RAII guard holding an [`IrqSpinLock`] and restoring `DAIF` on drop.
#[cfg(target_arch = "aarch64")]
pub struct IrqSpinGuard<'a, T> {
    lock: &'a IrqSpinLock<T>,
    saved_daif: u64,
}

#[cfg(target_arch = "aarch64")]
impl<T> Deref for IrqSpinGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        // SAFETY: The guard holds exclusive ownership of the lock.
        unsafe { &*self.lock.value.get() }
    }
}

#[cfg(target_arch = "aarch64")]
impl<T> DerefMut for IrqSpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: The guard holds exclusive ownership of the lock.
        unsafe { &mut *self.lock.value.get() }
    }
}

#[cfg(target_arch = "aarch64")]
impl<T> Drop for IrqSpinGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.now_serving.fetch_add(1, Ordering::Release);
        arch::irq_restore(self.saved_daif);
    }
}

/// Non-IRQ-disabling ticket spinlock for subsystems never accessed from IRQ handlers
/// (such as DWC2 USB transfers and `smoltcp` network polling).
pub struct SpinLock<T> {
    next_ticket: AtomicU32,
    now_serving: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: Access to `T` is serialized by the ticket spinlock with Acquire/Release ordering.
unsafe impl<T: Send> Sync for SpinLock<T> {}
// SAFETY: Moving the lock transfers ownership of `T` safely when `T: Send`.
unsafe impl<T: Send> Send for SpinLock<T> {}

impl<T> SpinLock<T> {
    /// Construct a new unlocked spinlock.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self {
            next_ticket: AtomicU32::new(0),
            now_serving: AtomicU32::new(0),
            value: UnsafeCell::new(value),
        }
    }

    /// Acquire the spinlock without masking local CPU IRQs.
    pub fn lock(&self) -> SpinGuard<'_, T> {
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        while self.now_serving.load(Ordering::Acquire) != ticket {
            core::hint::spin_loop();
        }
        SpinGuard { lock: self }
    }

    /// Try to acquire the spinlock without blocking.
    pub fn try_lock(&self) -> Option<SpinGuard<'_, T>> {
        let cur = self.now_serving.load(Ordering::Acquire);
        self.next_ticket
            .compare_exchange(
                cur,
                cur.wrapping_add(1),
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .ok()
            .map(|_| SpinGuard { lock: self })
    }
}

/// RAII guard holding a [`SpinLock`].
pub struct SpinGuard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> Deref for SpinGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        // SAFETY: The guard holds exclusive ownership of the lock.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: The guard holds exclusive ownership of the lock.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.now_serving.fetch_add(1, Ordering::Release);
    }
}
