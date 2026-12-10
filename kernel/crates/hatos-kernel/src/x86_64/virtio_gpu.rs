//! Polling `VirtIO` GPU control-queue probe for the x86 QEMU guest.
#![expect(
    unsafe_code,
    reason = "supervisor page tables, MMIO and device-visible DMA"
)]

use core::{
    mem::size_of,
    ptr::{addr_of_mut, read_volatile, write_volatile},
    sync::atomic::{AtomicBool, Ordering, fence},
};

use super::pci::{Region, VirtioTransport};

const PAGE_SIZE: u64 = 4096;
const APERTURE: u64 = 510 << 30;
const QUEUE_SIZE: u16 = 2;
const GET_DISPLAY_INFO: u32 = 0x0100;
const OK_DISPLAY_INFO: u32 = 0x1101;
const OK_NODATA: u32 = 0x1100;
pub(super) const WIDTH: usize = 640;
pub(super) const HEIGHT: usize = 480;
const RESOURCE: u32 = 1;
static mut PIXELS: [u32; WIDTH * HEIGHT] = [0; WIDTH * HEIGHT];

#[repr(C, align(4096))]
struct Tables([u64; 1024]);

static mut TABLES: Tables = Tables([0; 1024]);

pub(super) struct Registers {
    common: u64,
    notify: u64,
    notify_length: u32,
    notify_multiplier: u32,
    device: u64,
}

fn aperture_page(pages: *mut u64, region: Region, slot: usize) -> Option<u64> {
    let offset = region.base % PAGE_SIZE;
    if offset + u64::from(region.length) > PAGE_SIZE || !offset.is_multiple_of(4) {
        return None;
    }
    let physical = region.base - offset;
    if physical >= 1 << 52 {
        return None;
    }
    // SAFETY: Each slot is a distinct entry in this supervisor-only MMIO table.
    unsafe { pages.add(slot).write(physical | (1 << 63) | 0x1b) };
    Some(APERTURE + slot as u64 * PAGE_SIZE + offset)
}

/// Map the three register regions before installing the kernel's page tables.
pub(super) unsafe fn map(root: *mut u64, transport: &VirtioTransport) -> Option<Registers> {
    let tables = addr_of_mut!(TABLES).cast::<u64>();
    // The desktop profile identity-maps kernel memory above 4 GiB.
    if tables.addr() + size_of::<Tables>() > super::user::USER_BASE {
        return None;
    }
    // SAFETY: The caller owns the boot tables and leaves this PDPT slot unused.
    let pages = unsafe { tables.add(512) };
    let mapped = Registers {
        common: aperture_page(pages, transport.common, 0)?,
        notify: aperture_page(pages, transport.notify, 1)?,
        notify_length: transport.notify.length,
        notify_multiplier: transport.notify_multiplier,
        device: aperture_page(pages, transport.device, 2)?,
    };
    // SAFETY: These entries link the valid, aligned supervisor page tables.
    unsafe {
        tables.write(pages as u64 | 3);
        root.add(512 + 510).write(tables as u64 | 3);
    }
    Some(mapped)
}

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
    entries: [u16; 2],
}

#[repr(C)]
struct Used {
    flags: u16,
    index: u16,
    entries: [[u32; 2]; 2],
}

#[repr(C, align(4096))]
struct ControlQueue {
    descriptors: [Descriptor; 2],
    available: Available,
    used: Used,
    request: [u32; 14],
    response: [u32; 102],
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
    request: [0; 14],
    response: [0; 102],
};

fn wait(mut ready: impl FnMut() -> bool) -> bool {
    let Ok(start) = super::clock::gettime(1) else {
        return false;
    };
    for _ in 0..32_000_000 {
        if ready() {
            return true;
        }
        if super::clock::gettime(1).is_ok_and(|now| now[0] > start[0] + 1) {
            break;
        }
        core::hint::spin_loop();
    }
    false
}

