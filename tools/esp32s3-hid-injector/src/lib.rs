//! Host-testable logic for the ESP32-S3 HID injector.
#![cfg_attr(not(test), no_std)]

pub mod descriptors;
pub mod engine;
pub mod keymap;
pub mod line;
pub mod protocol;
pub mod report;
pub mod usbstate;
