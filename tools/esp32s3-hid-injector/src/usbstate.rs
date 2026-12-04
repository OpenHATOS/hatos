//! USB device state as seen by the host, shared between the USB task and the
//! command loop.

use core::sync::atomic::{AtomicU8, Ordering};

const CONFIGURED: u8 = 1;
const SUSPENDED: u8 = 2;

/// Lock-free USB state flags.
#[derive(Debug, Default)]
pub struct UsbState {
    flags: AtomicU8,
}

impl UsbState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            flags: AtomicU8::new(0),
        }
    }

    /// The host reset the bus. embassy-usb clears its own suspend state on reset
    /// without reporting a resume, so clear both flags here.
    pub fn on_reset(&self) {
        self.flags.store(0, Ordering::Relaxed);
    }

    /// `SET_CONFIGURATION` arrived. A configuring host is awake, so a configured
    /// device is never suspended.
    pub fn on_configured(&self, configured: bool) {
        if configured {
            self.flags.store(CONFIGURED, Ordering::Relaxed);
        } else {
            self.flags.fetch_and(!CONFIGURED, Ordering::Relaxed);
        }
    }

    pub fn on_suspended(&self, suspended: bool) {
        if suspended {
            self.flags.fetch_or(SUSPENDED, Ordering::Relaxed);
        } else {
            self.flags.fetch_and(!SUSPENDED, Ordering::Relaxed);
        }
    }

    /// True when the host has configured the device and it is not suspended.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.flags.load(Ordering::Relaxed) == CONFIGURED
    }

    /// The `STATUS` reply line.
    #[must_use]
    pub fn status(&self) -> &'static str {
        let f = self.flags.load(Ordering::Relaxed);
        if f & SUSPENDED != 0 {
            "STATUS usb=suspended"
        } else if f & CONFIGURED != 0 {
            "STATUS usb=configured"
        } else {
            "STATUS usb=unconfigured"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_unconfigured() {
        let s = UsbState::new();
        assert!(!s.ready());
        assert_eq!(s.status(), "STATUS usb=unconfigured");
    }

    #[test]
    fn configured_is_ready() {
        let s = UsbState::new();
        s.on_configured(true);
        assert!(s.ready());
        assert_eq!(s.status(), "STATUS usb=configured");
    }

    #[test]
    fn suspend_after_boot_does_not_stick_after_host_attaches() {
        // Injector powered before the host: idle bus reports suspend. The host then
        // resets the bus and configures the device; embassy-usb does not report a
        // resume in that case.
        let s = UsbState::new();
        s.on_suspended(true);
        s.on_reset();
        s.on_configured(true);
        assert!(s.ready());
    }

    #[test]
    fn configuring_clears_a_stale_suspend_even_without_a_reset() {
        let s = UsbState::new();
        s.on_suspended(true);
        s.on_configured(true);
        assert!(s.ready());
    }

    #[test]
    fn real_suspend_and_resume() {
        let s = UsbState::new();
        s.on_configured(true);
        s.on_suspended(true);
        assert!(!s.ready());
        assert_eq!(s.status(), "STATUS usb=suspended");
        s.on_suspended(false);
        assert!(s.ready());
    }

    #[test]
    fn reset_and_deconfigure_clear_ready() {
        let s = UsbState::new();
        s.on_configured(true);
        s.on_reset();
        assert!(!s.ready());
        s.on_configured(true);
        s.on_configured(false);
        assert!(!s.ready());
    }
}