fn configure(registers: &Registers) -> Option<u64> {
    let base = registers.common;
    let status = (base + 20) as *mut u8;
    let get16 = |offset| {
        // SAFETY: The common capability covers the aligned register.
        unsafe { read_volatile((base + offset) as *const u16) }
    };
    let put16 = |offset, value| {
        // SAFETY: The common capability covers the aligned writable register.
        unsafe { write_volatile((base + offset) as *mut u16, value) };
    };
    let put32 = |offset, value| {
        // SAFETY: The common capability covers the aligned writable register.
        unsafe { write_volatile((base + offset) as *mut u32, value) };
    };
    let dma_address = |offset, ptr: u64| {
        let [low, high] = [ptr & u64::from(u32::MAX), ptr >> 32];
        put32(offset, u32::try_from(low).unwrap_or(0));
        put32(offset + 4, u32::try_from(high).unwrap_or(0));
    };
    // SAFETY: Register pointers address mapped PCI memory. The queue is
    // identity-mapped RAM below 4 GiB, reserved exclusively for this device,
    // and not released while it is available for DMA.
    unsafe {
        write_volatile(status, 0);
        if !wait(|| read_volatile(status) == 0) {
            return None;
        }
        write_volatile(status, 3);
        put32(0, 1);
        if read_volatile((base + 4) as *const u32) & 1 == 0 {
            return None;
        }
        put32(8, 0);
        put32(12, 0);
        put32(8, 1);
        put32(12, 1);
        write_volatile(status, 11);
        if read_volatile(status) & 8 == 0 {
            return None;
        }
        put16(22, 0);
        if get16(24) < QUEUE_SIZE {
            return None;
        }
        let offset = u32::from(get16(30)).checked_mul(registers.notify_multiplier)?;
        if !offset.is_multiple_of(2) || offset.checked_add(2)? > registers.notify_length {
            return None;
        }
        let queue = addr_of_mut!(QUEUE);
        // VirtIO uses 64-bit physical addresses for identity-mapped buffers.
        if queue.addr() + size_of::<ControlQueue>() > super::user::USER_BASE {
            return None;
        }
        let descriptors = addr_of_mut!((*queue).descriptors);
        let available = addr_of_mut!((*queue).available);
        let used = addr_of_mut!((*queue).used);
        put16(24, QUEUE_SIZE);
        dma_address(32, descriptors as u64);
        dma_address(40, available as u64);
        dma_address(48, used as u64);
        put16(28, 1);
        write_volatile(status, 15);
        Some(registers.notify + u64::from(offset))
    }
}

// A session owns the next available-ring index. Stop using the DMA buffers
// after a timeout because the device may still own the outstanding request.
struct Session {
    notify: u64,
    scanout: usize,
    sequence: u16,
    stalled: bool,
    enabled: bool,
}

impl Session {
    fn submit(&mut self, command: u32, payload: &[u32], expected: u32) -> Option<[u32; 102]> {
        if self.stalled {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        let mut request = [0; 14];
        request[0] = command;
        request
            .get_mut(6..6 + payload.len())?
            .copy_from_slice(payload);
        let request_length = u32::try_from((6 + payload.len()) * size_of::<u32>()).ok()?;
        let queue = addr_of_mut!(QUEUE);
        // SAFETY: configure registered this static DMA queue. A single request
        // is in flight, and the previous response was observed before reuse.
        unsafe {
            let descriptors = addr_of_mut!((*queue).descriptors);
            let available = addr_of_mut!((*queue).available);
            let used = addr_of_mut!((*queue).used);
            addr_of_mut!((*queue).request).write(request);
            descriptors.write([
                Descriptor {
                    address: addr_of_mut!((*queue).request) as u64,
                    length: request_length,
                    flags: 1,
                    next: 1,
                },
                Descriptor {
                    address: addr_of_mut!((*queue).response) as u64,
                    length: 408,
                    flags: 2,
                    next: 0,
                },
            ]);
            let slot = usize::from(sequence.wrapping_sub(1) % QUEUE_SIZE);
            write_volatile(addr_of_mut!((*available).entries[slot]), 0);
            fence(Ordering::Release);
            write_volatile(addr_of_mut!((*available).index), sequence);
            fence(Ordering::SeqCst);
            write_volatile(self.notify as *mut u16, 0);
            if !wait(|| read_volatile(addr_of_mut!((*used).index)) == sequence) {
                self.stalled = true;
                return None;
            }
            fence(Ordering::Acquire);
            let [id, length] = read_volatile(addr_of_mut!((*used).entries[slot]));
            let response = read_volatile(addr_of_mut!((*queue).response));
            let expected_length = if expected == OK_DISPLAY_INFO { 408 } else { 24 };
            (id == 0 && length == expected_length && response[0] == expected).then_some(response)
        }
    }

    fn set_enabled(&mut self, enabled: bool) -> Option<()> {
        let width = if enabled {
            u32::try_from(WIDTH).ok()?
        } else {
            0
        };
        let height = if enabled {
            u32::try_from(HEIGHT).ok()?
        } else {
            0
        };
        let resource = if enabled { RESOURCE } else { 0 };
        let index = u32::try_from(self.scanout).ok()?;
        self.submit(0x0103, &[0, 0, width, height, index, resource], OK_NODATA)?;
        self.enabled = enabled;
        Some(())
    }

    fn present(&mut self, width: u32, height: u32) -> Option<()> {
        self.submit(0x0105, &[0, 0, width, height, 0, 0, RESOURCE, 0], OK_NODATA)?;
        self.submit(0x0104, &[0, 0, width, height, RESOURCE, 0], OK_NODATA)?;
        Some(())
    }
}

fn scanout(registers: &Registers) -> Option<Session> {
    let mut session = Session {
        notify: configure(registers)?,
        scanout: 0,
        sequence: 0,
        stalled: false,
        enabled: false,
    };
    let (width, height) = (u32::try_from(WIDTH).ok()?, u32::try_from(HEIGHT).ok()?);
    let response = session.submit(GET_DISPLAY_INFO, &[], OK_DISPLAY_INFO)?;
    // SAFETY: The register mapping covers the 32-bit num_scanouts field.
    let count = unsafe { read_volatile((registers.device + 8) as *const u32) };
    let (index, mode) = response[6..]
        .as_chunks::<6>()
        .0
        .iter()
        .take(count.min(16) as usize)
        .enumerate()
        .find(|(_, mode)| mode[4] != 0 && mode[2] >= width && mode[3] >= height)?;
    super::serial("HATOS x86 VirtIO GPU display info scanouts=");
    super::serial_hex(u64::from(count));
    super::serial(" width=");
    super::serial_hex(u64::from(mode[2]));
    super::serial(" height=");
    super::serial_hex(u64::from(mode[3]));
    super::serial("\r\n");

    let pixels = addr_of_mut!(PIXELS);
    let length = size_of::<[u32; WIDTH * HEIGHT]>();
    if pixels.addr() + length > super::user::USER_BASE {
        return None;
    }
    // SAFETY: The device has not received this static backing buffer yet.
    for row in unsafe { &mut *pixels }.as_chunks_mut::<WIDTH>().0 {
        let (left, right) = row.split_at_mut(WIDTH / 2);
        left.fill(0x0018_5ca4);
        right.fill(0x00a4_5218);
    }
    let address = pixels as u64;
    let low = u32::try_from(address & u64::from(u32::MAX)).ok()?;
    let high = u32::try_from(address >> 32).ok()?;
    let length = u32::try_from(length).ok()?;
    session.submit(0x0101, &[RESOURCE, 2, width, height], OK_NODATA)?;
    session.submit(0x0106, &[RESOURCE, 1, low, high, length, 0], OK_NODATA)?;
    session.scanout = index;
    session.set_enabled(true)?;
    session.present(width, height)?;
    Some(session)
}

static mut SESSION: Option<Session> = None;
static mut PCI_IDENTITY: Option<super::pci::Identity> = None;

pub(super) fn pci_identity() -> Option<&'static super::pci::Identity> {
    // SAFETY: Boot installs immutable metadata before entering userspace.
    unsafe { (&*core::ptr::addr_of!(PCI_IDENTITY)).as_ref() }
}

