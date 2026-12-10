//! Boot-time PCM control probe for modern `VirtIO` sound.
#![expect(unsafe_code, reason = "PCI register access and static VirtIO DMA")]

use core::{
    mem::size_of,
    ptr::{addr_of_mut, read_volatile, write_volatile},
    sync::atomic::{Ordering, fence},
};

use super::{
    pci::VirtioTransport,
    virtio_mmio::{self, Available, Descriptor, Used},
};

const PCM_INFO: u32 = 0x0100;
const PCM_SET_PARAMS: u32 = 0x0101;
const PCM_PREPARE: u32 = 0x0102;
const PCM_RELEASE: u32 = 0x0103;
const STATUS_OK: u32 = 0x8000;
const S16: u8 = 5;
const RATE_48000: u8 = 7;
const CHANNELS: u8 = 2;
const PERIOD_BYTES: u32 = 4096;

#[repr(C, align(4096))]
struct ControlQueue {
    descriptors: [Descriptor; 2],
    available: Available,
    used: Used,
    request: [u32; 6],
    response: [u32; 9],
}

static mut QUEUE: ControlQueue = ControlQueue {
    descriptors: [Descriptor {
        address: 0,
        length: 0,
        flags: 0,
        next: 0,
    }; 2],
    available: Available {
        flags: 1,
        index: 0,
        entries: [0; 2],
    },
    used: Used {
        flags: 0,
        index: 0,
        entries: [[0; 2]; 2],
    },
    request: [0; 6],
    response: [0; 9],
};

/// Probe the playback control sequence for PCM stream zero once at boot.
/// The caller owns the mapped register regions and has enabled PCI DMA.
pub(super) unsafe fn report_pcm(transport: &VirtioTransport, common: u64, notify: u64) {
    let queue = addr_of_mut!(QUEUE);
    if queue.addr() + size_of::<ControlQueue>() > super::user::USER_BASE {
        return;
    }
    // SAFETY: The queue is dedicated identity-mapped RAM and only initialized here.
    unsafe {
        let doorbell = virtio_mmio::configure(
            common,
            notify,
            transport.notify.length,
            transport.notify_multiplier,
            [
                addr_of_mut!((*queue).descriptors) as u64,
                addr_of_mut!((*queue).available) as u64,
                addr_of_mut!((*queue).used) as u64,
            ],
        );
        if let Some(doorbell) = doorbell {
            probe(queue, doorbell);
        }
        // Reset before leaving the boot probe, including after a timeout.
        // The buffers remain reserved even if the device does not reset.
        write_volatile((common + 20) as *mut u8, 0);
    }
}

unsafe fn probe(queue: *mut ControlQueue, doorbell: u64) {
    // SAFETY: report_pcm configured this static queue. Only one request is
    // outstanding; a failure stops submission before any DMA buffer reuse.
    unsafe {
        let Some(info) = submit(queue, doorbell, 1, &[PCM_INFO, 0, 1, 32], 36) else {
            return;
        };
        let [direction, min_channels, max_channels, _] = info[7].to_le_bytes();
        if direction > 1 || min_channels == 0 || min_channels > max_channels {
            return;
        }
        super::serial("HATOS x86 VirtIO sound PCM 0: direction=");
        super::serial_hex(u64::from(direction));
        super::serial(" channels min=");
        super::serial_hex(u64::from(min_channels));
        super::serial(" max=");
        super::serial_hex(u64::from(max_channels));
        super::serial("\r\n");

        if direction != 0
            || !(min_channels..=max_channels).contains(&CHANNELS)
            || info[3] & (1 << S16) == 0
            || info[5] & (1 << RATE_48000) == 0
        {
            return;
        }
        let format = u32::from_le_bytes([CHANNELS, S16, RATE_48000, 0]);
        let params = [PCM_SET_PARAMS, 0, 4 * PERIOD_BYTES, PERIOD_BYTES, 0, format];
        let commands: [&[u32]; 3] = [&params, &[PCM_PREPARE, 0], &[PCM_RELEASE, 0]];
        for (sequence, request) in (2..).zip(commands) {
            if submit(queue, doorbell, sequence, request, 4).is_none() {
                super::serial("HATOS x86 VirtIO sound PCM control failed: ");
                super::serial_hex(u64::from(request[0]));
                super::serial("\r\n");
                return;
            }
        }
        super::serial(
            "HATOS x86 VirtIO sound PCM 0: prepared and released stereo S16 at 48000 Hz\r\n",
        );
    }
}

unsafe fn submit(
    queue: *mut ControlQueue,
    doorbell: u64,
    sequence: u16,
    request: &[u32],
    response_bytes: u32,
) -> Option<[u32; 9]> {
    // SAFETY: The caller guarantees sole use of the configured queue and
    // stops submissions on failure. The host only writes the response and
    // used ring, which are read after ownership returns to the driver.
    unsafe {
        let descriptors = addr_of_mut!((*queue).descriptors);
        let available = addr_of_mut!((*queue).available);
        let used = addr_of_mut!((*queue).used);
        let mut packet = [0; 6];
        packet.get_mut(..request.len())?.copy_from_slice(request);
        addr_of_mut!((*queue).request).write(packet);
        addr_of_mut!((*queue).response).write([0; 9]);
        descriptors.write([
            Descriptor {
                address: addr_of_mut!((*queue).request) as u64,
                length: u32::try_from(size_of_val(request)).ok()?,
                flags: 1,
                next: 1,
            },
            Descriptor {
                address: addr_of_mut!((*queue).response) as u64,
                length: response_bytes,
                flags: 2,
                next: 0,
            },
        ]);
        let slot = usize::from(sequence.wrapping_sub(1) % virtio_mmio::QUEUE_SIZE);
        write_volatile(addr_of_mut!((*available).entries[slot]), 0);
        fence(Ordering::Release);
        write_volatile(addr_of_mut!((*available).index), sequence);
        fence(Ordering::SeqCst);
        write_volatile(doorbell as *mut u16, 0);
        if !virtio_mmio::wait(|| read_volatile(addr_of_mut!((*used).index)) == sequence) {
            return None;
        }
        fence(Ordering::Acquire);
        if read_volatile(addr_of_mut!((*used).entries[slot])) != [0, response_bytes] {
            return None;
        }
        let response = read_volatile(addr_of_mut!((*queue).response));
        (response[0] == STATUS_OK).then_some(response)
    }
}
