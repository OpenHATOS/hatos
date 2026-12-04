//! Hardware drivers behind clean traits so QEMU and physical Raspberry Pi 3 B share kernel logic.

pub mod audio;
pub mod cdc_ecm;
pub mod cyw43;
pub mod dma;
pub mod dwc2;
pub mod fb;
pub mod gpio;
pub mod hdmi_audio;
pub mod hid;
pub mod i2c;
pub mod irq;
pub mod mailbox;
pub mod mmal;
pub mod pl011;
pub mod rng;
pub mod sdhost;
pub mod sdio;
pub mod smsc95xx;
pub mod spi;
pub mod thermal;
pub mod timer;
pub mod vchiq;
pub mod watchdog;