pub(super) fn disable_scanout() -> Option<()> {
    // SAFETY: The single CPU dispatches DRM ioctls serially.
    unsafe { (&mut *addr_of_mut!(SESSION)).as_mut()?.set_enabled(false) }
}

pub(super) fn scanout_enabled() -> bool {
    // SAFETY: No other CPU or interrupt handler uses this session.
    unsafe {
        (&*core::ptr::addr_of!(SESSION))
            .as_ref()
            .is_some_and(|session| session.enabled)
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn display_buffer(buffer: &super::drm::Buffer) -> Option<()> {
    // SAFETY: Only this CPU accesses the session. The guest is suspended
    // inside the ioctl, and the previous DMA command has completed.
    unsafe {
        let session = (&mut *addr_of_mut!(SESSION)).as_mut()?;
        if session.stalled {
            return None;
        }
        core::ptr::copy_nonoverlapping(
            buffer.as_ptr(),
            addr_of_mut!(PIXELS).cast::<u8>(),
            size_of::<[u32; WIDTH * HEIGHT]>(),
        );
        if !session.enabled {
            session.set_enabled(true)?;
        }
        session.present(u32::try_from(WIDTH).ok()?, u32::try_from(HEIGHT).ok()?)
    }
}

pub(super) fn connected() -> Option<bool> {
    // SAFETY: The single CPU dispatches ioctl calls serially. No interrupt
    // handler accesses the session or submits VirtIO GPU commands.
    let session = unsafe { (&mut *addr_of_mut!(SESSION)).as_mut()? };
    let response = session.submit(GET_DISPLAY_INFO, &[], OK_DISPLAY_INFO)?;
    Some(response[6..].as_chunks::<6>().0[session.scanout][4] != 0)
}

pub(super) fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub(super) fn report_display(registers: &Registers, identity: super::pci::Identity) {
    if let Some(session) = scanout(registers) {
        // SAFETY: Boot installs the session once, before running userspace.
        unsafe {
            addr_of_mut!(SESSION).write(Some(session));
            addr_of_mut!(PCI_IDENTITY).write(Some(identity));
        }
        ACTIVE.store(true, Ordering::Relaxed);
        super::serial("HATOS x86 VirtIO GPU test scanout presented\r\n");
        return;
    }
    super::serial("HATOS x86 VirtIO GPU display probe failed\r\n");
    // SAFETY: This is the mapped device status register. The static buffers
    // remain allocated even if the device takes time to finish resetting.
    unsafe { write_volatile((registers.common + 20) as *mut u8, 0) };
}
