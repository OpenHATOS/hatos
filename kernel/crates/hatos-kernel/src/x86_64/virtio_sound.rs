//! Boot-time PCM control probe for modern `VirtIO` sound.
#![expect(unsafe_code, reason = "PCI register access and static VirtIO DMA")]

use core::{
    mem::size_of,
    ptr::{addr_of_mut, read_volatile, write_volatile},
    sync::atomic::{AtomicBool, AtomicU64, Ordering, fence},
};

use kernel_core::abi::errno;

use super::{
    pci::{Function, VirtioTransport},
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
const STREAM_PARAMS: [u32; 6] = [
    PCM_SET_PARAMS,
    0,
    4 * PERIOD_BYTES,
    PERIOD_BYTES,
    0,
    u32::from_le_bytes([CHANNELS, S16, RATE_48000, 0]),
];
pub(super) const MAJOR: u32 = 240;
pub(super) const RDEV: u64 = (MAJOR as u64) << 8;

static COMMON: AtomicU64 = AtomicU64::new(0);
static NOTIFY: AtomicU64 = AtomicU64::new(0);
static NOTIFY_INFO: AtomicU64 = AtomicU64::new(0);
static CLAIMED: AtomicBool = AtomicBool::new(false);

pub(super) fn available() -> bool {
    COMMON.load(Ordering::Acquire) != 0
}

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

/// Read the mapped device configuration and probe PCM when queues are mapped.
pub(super) unsafe fn inspect(
    function: &Function,
    transport: &VirtioTransport,
    config: u64,
    control: Option<(u64, u64)>,
    play_test: bool,
) {
    function.enable_memory();
    let base = config as *const u32;
    // SAFETY: The caller mapped the capability and its three config words.
    unsafe {
        super::serial("HATOS x86 VirtIO sound config: jacks=");
        super::serial_hex(u64::from(read_volatile(base)));
        super::serial(" streams=");
        let streams = read_volatile(base.add(1));
        super::serial_hex(u64::from(streams));
        super::serial(" channel maps=");
        super::serial_hex(u64::from(read_volatile(base.add(2))));
        super::serial("\r\n");
        if let Some((common, notify)) = control.filter(|_| streams != 0) {
            function.enable_memory_dma();
            report_pcm(transport, common, notify, play_test);
        }
    }
}

/// Probe the playback control sequence for PCM stream zero once at boot.
/// The caller owns the mapped register regions and has enabled PCI DMA.
unsafe fn report_pcm(transport: &VirtioTransport, common: u64, notify: u64, play_test: bool) {
    let queue = addr_of_mut!(QUEUE);
    let tx = addr_of_mut!(TX);
    if queue.addr() + size_of::<ControlQueue>() > super::user::USER_BASE
        || tx.addr() + size_of::<TxQueue>() > super::user::USER_BASE
    {
        return;
    }
    // SAFETY: The queue is dedicated identity-mapped RAM and only initialized here.
    unsafe {
        let control = control_rings(queue);
        let probe_ok = if play_test {
            virtio_mmio::configure(
                common,
                notify,
                transport.notify.length,
                transport.notify_multiplier,
                [(0, control), (TX_QUEUE, tx_rings(tx))],
            )
            .is_some_and(|[doorbell, tx_doorbell]| probe(queue, doorbell, Some((tx, tx_doorbell))))
        } else {
            virtio_mmio::configure(
                common,
                notify,
                transport.notify.length,
                transport.notify_multiplier,
                [(0, control)],
            )
            .is_some_and(|[doorbell]| probe(queue, doorbell, None))
        };
        if reset(common) && probe_ok {
            NOTIFY.store(notify, Ordering::Relaxed);
            NOTIFY_INFO.store(
                (u64::from(transport.notify.length) << 32) | u64::from(transport.notify_multiplier),
                Ordering::Relaxed,
            );
            COMMON.store(common, Ordering::Release);
        }
    }
}

unsafe fn probe(
    queue: *mut ControlQueue,
    doorbell: u64,
    transmit: Option<(*mut TxQueue, u64)>,
) -> bool {
    // SAFETY: report_pcm configured this static queue. Only one request is
    // outstanding; a failure stops submission before any DMA buffer reuse.
    unsafe {
        let Some(info) = submit(queue, doorbell, 1, &[PCM_INFO, 0, 1, 32], 36) else {
            return false;
        };
        let [direction, min_channels, max_channels, _] = info[7].to_le_bytes();
        if direction > 1 || min_channels == 0 || min_channels > max_channels {
            return false;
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
            return false;
        }
        if !control(queue, doorbell, 2, &STREAM_PARAMS)
            || !control(queue, doorbell, 3, &[PCM_PREPARE, 0])
        {
            return false;
        }
        let release_sequence = if let Some((tx, tx_doorbell)) = transmit {
            if !write_test_tone(queue, doorbell, tx, tx_doorbell) {
                return false;
            }
            6
        } else {
            4
        };
        if !control(queue, doorbell, release_sequence, &[PCM_RELEASE, 0]) {
            return false;
        }
        super::serial(
            "HATOS x86 VirtIO sound PCM 0: prepared and released stereo S16 at 48000 Hz\r\n",
        );
        true
    }
}

unsafe fn reset(common: u64) -> bool {
    let status = (common + 20) as *mut u8;
    // SAFETY: The caller owns the mapped common configuration registers.
    unsafe {
        write_volatile(status, 0);
        virtio_mmio::wait(|| read_volatile(status) == 0)
    }
}

unsafe fn control_rings(queue: *mut ControlQueue) -> [u64; 3] {
    // SAFETY: The caller provides the live queue allocation.
    unsafe {
        [
            addr_of_mut!((*queue).descriptors) as u64,
            addr_of_mut!((*queue).available) as u64,
            addr_of_mut!((*queue).used) as u64,
        ]
    }
}

unsafe fn tx_rings(queue: *mut TxQueue) -> [u64; 3] {
    // SAFETY: The caller provides the live queue allocation.
    unsafe {
        [
            addr_of_mut!((*queue).descriptors) as u64,
            addr_of_mut!((*queue).available) as u64,
            addr_of_mut!((*queue).used) as u64,
        ]
    }
}

/// The exclusive open description for the QEMU playback stream.
pub(super) struct Playback {
    common: u64,
    doorbell: u64,
    tx_doorbell: u64,
    control_sequence: u16,
    tx_sequence: u16,
    pending: usize,
    started: bool,
    failed: bool,
}

impl Playback {
    pub(super) fn open() -> Result<Self, i64> {
        let common = COMMON.load(Ordering::Acquire);
        if common == 0 {
            return Err(-errno::ENODEV);
        }
        if CLAIMED.swap(true, Ordering::Acquire) {
            return Err(-errno::EBUSY);
        }
        let info = NOTIFY_INFO.load(Ordering::Relaxed);
        let notify = NOTIFY.load(Ordering::Relaxed);
        let queue = addr_of_mut!(QUEUE);
        let tx = addr_of_mut!(TX);
        // SAFETY: The claim excludes other clients. Boot and the previous
        // owner acknowledged reset before making the DMA buffers available.
        let mut playback = unsafe {
            clear_ring(
                addr_of_mut!((*queue).available),
                addr_of_mut!((*queue).used),
            );
            clear_ring(addr_of_mut!((*tx).available), addr_of_mut!((*tx).used));
            let Some([doorbell, tx_doorbell]) = virtio_mmio::configure(
                common,
                notify,
                u32::try_from(info >> 32).unwrap_or(0),
                u32::try_from(info & u64::from(u32::MAX)).unwrap_or(0),
                [(0, control_rings(queue)), (TX_QUEUE, tx_rings(tx))],
            ) else {
                CLAIMED.store(!reset(common), Ordering::Release);
                return Err(-errno::EIO);
            };
            setup_tx(tx);
            Self {
                common,
                doorbell,
                tx_doorbell,
                control_sequence: 0,
                tx_sequence: 0,
                pending: 0,
                started: false,
                failed: false,
            }
        };
        playback.command(&STREAM_PARAMS)?;
        playback.command(&[PCM_PREPARE, 0])?;
        Ok(playback)
    }

    fn command(&mut self, request: &[u32]) -> Result<(), i64> {
        self.control_sequence = self.control_sequence.wrapping_add(1);
        // SAFETY: This description owns both queues and stops on failure.
        let ok = unsafe {
            control(
                addr_of_mut!(QUEUE),
                self.doorbell,
                self.control_sequence,
                request,
            )
        };
        self.failed |= !ok;
        if ok { Ok(()) } else { Err(-errno::EIO) }
    }

    pub(super) fn write(&mut self, input: &[u8]) -> Result<usize, i64> {
        if self.failed {
            return Err(-errno::EIO);
        }
        let count = input.len().min(PERIOD_BYTES as usize - self.pending);
        let tx = addr_of_mut!(TX);
        // SAFETY: The prior DMA request completed. The byte view covers the
        // PCM sample buffer and excludes the stream header.
        unsafe {
            core::ptr::copy_nonoverlapping(
                input.as_ptr(),
                addr_of_mut!((*tx).tone.samples)
                    .cast::<u8>()
                    .add(self.pending),
                count,
            );
        }
        self.pending += count;
        if self.pending == PERIOD_BYTES as usize {
            self.flush()?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> Result<(), i64> {
        let tx = addr_of_mut!(TX);
        self.tx_sequence = self.tx_sequence.wrapping_add(1);
        // SAFETY: The description owns the queues and issues one request at a time.
        let slot = unsafe { queue_period(tx, self.tx_doorbell, self.tx_sequence) };
        if !self.started {
            self.command(&[PCM_START, 0])?;
            self.started = true;
        }
        // SAFETY: wait_period observes completion before returning the buffer.
        self.failed = !unsafe { wait_period(tx, self.tx_sequence, slot) };
        if self.failed {
            return Err(-errno::EIO);
        }
        self.pending = 0;
        Ok(())
    }

    fn drain(&mut self) -> Result<(), i64> {
        if self.pending != 0 {
            // SAFETY: The buffer is owned by the driver. Zero only its unused tail.
            unsafe {
                addr_of_mut!((*addr_of_mut!(TX)).tone.samples)
                    .cast::<u8>()
                    .add(self.pending)
                    .write_bytes(0, PERIOD_BYTES as usize - self.pending);
            }
            self.flush()?;
        }
        if self.started {
            // SAFETY: The driver owns this descriptor between requests.
            unsafe {
                let tx = addr_of_mut!(TX);
                addr_of_mut!((*tx).descriptors[0].address)
                    .write(addr_of_mut!((*tx).silence) as u64);
            }
            for _ in 0..DRAIN_PERIODS {
                self.flush()?;
            }
            self.command(&[PCM_STOP, 0])?;
        }
        self.command(&[PCM_RELEASE, 0])
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        if !self.failed {
            let _ = self.drain();
        }
        // SAFETY: This description still owns the PCI device. Keep the
        // claim if reset fails so subsequent opens cannot reuse DMA buffers.
        CLAIMED.store(!unsafe { reset(self.common) }, Ordering::Release);
    }
}

unsafe fn clear_ring(available: *mut Available, used: *mut Used) {
    // SAFETY: The caller owns this ring and the device is reset.
    unsafe {
        available.write(Available {
            flags: 1,
            index: 0,
            entries: [0; 2],
        });
        used.write(Used {
            flags: 0,
            index: 0,
            entries: [[0; 2]; 2],
        });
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
        setup_tx(tx);
        for sequence in 1..=TONE_PERIODS + DRAIN_PERIODS {
            if sequence == TONE_PERIODS + 1 {
                // Let the host backend drain the tone before deactivating it.
                addr_of_mut!((*tx).descriptors[0].address)
                    .write(addr_of_mut!((*tx).silence) as u64);
            }
            let slot = queue_period(tx, tx_doorbell, sequence);
            if sequence == 1 && !control(queue, doorbell, 4, &[PCM_START, 0]) {
                return false;
            }
            if !wait_period(tx, sequence, slot) {
                super::serial("HATOS x86 VirtIO sound PCM transmit failed\r\n");
                return false;
            }
        }
        control(queue, doorbell, 5, &[PCM_STOP, 0])
    }
}

unsafe fn setup_tx(tx: *mut TxQueue) {
    // SAFETY: The caller owns the queue and it has no in-flight request.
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
    }
}

unsafe fn queue_period(tx: *mut TxQueue, doorbell: u64, sequence: u16) -> usize {
    // SAFETY: The caller has exclusive use of the transmit queue.
    unsafe {
        addr_of_mut!((*tx).status).write([0; 2]);
        publish(addr_of_mut!((*tx).available), doorbell, TX_QUEUE, sequence)
    }
}

unsafe fn wait_period(tx: *mut TxQueue, sequence: u16, slot: usize) -> bool {
    // SAFETY: Read the status only after the device posts a completion.
    unsafe {
        completed(addr_of_mut!((*tx).used), sequence, slot, 8)
            && read_volatile(addr_of_mut!((*tx).status[0])) == STATUS_OK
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
