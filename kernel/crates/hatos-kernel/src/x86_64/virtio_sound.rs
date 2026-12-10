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
const PCM_START: u32 = 0x0104;
const PCM_STOP: u32 = 0x0105;
const TX_QUEUE: u16 = 2;
const TONE_PERIODS: u16 = 8;
const DRAIN_PERIODS: u16 = 2;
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

#[repr(C)]
struct TestPeriod {
    stream: u32,
    samples: [i16; PERIOD_BYTES as usize / 2],
}

const fn test_samples() -> [i16; PERIOD_BYTES as usize / 2] {
    let mut samples = [0; PERIOD_BYTES as usize / 2];
    let mut index = 0;
    while index < samples.len() {
        // A 750 Hz square wave at 48 kHz, identical on both channels.
        samples[index] = if index / 2 % 64 < 32 { 4096 } else { -4096 };
        index += 1;
    }
    samples
}

#[repr(C, align(4096))]
struct TxQueue {
    descriptors: [Descriptor; 2],
    available: Available,
    used: Used,
    tone: TestPeriod,
    silence: TestPeriod,
    status: [u32; 2],
}

static mut TX: TxQueue = TxQueue {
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
    tone: TestPeriod {
        stream: 0,
        samples: test_samples(),
    },
    silence: TestPeriod {
        stream: 0,
        samples: [0; PERIOD_BYTES as usize / 2],
    },
    status: [0; 2],
};

/// Probe the playback control sequence for PCM stream zero once at boot.
/// The caller owns the mapped register regions and has enabled PCI DMA.
pub(super) unsafe fn report_pcm(
    transport: &VirtioTransport,
    common: u64,
    notify: u64,
    play_test: bool,
) {
    let queue = addr_of_mut!(QUEUE);
    let tx = addr_of_mut!(TX);
    if queue.addr() + size_of::<ControlQueue>() > super::user::USER_BASE
        || tx.addr() + size_of::<TxQueue>() > super::user::USER_BASE
    {
        return;
    }
    // SAFETY: The queue is dedicated identity-mapped RAM and only initialized here.
    unsafe {
        let control = (
            0,
            [
                addr_of_mut!((*queue).descriptors) as u64,
                addr_of_mut!((*queue).available) as u64,
                addr_of_mut!((*queue).used) as u64,
            ],
        );
        if play_test {
            let transmit = (
                TX_QUEUE,
                [
                    addr_of_mut!((*tx).descriptors) as u64,
                    addr_of_mut!((*tx).available) as u64,
                    addr_of_mut!((*tx).used) as u64,
                ],
            );
            if let Some([doorbell, tx_doorbell]) = virtio_mmio::configure(
                common,
                notify,
                transport.notify.length,
                transport.notify_multiplier,
                [control, transmit],
            ) {
                probe(queue, doorbell, Some((tx, tx_doorbell)));
            }
        } else if let Some([doorbell]) = virtio_mmio::configure(
            common,
            notify,
            transport.notify.length,
            transport.notify_multiplier,
            [control],
        ) {
            probe(queue, doorbell, None);
        }
        // Reset before leaving the boot probe, including after a timeout.
        // The buffers remain reserved even if the device does not reset.
        write_volatile((common + 20) as *mut u8, 0);
    }
}

unsafe fn probe(queue: *mut ControlQueue, doorbell: u64, transmit: Option<(*mut TxQueue, u64)>) {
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
        if !control(queue, doorbell, 2, &params) || !control(queue, doorbell, 3, &[PCM_PREPARE, 0])
        {
            return;
        }
        let release_sequence = if let Some((tx, tx_doorbell)) = transmit {
            if !write_test_tone(queue, doorbell, tx, tx_doorbell) {
                return;
            }
            6
        } else {
            4
        };
        if !control(queue, doorbell, release_sequence, &[PCM_RELEASE, 0]) {
            return;
        }
        super::serial(
            "HATOS x86 VirtIO sound PCM 0: prepared and released stereo S16 at 48000 Hz\r\n",
        );
    }
}

unsafe fn control(queue: *mut ControlQueue, doorbell: u64, sequence: u16, request: &[u32]) -> bool {
    // SAFETY: The caller owns the queue and has completed previous commands.
    if unsafe { submit(queue, doorbell, sequence, request, 4) }.is_some() {
        return true;
    }
    super::serial("HATOS x86 VirtIO sound PCM control failed: ");
    super::serial_hex(u64::from(request[0]));
    super::serial("\r\n");
    false
}

unsafe fn write_test_tone(
    queue: *mut ControlQueue,
    doorbell: u64,
    tx: *mut TxQueue,
    tx_doorbell: u64,
) -> bool {
    // SAFETY: The caller owns the queues. The sample buffer is immutable and
    // the status buffer is reused only after the previous transfer completes.
    unsafe {
        addr_of_mut!((*tx).descriptors).write([
            Descriptor {
                address: addr_of_mut!((*tx).tone) as u64,
                length: 4 + PERIOD_BYTES,
                flags: 1,
                next: 1,
            },
            Descriptor {
                address: addr_of_mut!((*tx).status) as u64,
                length: 8,
                flags: 2,
                next: 0,
            },
        ]);
        let available = addr_of_mut!((*tx).available);
        let used = addr_of_mut!((*tx).used);
        for sequence in 1..=TONE_PERIODS + DRAIN_PERIODS {
            if sequence == TONE_PERIODS + 1 {
                // Let the host backend drain the tone before deactivating it.
                addr_of_mut!((*tx).descriptors[0].address)
                    .write(addr_of_mut!((*tx).silence) as u64);
            }
            addr_of_mut!((*tx).status).write([0; 2]);
            let slot = publish(available, tx_doorbell, TX_QUEUE, sequence);
            if sequence == 1 && !control(queue, doorbell, 4, &[PCM_START, 0]) {
                return false;
            }
            if !completed(used, sequence, slot, 8)
                || read_volatile(addr_of_mut!((*tx).status[0])) != STATUS_OK
            {
                super::serial("HATOS x86 VirtIO sound PCM transmit failed\r\n");
                return false;
            }
        }
        control(queue, doorbell, 5, &[PCM_STOP, 0])
    }
}

/// Publish descriptor zero and return its corresponding ring slot.
unsafe fn publish(available: *mut Available, doorbell: u64, queue: u16, sequence: u16) -> usize {
    let slot = usize::from(sequence.wrapping_sub(1) % virtio_mmio::QUEUE_SIZE);
    // SAFETY: The caller owns the available ring and its mapped doorbell.
    unsafe {
        write_volatile(addr_of_mut!((*available).entries[slot]), 0);
        fence(Ordering::Release);
        write_volatile(addr_of_mut!((*available).index), sequence);
        fence(Ordering::SeqCst);
        write_volatile(doorbell as *mut u16, queue);
    }
    slot
}

unsafe fn completed(used: *mut Used, sequence: u16, slot: usize, bytes: u32) -> bool {
    // SAFETY: The device owns the used ring. Read its element only after it
    // publishes the index and the acquire fence orders that observation.
    unsafe {
        if !virtio_mmio::wait(|| read_volatile(addr_of_mut!((*used).index)) == sequence) {
            return false;
        }
        fence(Ordering::Acquire);
        read_volatile(addr_of_mut!((*used).entries[slot])) == [0, bytes]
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
        let slot = publish(available, doorbell, 0, sequence);
        if !completed(used, sequence, slot, response_bytes) {
            return None;
        }
        let response = read_volatile(addr_of_mut!((*queue).response));
        (response[0] == STATUS_OK).then_some(response)
    }
}
