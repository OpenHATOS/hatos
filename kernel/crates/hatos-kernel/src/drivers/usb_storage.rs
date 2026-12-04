//! USB Mass Storage Bulk-Only Transport (`BBB` / SCSI-10) block driver (`/dev/sda` + `/proc/usb`).

use crate::{drivers::dwc2, kprintln, sync::SpinLock};
use alloc::{format, string::String, vec};
use core::{
    fmt::Write as _,
    sync::atomic::{AtomicBool, Ordering},
};
use kernel_core::{
    abi::errno,
    usb_class::{
        cdb_inquiry, cdb_read_10, cdb_read_capacity_10, cdb_write_10, encode_cbw, parse_csw,
        parse_read_capacity_10,
    },
};

struct MscState {
    dev_addr: u8,
    speed: u8,
    bulk_in_ep: u8,
    bulk_in_mps: u16,
    bulk_out_ep: u8,
    bulk_out_mps: u16,
    toggle_in: u8,
    toggle_out: u8,
    next_tag: u32,
    block_count: u32,
    block_size: u32,
    vendor: [u8; 8],
    product: [u8; 16],
}

static READY: AtomicBool = AtomicBool::new(false);
static MSC: SpinLock<Option<MscState>> = SpinLock::new(None);

fn scsi_xfer(
    st: &mut MscState,
    cdb: &[u8],
    data_in: Option<&mut [u8]>,
    data_out: Option<&[u8]>,
) -> Result<usize, i64> {
    let tag = st.next_tag;
    st.next_tag = st.next_tag.wrapping_add(1).max(1);
    let (dir_in, xfer_len) = if let Some(ref dst) = data_in {
        (true, u32::try_from(dst.len()).map_err(|_| -errno::EINVAL)?)
    } else if let Some(src) = data_out {
        (false, u32::try_from(src.len()).map_err(|_| -errno::EINVAL)?)
    } else {
        (true, 0)
    };
    let cbw = encode_cbw(tag, xfer_len, dir_in, 0, cdb);
    dwc2::bulk_out(
        st.dev_addr,
        st.bulk_out_ep,
        st.bulk_out_mps,
        st.speed,
        &mut st.toggle_out,
        &cbw,
    )
    .map_err(|_| -errno::EIO)?;

    let mut transferred = 0usize;
    if let Some(dst) = data_in {
        while transferred < dst.len() {
            let chunk = (dst.len() - transferred).min(1536);
            let n = dwc2::bulk_in_poll(
                st.dev_addr,
                st.bulk_in_ep,
                st.bulk_in_mps,
                st.speed,
                &mut st.toggle_in,
                &mut dst[transferred..transferred + chunk],
                250_000,
            )
            .map_err(|_| -errno::EIO)?;
            if n == 0 {
                return Err(-errno::EIO);
            }
            transferred += n;
        }
    } else if let Some(src) = data_out {
        while transferred < src.len() {
            let chunk = (src.len() - transferred).min(1536);
            let n = dwc2::bulk_out(
                st.dev_addr,
                st.bulk_out_ep,
                st.bulk_out_mps,
                st.speed,
                &mut st.toggle_out,
                &src[transferred..transferred + chunk],
            )
            .map_err(|_| -errno::EIO)?;
            if n == 0 {
                return Err(-errno::EIO);
            }
            transferred += n;
        }
    }

    let mut csw_buf = [0u8; 13];
    let n = dwc2::bulk_in_poll(
        st.dev_addr,
        st.bulk_in_ep,
        st.bulk_in_mps,
        st.speed,
        &mut st.toggle_in,
        &mut csw_buf,
        250_000,
    )
    .map_err(|_| -errno::EIO)?;
    if n < 13 {
        return Err(-errno::EIO);
    }
    let csw = parse_csw(&csw_buf[..n]).ok_or(-errno::EIO)?;
    if csw.tag != tag || csw.status != 0 {
        return Err(-errno::EIO);
    }
    Ok(transferred)
}

/// Probe enumerated DWC2 devices for a USB Mass Storage (`BBB`) drive.
pub fn init() {
    if !dwc2::is_ready() {
        return;
    }
    let Some(dev) = dwc2::devices()
        .into_iter()
        .find(|d| d.has_msc && d.bulk_in_ep != 0 && d.bulk_out_ep != 0)
    else {
        return;
    };

    let mut st = MscState {
        dev_addr: dev.address,
        speed: dev.speed,
        bulk_in_ep: dev.bulk_in_ep,
        bulk_in_mps: dev.bulk_in_mps,
        bulk_out_ep: dev.bulk_out_ep,
        bulk_out_mps: dev.bulk_out_mps,
        toggle_in: dwc2::PID_DATA0,
        toggle_out: dwc2::PID_DATA0,
        next_tag: 1,
        block_count: 0,
        block_size: 512,
        vendor: *b"HATOS   ",
        product: *b"USB-Storage     ",
    };

    let mut inq = [0u8; 36];
    if scsi_xfer(&mut st, &cdb_inquiry(36), Some(&mut inq), None).is_ok() {
        st.vendor.copy_from_slice(&inq[8..16]);
        st.product.copy_from_slice(&inq[16..32]);
    }
    let mut cap = [0u8; 8];
    if scsi_xfer(&mut st, &cdb_read_capacity_10(), Some(&mut cap), None).is_err() {
        return;
    }
    let Some((blocks, blk_sz)) = parse_read_capacity_10(&cap) else {
        return;
    };
    st.block_count = blocks;
    st.block_size = blk_sz;
    *MSC.lock() = Some(st);
    READY.store(true, Ordering::Release);
    kprintln!(
        "usb-storage: /dev/sda ready (addr={} blocks={} block_size={})",
        dev.address,
        blocks,
        blk_sz
    );
}

