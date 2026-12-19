//! Polled, single-queue `VirtIO` block device. A request moves one run of up to
//! `MAX_RUN_SECTORS` consecutive sectors through a fixed DMA buffer (issue #512).
#![expect(
    unsafe_code,
    reason = "device-owned DMA buffers and MMIO queue notification"
)]

use core::{
    mem::size_of,
    ptr::{addr_of_mut, read_volatile, write_volatile},
    sync::atomic::{AtomicBool, Ordering, fence},
};

use kernel_core::{
    abi::errno,
    block::{BlockDevice, MAX_RUN_SECTORS, SECTOR_SIZE},
};

use super::{
    pci::VirtioTransport,
    virtio_pci::{Aperture, QueueAddresses, Registers, wait},
};

const QUEUE_SIZE: u16 = 4;
const NEXT: u16 = 1;
const DEVICE_WRITES: u16 = 2;
const READ_ONLY: u32 = 1 << 5;
const FLUSH: u32 = 1 << 9;
const READ_REQUEST: u32 = 0;
const WRITE_REQUEST: u32 = 1;
const FLUSH_REQUEST: u32 = 4;
/// The DMA buffer of one request: the largest run the driver moves at once.
const RUN_BYTES: usize = MAX_RUN_SECTORS * SECTOR_SIZE;

static mut TABLES: Aperture = Aperture::new();
static CLAIMED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct Available {
    flags: u16,
    index: u16,
    entries: [u16; QUEUE_SIZE as usize],
}

#[repr(C)]
struct Used {
    flags: u16,
    index: u16,
    entries: [[u32; 2]; QUEUE_SIZE as usize],
}

#[repr(C)]
struct Header {
    request: u32,
    reserved: u32,
    sector: u64,
}

#[repr(C, align(4096))]
struct Queue {
    descriptors: [Descriptor; QUEUE_SIZE as usize],
    available: Available,
    used: Used,
    header: Header,
    data: [u8; RUN_BYTES],
    status: u8,
}

static mut QUEUE: Queue = Queue {
    descriptors: [Descriptor {
        address: 0,
        length: 0,
        flags: 0,
        next: 0,
    }; QUEUE_SIZE as usize],
    available: Available {
        flags: 1,
        index: 0,
        entries: [0; QUEUE_SIZE as usize],
    },
    used: Used {
        flags: 0,
        index: 0,
        entries: [[0; 2]; QUEUE_SIZE as usize],
    },
    header: Header {
        request: 0,
        reserved: 0,
        sector: 0,
    },
    data: [0; RUN_BYTES],
    status: 0,
};

/// Map the block device's register regions in its private supervisor aperture.
pub(super) unsafe fn map(root: *mut u64, transport: &VirtioTransport) -> Option<Registers> {
    // SAFETY: The caller owns the boot tables. The block device exclusively owns slot 509.
    unsafe { Aperture::map(addr_of_mut!(TABLES), root, 509, transport) }
}

pub(super) struct Device {
    notify: u64,
    sectors: u64,
    sequence: u16,
    read_only: bool,
    stalled: bool,
}

impl Device {
    pub(super) fn open(registers: &Registers) -> Option<Self> {
        if CLAIMED.swap(true, Ordering::AcqRel) {
            return None;
        }
        let queue = addr_of_mut!(QUEUE);
        if queue.addr() + size_of::<Queue>() > super::vm::IDENTITY_END {
            return None;
        }
        // SAFETY: The aligned static queue is identity-mapped RAM reserved for the block device.
        let addresses = unsafe {
            QueueAddresses {
                descriptors: addr_of_mut!((*queue).descriptors) as u64,
                available: addr_of_mut!((*queue).available) as u64,
                used: addr_of_mut!((*queue).used) as u64,
            }
        };
        let (notify, features) = registers.configure(QUEUE_SIZE, &addresses, READ_ONLY | FLUSH)?;
        Some(Self {
            notify,
            sectors: registers.read_capacity()?,
            sequence: 0,
            // Writable media must provide a flush operation for filesystem durability.
            read_only: features & READ_ONLY != 0 || features & FLUSH == 0,
            stalled: false,
        })
    }

