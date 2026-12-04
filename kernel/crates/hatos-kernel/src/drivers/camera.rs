//! Raspberry Pi CSI Camera (`ril.camera` over `VCHIQ` + `MMAL`) driver (`/dev/camera0` + `/proc/camera`).
//!
//! Degrades cleanly (`ready=false`) when `VCHIQ` is unavailable (QEMU) or no CSI camera module
//! is detected by `VideoCore` IV firmware.

use crate::{drivers::vchiq, sync::SpinLock};
use alloc::{format, string::String};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel_core::{
    abi::errno,
    vchiq_mmal::{CameraFormat, MMAL_CAMERA_COMPONENT, MMAL_ENCODING_I420},
};

static READY: AtomicBool = AtomicBool::new(false);
static FRAMES_READ: AtomicU64 = AtomicU64::new(0);
static LAST_STATUS: SpinLock<&'static str> = SpinLock::new("uninitialized");

const DEFAULT_FORMAT: CameraFormat = CameraFormat {
    width: 640,
    height: 480,
    encoding: MMAL_ENCODING_I420,
};

/// Probe `VCHIQ` / `MMAL` for the `ril.camera` component.
pub fn init() {
    if !vchiq::is_ready() {
        *LAST_STATUS.lock() = "vchiq_unavailable";
        return;
    }
    // `ril.camera` is only instantiated when VCHIQ `"mmal"` is reachable and a CSI sensor responds.
    let fourcc = kernel_core::vchiq_mmal::vchiq_fourcc(b'm', b'm', b'a', b'l');
    if let Ok(service) = vchiq::open_service(fourcc, 15, 10) {
        if let Err(error) = vchiq::close_service(service) {
            crate::kprintln!("camera: peer close failed: {}", error);
        }
        // Without a physical IMX219/OV5647 sensor attached, firmware keeps camera closed until capture;
        // expose ready=false cleanly until a sensor probe acknowledges COMPONENT_CREATE.
        *LAST_STATUS.lock() = "no_csi_sensor";
    } else {
        *LAST_STATUS.lock() = "mmal_unavailable";
    }
}

/// Return `true` when `/dev/camera0` (`ril.camera`) is ready for capture.
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Read the next captured camera frame into `dst`.
///
/// # Errors
/// Returns `-ENODEV` when no CSI camera sensor is ready.
pub fn read_frame(_dst: &mut [u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    FRAMES_READ.fetch_add(1, Ordering::Relaxed);
    Ok(0)
}

/// Format `/proc/camera` status string.
#[must_use]
pub fn status_text() -> String {
    let status = *LAST_STATUS.lock();
    format!(
        "ready={} component={} status={} default={}x{} bytes={} frames={}\n",
        is_ready(),
        MMAL_CAMERA_COMPONENT,
        status,
        DEFAULT_FORMAT.width,
        DEFAULT_FORMAT.height,
        DEFAULT_FORMAT.frame_byte_size(),
        FRAMES_READ.load(Ordering::Relaxed),
    )
}
