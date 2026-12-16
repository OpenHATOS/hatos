//! Modern virtio-net PCI, split queues, no offloads or merged buffers.

use super::{
    ethernet::NetDevice,
    pci::VirtioTransport,
    virtio_pci::{Aperture, QueueAddresses, Registers},
};
use core::{
    ptr::{addr_of_mut, read_volatile, write_volatile},
    sync::atomic::{Ordering, fence},
};

const COUNT: usize = 8;
const BYTES: usize = 2048;
const MAC: u32 = 1 << 5;
const HEADER: usize = 12; // VIRTIO_F_VERSION_1

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[repr(C, align(4096))]
struct Queue {
    descriptors: [Descriptor; COUNT],
    available_flags: u16,
    available: u16,
    entries: [u16; COUNT],
    used_flags: u16,
    used: u16,
    completed: [[u32; 2]; COUNT],
    buffers: [[u8; BYTES]; COUNT],
}

const EMPTY: Queue = Queue {
    descriptors: [Descriptor {
        address: 0,
        length: 0,
        flags: 0,
        next: 0,
    }; COUNT],
    available_flags: 1, // VIRTQ_AVAIL_F_NO_INTERRUPT
    available: 0,
    entries: [0; COUNT],
    used_flags: 0,
    used: 0,
    completed: [[0; 2]; COUNT],
    buffers: [[0; BYTES]; COUNT],
};
static mut RX: Queue = EMPTY;
static mut TX: Queue = EMPTY;
static mut TABLES: Aperture = Aperture::new();

/// # Safety
/// The caller owns the boot page tables and reserves slot 507 for this device.
pub(super) unsafe fn map(root: *mut u64, transport: &VirtioTransport) -> Option<Registers> {
    // SAFETY: The caller reserves the aperture and exclusively owns the tables.
    unsafe { Aperture::map(addr_of_mut!(TABLES), root, 507, transport) }
}

fn addresses(q: *mut Queue) -> Option<(u16, QueueAddresses)> {
    if q.addr() + size_of::<Queue>() > super::vm::IDENTITY_END {
        return None;
    }
    // SAFETY: Both static queues reside in the identity-mapped kernel image.
    unsafe {
        Some((
            COUNT as u16,
            QueueAddresses {
                descriptors: addr_of_mut!((*q).descriptors) as u64,
                available: addr_of_mut!((*q).available_flags) as u64,
                used: addr_of_mut!((*q).used_flags) as u64,
            },
        ))
    }
}

pub(super) struct Rx {
    notify: u64,
    consumed: u16,
    held: Option<u16>,
}

pub(super) struct Tx {
    notify: u64,
    posted: u16,
}

/// Called once during boot, before handing the two queues to the network stack.
pub(super) fn open(registers: &Registers) -> Option<([u8; 6], NetDevice)> {
    let rx = addr_of_mut!(RX);
    let tx = addr_of_mut!(TX);
    let ([receive, transmit], features) =
        registers.configure_queues([addresses(rx)?, addresses(tx)?], MAC)?;
    if features & MAC == 0 {
        return None;
    }
    let mac = registers.read_mac()?;
    // SAFETY: Until the first available index is published, the CPU owns all
    // descriptors. These buffers remain allocated for the life of the device.
    unsafe {
        for id in 0..COUNT {
            let address = addr_of_mut!((*rx).buffers[id]) as u64;
            (*rx).descriptors[id] = Descriptor {
                address,
                length: BYTES as u32,
                flags: 2,
                next: 0,
            };
            (*rx).entries[id] = id as u16;
        }
        fence(Ordering::Release);
        write_volatile(addr_of_mut!((*rx).available), COUNT as u16);
        fence(Ordering::SeqCst);
        write_volatile(receive as *mut u16, 0);
    }
    Some((
        mac,
        NetDevice::Virtio(
            Rx {
                notify: receive,
                consumed: 0,
                held: None,
            },
            Tx {
                notify: transmit,
                posted: 0,
            },
        ),
    ))
}

impl Rx {
    pub(super) fn receive(&mut self) -> Option<&[u8]> {
        let q = addr_of_mut!(RX);
        // SAFETY: The previous frame's borrow expired. Republish its descriptor
        // before ringing queue 0. Only a returned, bounds-checked entry may be read.
        unsafe {
            if let Some(id) = self.held.take() {
                let index = self.consumed.wrapping_sub(1);
                (*q).entries[usize::from(index) % COUNT] = id;
                fence(Ordering::Release);
                write_volatile(
                    addr_of_mut!((*q).available),
                    self.consumed.wrapping_add(COUNT as u16),
                );
                fence(Ordering::SeqCst);
                write_volatile(self.notify as *mut u16, 0);
            }
            if read_volatile(&raw const (*q).used) == self.consumed {
                return None;
            }
            fence(Ordering::Acquire);
            let slot = usize::from(self.consumed) % COUNT;
            let [id, length] = read_volatile(&raw const (*q).completed[slot]);
            if id as usize >= COUNT {
                return None;
            }
            self.consumed = self.consumed.wrapping_add(1);
            self.held = Some(id as u16);
            let buffer = &(*q).buffers[id as usize];
            buffer
                .get(HEADER..length as usize)
                .filter(|frame| !frame.is_empty())
        }
    }
}

impl Tx {
    pub(super) fn ready(&self) -> bool {
        // SAFETY: Only the device advances the used index. Keep one TX in
        // flight so descriptor zero cannot be overwritten before completion.
        let used = unsafe { read_volatile(&raw const TX.used) };
        fence(Ordering::Acquire);
        used == self.posted
    }

    pub(super) fn send<R>(&mut self, len: usize, fill: impl FnOnce(&mut [u8]) -> R) -> R {
        let q = addr_of_mut!(TX);
        // SAFETY: The token requires ready() and exclusive access to this queue.
        // The device cannot consume the buffer until we publish the new index.
        unsafe {
            let buffer = &mut (*q).buffers[0];
            buffer[..HEADER].fill(0);
            let result = fill(&mut buffer[HEADER..HEADER + len]);
            (*q).descriptors[0] = Descriptor {
                address: buffer.as_ptr() as u64,
                length: (HEADER + len) as u32,
                flags: 0,
                next: 0,
            };
            // The available ring always names descriptor zero.
            self.posted = self.posted.wrapping_add(1);
            fence(Ordering::Release);
            write_volatile(addr_of_mut!((*q).available), self.posted);
            fence(Ordering::SeqCst);
            write_volatile(self.notify as *mut u16, 1);
            result
        }
    }
}
