//! USB Audio Class 1.0 (`UAC1`) output driver (`/dev/audio-usb`).

use crate::{
    drivers::dwc2::{self, PID_DATA0, SetupPacket},
    kprintln,
    sync::SpinLock,
};
use alloc::{format, string::String};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel_core::abi::errno;

struct UacState {
    dev_addr: u8,
    speed: u8,
    iface: u8,
    alt: u8,
    ep_out: u8,
    mps: u16,
    toggle: u8,
}

static READY: AtomicBool = AtomicBool::new(false);
static BYTES_OUT: AtomicU64 = AtomicU64::new(0);
static UAC: SpinLock<Option<UacState>> = SpinLock::new(None);

/// Probe enumerated DWC2 devices for a USB Audio Class 1.0 `AudioStreaming` interface.
pub fn init() {
    if !dwc2::is_ready() {
        return;
    }
    let Some(dev) = dwc2::devices()
        .into_iter()
        .find(|d| d.has_uac && d.uac_ep != 0)
    else {
        return;
    };

    if dwc2::control_transfer(
        dev.address,
        dev.ep0_mps,
        dev.speed,
        SetupPacket {
            request_type: 0x01, // Host-to-device, Standard, Interface
            request: 0x0b,      // SET_INTERFACE
            value: u16::from(dev.uac_alt),
            index: u16::from(dev.uac_iface),
            length: 0,
        },
        None,
    )
    .is_err()
    {
        return;
    }

    *UAC.lock() = Some(UacState {
        dev_addr: dev.address,
        speed: dev.speed,
        iface: dev.uac_iface,
        alt: dev.uac_alt,
        ep_out: dev.uac_ep,
        mps: dev.uac_mps,
        toggle: PID_DATA0,
    });
    READY.store(true, Ordering::Release);
    kprintln!(
        "usb-audio: /dev/audio-usb ready (addr={} iface={} alt={} ep={} mps={})",
        dev.address,
        dev.uac_iface,
        dev.uac_alt,
        dev.uac_ep,
        dev.uac_mps
    );
}

/// Return `true` when `/dev/audio-usb` is available.
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Write PCM frames to the attached UAC1 OUT endpoint.
///
/// # Errors
/// Returns `-ENODEV` when no USB audio device is active or `-EIO` on transfer error.
pub fn write_pcm(src: &[u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    if src.is_empty() {
        return Ok(0);
    }
    let mut guard = UAC.lock();
    let st = guard.as_mut().ok_or(-errno::ENODEV)?;
    let max_pkt = usize::from(st.mps).clamp(1, 1536);
    let mut sent = 0usize;
    while sent < src.len() {
        let chunk = (src.len() - sent).min(max_pkt);
        let n = dwc2::bulk_out(
            st.dev_addr,
            st.ep_out,
            st.mps,
            st.speed,
            &mut st.toggle,
            &src[sent..sent + chunk],
        )
        .map_err(|_| -errno::EIO)?;
        if n == 0 {
            return Err(-errno::EIO);
        }
        sent += n;
    }
    BYTES_OUT.fetch_add(sent as u64, Ordering::Relaxed);
    Ok(sent)
}

/// Format single-line USB audio status appended to `/proc/audio`.
#[must_use]
pub fn status_text() -> String {
    let guard = UAC.lock();
    if let Some(st) = guard.as_ref() {
        format!(
            "usb_audio ready=true addr={} iface={} alt={} ep={} mps={} tx_bytes={}",
            st.dev_addr,
            st.iface,
            st.alt,
            st.ep_out,
            st.mps,
            BYTES_OUT.load(Ordering::Relaxed),
        )
    } else {
        format!(
            "usb_audio ready=false tx_bytes={}",
            BYTES_OUT.load(Ordering::Relaxed)
        )
    }
}