/// Return `true` when `/dev/sda` is available.
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Total capacity in bytes of the attached USB Mass Storage block device.
#[must_use]
pub fn size_bytes() -> u64 {
    let guard = MSC.lock();
    guard
        .as_ref()
        .map_or(0, |s| u64::from(s.block_count) * u64::from(s.block_size))
}

/// Read bytes starting at byte `offset` from `/dev/sda`.
///
/// # Errors
/// Returns `-ENODEV` if absent or `-EIO` on USB/SCSI error.
pub fn read_at(offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    if dst.is_empty() {
        return Ok(0);
    }
    let mut guard = MSC.lock();
    let st = guard.as_mut().ok_or(-errno::ENODEV)?;
    let blk_sz = st.block_size as usize;
    let total =
        usize::try_from(u64::from(st.block_count) * u64::from(st.block_size)).unwrap_or(usize::MAX);
    if offset >= total {
        return Ok(0);
    }
    let want = dst.len().min(total - offset);
    let mut sec = vec![0u8; blk_sz];
    let mut done = 0usize;
    while done < want {
        let cur = offset + done;
        let lba = u32::try_from(cur / blk_sz).map_err(|_| -errno::EINVAL)?;
        let in_sec = cur % blk_sz;
        let take = (blk_sz - in_sec).min(want - done);
        scsi_xfer(st, &cdb_read_10(lba, 1), Some(&mut sec), None)?;
        dst[done..done + take].copy_from_slice(&sec[in_sec..in_sec + take]);
        done += take;
    }
    Ok(done)
}

/// Write bytes starting at byte `offset` to `/dev/sda`.
///
/// # Errors
/// Returns `-ENODEV` if absent or `-EIO` on USB/SCSI error.
pub fn write_at(offset: usize, src: &[u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    if src.is_empty() {
        return Ok(0);
    }
    let mut guard = MSC.lock();
    let st = guard.as_mut().ok_or(-errno::ENODEV)?;
    let blk_sz = st.block_size as usize;
    let total =
        usize::try_from(u64::from(st.block_count) * u64::from(st.block_size)).unwrap_or(usize::MAX);
    if offset >= total {
        return Err(-errno::ENOSPC);
    }
    let want = src.len().min(total - offset);
    let mut sec = vec![0u8; blk_sz];
    let mut done = 0usize;
    while done < want {
        let cur = offset + done;
        let lba = u32::try_from(cur / blk_sz).map_err(|_| -errno::EINVAL)?;
        let in_sec = cur % blk_sz;
        let put = (blk_sz - in_sec).min(want - done);
        if in_sec != 0 || put < blk_sz {
            scsi_xfer(st, &cdb_read_10(lba, 1), Some(&mut sec), None)?;
        }
        sec[in_sec..in_sec + put].copy_from_slice(&src[done..done + put]);
        scsi_xfer(st, &cdb_write_10(lba, 1), None, Some(&sec))?;
        done += put;
    }
    Ok(done)
}

/// Format `/proc/usb` enumerating DWC2 controller status, discovered USB devices, and MSC state.
#[must_use]
pub fn usb_status_text() -> String {
    let devs = dwc2::devices();
    let mut out = format!("dwc2_ready={} devices={}\n", dwc2::is_ready(), devs.len());
    for d in &devs {
        let _ = writeln!(
            out,
            "dev addr={} id={:04x}:{:04x} class={:#04x} speed={} msc={} uac={} hid_ifaces={}",
            d.address,
            d.vendor_id,
            d.product_id,
            d.class,
            d.speed,
            d.has_msc,
            d.has_uac,
            d.hid_interfaces.iter().flatten().count(),
        );
    }
    let guard = MSC.lock();
    if let Some(st) = guard.as_ref() {
        let _ = writeln!(
            out,
            "sda ready=true blocks={} block_size={} bytes={}",
            st.block_count,
            st.block_size,
            u64::from(st.block_count) * u64::from(st.block_size),
        );
    } else {
        let _ = writeln!(out, "sda ready=false");
    }
    out
}
