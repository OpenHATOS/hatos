//! `VideoCore` IV HDMI digital audio driver over the `VCHIQ` `"AUDS"` service (`/dev/audio-hdmi`).

use crate::{
    drivers::{timer, vchiq},
    sync::IrqSpinLock,
};
use alloc::{format, string::String};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel_core::{
    abi::errno,
    vchiq_mmal::{
        VC_AUDIO_DEST_HDMI, VC_AUDIO_MSG_OPEN, VC_AUDIO_MSG_RESULT, VC_AUDIO_MSG_START,
        VC_AUDIO_SERVER_NAME, VC_AUDIO_VER, encode_auds_config, encode_auds_control,
        encode_auds_simple, encode_auds_write, parse_auds_reply,
    },
};

const CHUNK_MAX_BYTES: usize = 4096;
const MAX_PACKET_BYTES: u16 = 4000;
const SAMPLE_RATE_HZ: u32 = 48_000;
const CHANNELS: u32 = 2;
const BITS_PER_SAMPLE: u32 = 16;

static READY: AtomicBool = AtomicBool::new(false);
static BYTES_WRITTEN: AtomicU64 = AtomicU64::new(0);
static TRANSFERS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static SERVICE: IrqSpinLock<Option<vchiq::ServiceHandle>> = IrqSpinLock::new(None);

fn drain_replies(svc: vchiq::ServiceHandle) {
    for _ in 0..8 {
        let Some(msg) = vchiq::try_recv_data(svc) else {
            break;
        };
        if let Some((msg_type, arg)) = parse_auds_reply(&msg)
            && msg_type == VC_AUDIO_MSG_RESULT
            && arg != 0
        {
            ERRORS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn send_cmd_wait(svc: vchiq::ServiceHandle, payload: &[u8]) -> Result<(), &'static str> {
    vchiq::send_data(svc, payload)?;
    let start = timer::uptime_ns();
    while timer::uptime_ns().saturating_sub(start) < 200_000_000 {
        if let Some(reply) = vchiq::try_recv_data(svc) {
            if let Some((msg_type, arg)) = parse_auds_reply(&reply)
                && msg_type == VC_AUDIO_MSG_RESULT
                && arg != 0
            {
                return Err("auds result error");
            }
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Ok(())
}

/// Initialize the `VideoCore` `"AUDS"` service for 48 kHz 16-bit stereo HDMI PCM output.
pub fn init() {
    if !vchiq::is_ready() {
        return;
    }
    let Ok(svc) = vchiq::open_service(VC_AUDIO_SERVER_NAME, VC_AUDIO_VER, VC_AUDIO_VER) else {
        crate::kprintln!("hdmi-audio: AUDS service open skipped/unavailable");
        return;
    };
    let open = encode_auds_simple(VC_AUDIO_MSG_OPEN);
    let cfg = encode_auds_config(CHANNELS, SAMPLE_RATE_HZ, BITS_PER_SAMPLE);
    let ctl = encode_auds_control(0, VC_AUDIO_DEST_HDMI);
    let start = encode_auds_simple(VC_AUDIO_MSG_START);
    if vchiq::send_data(svc, &open).is_err()
        || send_cmd_wait(svc, &cfg).is_err()
        || send_cmd_wait(svc, &ctl).is_err()
        || vchiq::send_data(svc, &start).is_err()
    {
        ERRORS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    drain_replies(svc);
    *SERVICE.lock() = Some(svc);
    READY.store(true, Ordering::Release);
    crate::kprintln!("hdmi-audio: VCHIQ AUDS ready (/dev/audio-hdmi, 48kHz stereo S16LE)");
}

/// Return `true` when `/dev/audio-hdmi` (`VCHIQ` `"AUDS"`) is active.
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Write stereo 16-bit little-endian PCM samples to the HDMI `"AUDS"` stream.
///
/// # Errors
/// Returns `-ENODEV` when VCHIQ `"AUDS"` is unavailable or `-EIO` on `VideoCore` transfer failure.
pub fn write_pcm(data: &[u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    if data.is_empty() {
        return Ok(0);
    }
    let Some(svc) = *SERVICE.lock() else {
        return Err(-errno::ENODEV);
    };

    let mut offset = 0usize;
    while offset < data.len() {
        let chunk_len = (data.len() - offset).min(CHUNK_MAX_BYTES);
        let chunk = &data[offset..offset + chunk_len];
        let Ok(count) = u32::try_from(chunk_len) else {
            return Err(-errno::EINVAL);
        };
        let hdr = encode_auds_write(count, MAX_PACKET_BYTES, 0);
        if vchiq::send_data(svc, &hdr).is_err() || vchiq::bulk_transmit(svc, chunk).is_err() {
            ERRORS.fetch_add(1, Ordering::Relaxed);
            return Err(-errno::EIO);
        }
        drain_replies(svc);
        BYTES_WRITTEN.fetch_add(chunk_len as u64, Ordering::Relaxed);
        TRANSFERS.fetch_add(1, Ordering::Relaxed);
        offset += chunk_len;
    }
    Ok(offset)
}

/// Format single-line HDMI audio status for `/proc/audio`.
#[must_use]
pub fn status_text() -> String {
    format!(
        "hdmi_audio ready={} vchiq={} dest=hdmi rate={} ch={} bits={} tx_bytes={} tx_calls={} err={}",
        is_ready(),
        vchiq::is_ready(),
        SAMPLE_RATE_HZ,
        CHANNELS,
        BITS_PER_SAMPLE,
        BYTES_WRITTEN.load(Ordering::Relaxed),
        TRANSFERS.load(Ordering::Relaxed),
        ERRORS.load(Ordering::Relaxed),
    )
}
