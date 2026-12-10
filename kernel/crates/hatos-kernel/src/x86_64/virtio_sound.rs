//! Boot-time PCM capability query for modern `VirtIO` sound.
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

#[repr(C, align(4096))]
struct ControlQueue {
    descriptors: [Descriptor; 2],
    available: Available,
    used: Used,
    request: [u32; 4],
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
    request: [0x0100, 0, 1, 32],
    response: [0; 9],
};

/// Query PCM stream zero once at boot through the sound control queue.
/// The caller owns the mapped register regions and has enabled PCI DMA.
pub(super) unsafe fn report_pcm(transport: &VirtioTransport, common: u64, notify: u64) {
    let queue = addr_of_mut!(QUEUE);
    if queue.addr() + size_of::<ControlQueue>() > super::user::USER_BASE {
        return;
    }
    // SAFETY: The queue is dedicated identity-mapped RAM and only initialized
    // here. The response is read after the device publishes the completion.
    let Some([direction, min_channels, max_channels, ..]) =
        (unsafe { query(transport, common, notify, queue) })
    else {
        return;
    };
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
}

unsafe fn query(
    transport: &VirtioTransport,
    common: u64,
    notify: u64,
    queue: *mut ControlQueue,
) -> Option<[u8; 4]> {
    // SAFETY: report_pcm owns the queue and guarantees accessible MMIO.
    unsafe {
        let descriptors = addr_of_mut!((*queue).descriptors);
        let available = addr_of_mut!((*queue).available);
        let used = addr_of_mut!((*queue).used);
        descriptors.write([
            Descriptor {
                address: addr_of_mut!((*queue).request) as u64,
                length: 16,
                flags: 1,
                next: 1,
            },
            Descriptor {
                address: addr_of_mut!((*queue).response) as u64,
                length: 36,
                flags: 2,
                next: 0,
            },
        ]);
        let doorbell = virtio_mmio::configure(
            common,
            notify,
            transport.notify.length,
            transport.notify_multiplier,
            [descriptors as u64, available as u64, used as u64],
        )?;
        fence(Ordering::Release);
        write_volatile(addr_of_mut!((*available).index), 1);
        fence(Ordering::SeqCst);
        write_volatile(doorbell as *mut u16, 0);
        let complete = virtio_mmio::wait(|| read_volatile(addr_of_mut!((*used).index)) == 1);
        fence(Ordering::Acquire);
        let result = (complete
            && read_volatile(addr_of_mut!((*used).entries[0][0])) == 0
            && read_volatile(addr_of_mut!((*used).entries[0][1])) == 36
            && read_volatile(addr_of_mut!((*queue).response[0])) == 0x8000)
            .then(|| read_volatile(addr_of_mut!((*queue).response[7])).to_le_bytes());
        // This probe makes no further requests. The queue has static
        // storage even if the device fails to acknowledge the reset.
        write_volatile((common + 20) as *mut u8, 0);
        result
    }
}