    /// One request for `sectors` consecutive sectors at `lba`. A read leaves them in the DMA buffer;
    /// a write takes them from `write_data`, which holds exactly `sectors` sectors.
    fn request(
        &mut self,
        request: u32,
        lba: u32,
        sectors: usize,
        write_data: Option<&[u8]>,
    ) -> Result<(), i64> {
        if self.stalled {
            return Err(-errno::EIO);
        }
        if request != FLUSH_REQUEST
            && (sectors == 0
                || sectors > MAX_RUN_SECTORS
                || u64::from(lba) + sectors as u64 > self.sectors)
        {
            return Err(-errno::EINVAL);
        }
        let data_bytes = sectors * SECTOR_SIZE;
        let queue = addr_of_mut!(QUEUE);
        let slot = usize::from(self.sequence % QUEUE_SIZE);
        self.sequence = self.sequence.wrapping_add(1);
        // SAFETY: This session exclusively owns the queue. DMA memory remains allocated
        // for the life of the kernel. Publish descriptors before notifying and do not
        // reuse the queue after a timed-out request.
        unsafe {
            let descriptors = addr_of_mut!((*queue).descriptors).cast::<Descriptor>();
            let available = addr_of_mut!((*queue).available);
            let used = addr_of_mut!((*queue).used);
            let header = addr_of_mut!((*queue).header);
            let data = addr_of_mut!((*queue).data).cast::<u8>();
            let status = addr_of_mut!((*queue).status);
            write_volatile(
                header,
                Header {
                    request,
                    reserved: 0,
                    sector: u64::from(lba),
                },
            );
            write_volatile(status, u8::MAX);
            let status_descriptor = if request == FLUSH_REQUEST { 1 } else { 2 };
            write_volatile(
                descriptors,
                Descriptor {
                    address: header as u64,
                    length: 16,
                    flags: NEXT,
                    next: 1,
                },
            );
            if request != FLUSH_REQUEST {
                if let Some(bytes) = write_data {
                    // SAFETY: `bytes` holds `data_bytes` bytes, and the DMA buffer is exclusively
                    // ours until the device completes the request below.
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), data, data_bytes);
                }
                let flags = NEXT
                    | if request == READ_REQUEST {
                        DEVICE_WRITES
                    } else {
                        0
                    };
                write_volatile(
                    descriptors.add(1),
                    Descriptor {
                        address: data as u64,
                        length: u32::try_from(data_bytes).map_err(|_| -errno::EINVAL)?,
                        flags,
                        next: 2,
                    },
                );
            }
            write_volatile(
                descriptors.add(status_descriptor),
                Descriptor {
                    address: status as u64,
                    length: 1,
                    flags: DEVICE_WRITES,
                    next: 0,
                },
            );
            write_volatile(addr_of_mut!((*available).entries[slot]), 0);
            fence(Ordering::Release);
            write_volatile(addr_of_mut!((*available).index), self.sequence);
            fence(Ordering::SeqCst);
            write_volatile(self.notify as *mut u16, 0);
            if !wait(|| read_volatile(addr_of_mut!((*used).index)) == self.sequence) {
                self.stalled = true;
                return Err(-errno::EIO);
            }
            fence(Ordering::Acquire);
            let [id, length] = read_volatile(addr_of_mut!((*used).entries[slot]));
            // A read returns its data and one status byte; a write or a flush returns the status only.
            let returned = if request == READ_REQUEST {
                u32::try_from(data_bytes + 1).map_err(|_| -errno::EINVAL)?
            } else {
                1
            };
            if id != 0 || length != returned || read_volatile(status) != 0 {
                return Err(-errno::EIO);
            }
        }
        Ok(())
    }
}

impl BlockDevice for Device {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.read_sectors(lba, buf)
    }

    fn read_sectors(&mut self, lba: u32, dst: &mut [u8]) -> Result<(), i64> {
        if dst.len() % SECTOR_SIZE != 0 {
            return Err(-errno::EINVAL);
        }
        let mut at = lba;
        for chunk in dst.chunks_mut(RUN_BYTES) {
            let sectors = chunk.len() / SECTOR_SIZE;
            self.request(READ_REQUEST, at, sectors, None)?;
            // SAFETY: A successful request returned `chunk.len()` bytes into the DMA buffer and
            // completed DMA, and `chunk` is a separate buffer of the same length.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    addr_of_mut!((*addr_of_mut!(QUEUE)).data).cast::<u8>(),
                    chunk.as_mut_ptr(),
                    chunk.len(),
                );
            }
            at = at.checked_add(sectors as u32).ok_or(-errno::EIO)?;
        }
        Ok(())
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.write_sectors(lba, buf)
    }

    fn write_sectors(&mut self, lba: u32, src: &[u8]) -> Result<(), i64> {
        if self.read_only {
            return Err(-errno::EROFS);
        }
        if src.len() % SECTOR_SIZE != 0 {
            return Err(-errno::EINVAL);
        }
        let mut at = lba;
        for chunk in src.chunks(RUN_BYTES) {
            let sectors = chunk.len() / SECTOR_SIZE;
            self.request(WRITE_REQUEST, at, sectors, Some(chunk))?;
            at = at.checked_add(sectors as u32).ok_or(-errno::EIO)?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), i64> {
        if self.read_only {
            return Ok(());
        }
        self.request(FLUSH_REQUEST, 0, 0, None)
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn sector_count(&self) -> u64 {
        self.sectors
    }
}

/// Exercise the device only when a disposable fixture identifies itself.
pub(super) fn probe(registers: &Registers) -> Option<()> {
    let mut block = Device::open(registers)?;
    let fixture = b"HATOS-VIRTIO-BLOCK-TEST";
    let mut marker = [0; SECTOR_SIZE];
    let mut sector = [0; SECTOR_SIZE];
    if block.sector_count() < 2 || block.read_only() {
        return None;
    }
    block.read_sector(0, &mut marker).ok()?;
    block.read_sector(1, &mut sector).ok()?;
    if !marker.starts_with(fixture) || sector != [0; SECTOR_SIZE] {
        return None;
    }
    block.write_sector(1, &marker).ok()?;
    block.flush().ok()?;
    block.read_sector(1, &mut sector).ok()?;
    (sector == marker).then_some(())
}
