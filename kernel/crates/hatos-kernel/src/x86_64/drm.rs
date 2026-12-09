//! Read-only Linux DRM/KMS topology for the active `VirtIO` GPU scanout.
#![expect(
    unsafe_code,
    reason = "copies across validated userspace address ranges"
)]

use kernel_core::abi::errno;

use super::{user::user_buffer, virtio_gpu};

pub(super) const CARD_RDEV: u64 = 226 << 8;
const CRTC: u32 = 1;
const ENCODER: u32 = 2;
const CONNECTOR: u32 = 3;

fn read<const N: usize>(address: u64) -> Result<[u8; N], i64> {
    let source = user_buffer(address, N, false).ok_or(-errno::EFAULT)?;
    // SAFETY: The caller's full input range was validated above.
    Ok(unsafe { source.cast::<[u8; N]>().read_unaligned() })
}

fn write(address: u64, bytes: &[u8]) -> Result<(), i64> {
    let target = user_buffer(address, bytes.len(), true).ok_or(-errno::EFAULT)?;
    // SAFETY: The destination is validated userspace and bytes live in kernel memory.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len()) };
    Ok(())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..][..8].try_into().unwrap())
}

fn fields(bytes: &mut [u8], values: &[u32]) {
    for (field, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        field.copy_from_slice(&value.to_le_bytes());
    }
}

fn mode() -> [u8; 68] {
    let mut mode = [0; 68];
    fields(&mut mode, &[25_175]);
    let timings = [640_u16, 656, 752, 800, 0, 480, 490, 492, 525, 0];
    for (field, timing) in mode[4..24].as_chunks_mut::<2>().0.iter_mut().zip(timings) {
        field.copy_from_slice(&timing.to_le_bytes());
    }
    // Negative H/V sync, driver-provided preferred mode.
    fields(&mut mode[24..], &[60, 0xa, 0x48]);
    mode[36..43].copy_from_slice(b"640x480");
    mode
}

fn resources(address: u64) -> Result<(), i64> {
    let mut args = read::<64>(address)?;
    for (index, id) in [CRTC, CONNECTOR, ENCODER].into_iter().enumerate() {
        if u32_at(&args, 36 + index * 4) != 0 {
            write(u64_at(&args, 8 + index * 8), &id.to_le_bytes())?;
        }
    }
    let width = u32::try_from(virtio_gpu::WIDTH).unwrap();
    let height = u32::try_from(virtio_gpu::HEIGHT).unwrap();
    fields(&mut args[32..], &[0, 1, 1, 1, width, width, height, height]);
    write(address, &args)
}

fn connector(address: u64) -> Result<(), i64> {
    let mut args = read::<80>(address)?;
    if u32_at(&args, 48) != CONNECTOR {
        return Err(-errno::ENOENT);
    }
    let connected = virtio_gpu::connected().ok_or(-errno::EIO)?;
    if connected && u32_at(&args, 32) != 0 {
        write(u64_at(&args, 8), &mode())?;
    }
    if u32_at(&args, 40) != 0 {
        write(u64_at(&args, 0), &ENCODER.to_le_bytes())?;
    }
    // Virtual connector with unknown physical size and subpixel order.
    fields(
        &mut args[32..],
        &[
            u32::from(connected),
            0,
            1,
            ENCODER,
            CONNECTOR,
            15,
            1,
            if connected { 1 } else { 2 },
            0,
            0,
            1,
            0,
        ],
    );
    write(address, &args)
}

fn version(address: u64) -> Result<(), i64> {
    let mut args = read::<64>(address)?;
    fields(&mut args, &[1, 0, 0, 0]);
    for (offset, value) in [
        (16, &b"hatos"[..]),
        (32, &b""[..]),
        (48, &b"HATOS VirtIO GPU"[..]),
    ] {
        let length = u64_at(&args, offset).min(value.len() as u64);
        if length != 0 {
            write(
                u64_at(&args, offset + 8),
                &value[..usize::try_from(length).unwrap()],
            )?;
        }
        args[offset..][..8].copy_from_slice(&(value.len() as u64).to_le_bytes());
    }
    write(address, &args)
}

pub(super) fn ioctl(request: u32, address: u64) -> Result<(), i64> {
    match request {
        0xc040_6400 => version(address),
        0xc040_64a0 => resources(address),
        0xc068_64a1 => {
            let mut args = read::<104>(address)?;
            if u32_at(&args, 12) != CRTC {
                return Err(-errno::ENOENT);
            }
            fields(&mut args[8..36], &[0, CRTC, 0, 0, 0, 0, 1]);
            args[36..].copy_from_slice(&mode());
            write(address, &args)
        }
        0xc014_64a6 => {
            let mut args = read::<20>(address)?;
            if u32_at(&args, 0) != ENCODER {
                return Err(-errno::ENOENT);
            }
            fields(&mut args, &[ENCODER, 5, CRTC, 1, 0]);
            write(address, &args)
        }
        0xc050_64a7 => connector(address),
        _ => Err(-errno::ENOTTY),
    }
}
