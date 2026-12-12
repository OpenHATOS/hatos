//! Minimal NVMe driver: BAR0 registers, an admin queue and one I/O queue
//! pair, Identify, and 512-byte sector reads, writes and flushes.
//!
//! The controller is found by its PCI class. Queues and a bounce buffer come
//! from the identity-mapped DMA pool, so the device fetches them directly.
//! One outstanding command per queue is enough for the filesystem path.

use core::ptr::{read_volatile, write_volatile};

use kernel_core::abi::errno;
use kernel_core::block::{BlockDevice, SECTOR_SIZE};

use super::pcicfg as pci;

/// Class 01 (mass storage), subclass 08 (non-volatile memory), prog-if 02.
const CLASS_NVME: u32 = 0x0001_0802;

// Controller registers (offsets from BAR0).
const CAP: usize = 0x00;
const CC: usize = 0x14;
const CSTS: usize = 0x1c;
const AQA: usize = 0x24;
const ASQ: usize = 0x28;
const ACQ: usize = 0x30;
const DOORBELL_BASE: usize = 0x1000;

const CCR_EN: u32 = 1;
const CSTS_RDY: u32 = 1;

// Admin opcodes.
const ADMIN_CREATE_SQ: u8 = 0x01;
const ADMIN_CREATE_CQ: u8 = 0x05;
const ADMIN_IDENTIFY: u8 = 0x06;
const ADMIN_SET_FEATURES: u8 = 0x09;
// I/O opcodes.
const IO_FLUSH: u8 = 0x00;
const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;
// Identify CNS values.
const CNS_NAMESPACE: u32 = 0x00;
const CNS_CONTROLLER: u32 = 0x01;
// Feature identifiers.
const FEAT_NUMBER_OF_QUEUES: u32 = 0x07;

const SECTORS_PER_PAGE: u32 = 8;
const _: () = assert!(SECTORS_PER_PAGE as usize * SECTOR_SIZE == 4096);
const QUEUE_ENTRIES: usize = 32;
const SQE_BYTES: usize = 64;
const CQE_BYTES: usize = 16;

struct Completion {
    cid: u16,
    code: u16,
    dw0: u32,
}

/// Finds the first NVMe controller.
fn find() -> Option<pci::Function> {
    let mut found = None;
    pci::scan(|function| {
        if found.is_none() && function.class == CLASS_NVME {
            found = Some(function);
        }
    });
    found
}

/// Maps one controller's register BAR below the 4 GiB identity map.
fn map_bar(function: pci::Function) -> Option<usize> {
    let low = pci::read32(function.bus, function.device, function.function, 0x10);
    let high = pci::read32(function.bus, function.device, function.function, 0x14);
    // An I/O BAR, a 64-bit BAR above 4 GiB, or an unassigned BAR cannot be used.
    if low & 1 != 0 || (low & 6 == 4 && high != 0) || low & !0xf == 0 {
        return None;
    }
    let base = (low & !0xf) as usize;
    // Memory space and bus mastering, and the same on the bridges above it.
    let command = pci::read32(function.bus, function.device, function.function, 4);
    pci::write32(
        function.bus,
        function.device,
        function.function,
        4,
        command | 6,
    );
    enable_bridge_dma(function.bus);
    Some(base)
}

/// Sets bus mastering on the PCI-to-PCI bridges whose bus range covers `bus`.
fn enable_bridge_dma(bus: u8) {
    for device in 0..32u8 {
        for function in 0..8u8 {
            if pci::read32(0, device, function, 0) & 0xffff == 0xffff {
                continue;
            }
            if pci::read32(0, device, function, 0x0c) >> 16 & 0x7f != 1 {
                continue;
            }
            let buses = pci::read32(0, device, function, 0x18);
            if buses >> 8 & 0xff <= u32::from(bus) && u32::from(bus) <= buses >> 16 & 0xff {
                let command = pci::read32(0, device, function, 4);
                pci::write32(0, device, function, 4, command | 4);
            }
        }
    }
}

fn rd32(base: usize, offset: usize) -> u32 {
    // SAFETY: `base` is the controller's register BAR below 4 GiB.
    unsafe { read_volatile((base + offset) as *const u32) }
}

fn wr32(base: usize, offset: usize, value: u32) {
    // SAFETY: As `rd32`.
    unsafe { write_volatile((base + offset) as *mut u32, value) }
}

fn rd64(base: usize, offset: usize) -> u64 {
    // SAFETY: As `rd32`; the 64-bit registers are 8-byte aligned.
    unsafe { read_volatile((base + offset) as *const u64) }
}

fn wr64(base: usize, offset: usize, value: u64) {
    // SAFETY: As `rd64`.
    unsafe { write_volatile((base + offset) as *mut u64, value) }
}

fn spin(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..100_000_000u32 {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Waits for the next completion on `cq` and advances its head and phase.
fn wait(
    cq: usize,
    head: &mut usize,
    phase: &mut bool,
    doorbell_offset: usize,
    base: usize,
) -> Option<Completion> {
    let ready = spin(|| {
        // SAFETY: The completion queue memory belongs to the driver. DW3 holds
        // the command identifier and the status field; the phase bit is bit 0
        // of that field, at bit 16 of DW3.
        let status = unsafe { read_volatile((cq + *head * CQE_BYTES + 12) as *const u32) };
        (status >> 16 & 1 != 0) == *phase
    });
    if !ready {
        return None;
    }
    // SAFETY: The completion entry was written by the controller.
    let status = unsafe { read_volatile((cq + *head * CQE_BYTES + 12) as *const u32) };
    // SAFETY: As above; the command-specific DW0 starts the entry.
    let dw0 = unsafe { read_volatile((cq + *head * CQE_BYTES) as *const u32) };
    let cid = u16::try_from(status & 0xffff).unwrap_or(0);
    // Both the status code and status code type must indicate success.
    let code = u16::try_from(status >> 17 & 0x7ff).unwrap_or(0x7ff);
    *head = (*head + 1) % QUEUE_ENTRIES;
    if *head == 0 {
        *phase = !*phase;
    }
    wr32(base, doorbell_offset, *head as u32);
    Some(Completion { cid, code, dw0 })
}

/// A controller with its admin queue and one I/O queue pair.
pub(super) struct Device {
    base: usize,
    stride: usize,
    admin_sq: usize,
    admin_cq: usize,
    io_sq: usize,
    io_cq: usize,
    admin_head: usize,
    admin_tail: usize,
    admin_phase: bool,
    io_head: usize,
    io_tail: usize,
    io_phase: bool,
    cid: u16,
    sectors: u64,
    /// Quarantine this controller's DMA page permanently on lost completion.
    buffer: Option<usize>,
    cached_lba: Option<u32>,
}

impl Device {
    /// Resets the controller, creates the queues and reads the namespace size.
    pub(super) fn open() -> Option<Self> {
        Self::open_at(find()?)
    }

    /// Opens the controller described by `function`.
    pub(super) fn open_at(function: pci::Function) -> Option<Self> {
        let base = map_bar(function)?;
        let cap = rd64(base, CAP);
        let stride = 4usize << ((cap >> 32) & 0xf);
        // Disable the controller and wait for it to acknowledge.
        wr32(base, CC, rd32(base, CC) & !CCR_EN);
        if !spin(|| rd32(base, CSTS) & CSTS_RDY == 0) {
            return fail("disable");
        }
        let admin_sq = super::xhci::dma(QUEUE_ENTRIES * SQE_BYTES, 4096)?;
        let admin_cq = super::xhci::dma(QUEUE_ENTRIES * CQE_BYTES, 4096)?;
        let io_sq = super::xhci::dma(QUEUE_ENTRIES * SQE_BYTES, 4096)?;
        let io_cq = super::xhci::dma(QUEUE_ENTRIES * CQE_BYTES, 4096)?;
        let buffer = super::xhci::dma(4096, 4096)?;
        let mut device = Self {
            base,
            stride,
            admin_sq,
            admin_cq,
            io_sq,
            io_cq,
            admin_head: 0,
            admin_tail: 0,
            admin_phase: true,
            io_head: 0,
            io_tail: 0,
            io_phase: true,
            cid: 0,
            sectors: 0,
            buffer: Some(buffer),
            cached_lba: None,
        };
        // Admin queue: 32 entries of 64-byte commands and 16-byte completions.
        let entries = QUEUE_ENTRIES as u32 - 1;
        wr32(base, AQA, entries | entries << 16);
        wr64(base, ASQ, admin_sq as u64);
        wr64(base, ACQ, admin_cq as u64);
        // IOSQES=6 (64 bytes), IOCQES=4 (16 bytes), enable.
        wr32(base, CC, 6 << 16 | 4 << 20 | CCR_EN);
        if !spin(|| rd32(base, CSTS) & CSTS_RDY != 0) {
            return fail("enable");
        }
        // Identify the controller and namespace 1. The Identify payload arrives
        // in a 4 KiB DMA buffer.
        let identify = super::xhci::dma(4096, 4096)?;
        if device.identify(0, CNS_CONTROLLER, identify).is_none() {
            return fail("identify controller");
        }
        if device.identify(1, CNS_NAMESPACE, identify).is_none() {
            return fail("identify namespace");
        }
        // NSZE is the namespace capacity in logical blocks.
        // SAFETY: The Identify payload was written by the controller.
        let nsze = unsafe { read_volatile(identify as *const u64) };
        // FLBAS selects the LBA format; that entry's LBADS gives log2 bytes.
        // SAFETY: Offset 26 and the LBA format table are inside the payload.
        let flbas = unsafe { read_volatile((identify + 26) as *const u8) };
        let lbaf = usize::from(flbas & 0xf);
        // The LBA format entry is { MS: u16, LBADS: u8, RP: u8 }.
        // SAFETY: As above.
        let lbads = unsafe { read_volatile((identify + 128 + lbaf * 4 + 2) as *const u8) };
        if lbads != 9 || nsze == 0 {
            // The block interface uses 512-byte sectors; other formats are not
            // mapped yet.
            return fail("namespace format");
        }
        device.sectors = nsze;
        // Ask for one I/O queue pair, then create its completion and submission
        // queues. The returned counts are not needed beyond success.
        if device
            .admin(ADMIN_SET_FEATURES, 0, 0, FEAT_NUMBER_OF_QUEUES, 0, 0, 0)
            .is_none()
        {
            return fail("set features");
        }
        let qid = 1u32;
        if device
            .admin(
                ADMIN_CREATE_CQ,
                0,
                io_cq as u64,
                qid | entries << 16,
                1,
                0,
                0,
            )
            .is_none()
        {
            return fail("create cq");
        }
        if device
            .admin(
                ADMIN_CREATE_SQ,
                0,
                io_sq as u64,
                qid | entries << 16,
                1 | qid << 16,
                0,
                0,
            )
            .is_none()
        {
            return fail("create sq");
        }
        Some(device)
    }

    /// Issue whole-sector transfers of at most one DMA page each.
    pub(super) fn write_sectors(&mut self, mut lba: u64, input: &[u8]) -> Result<(), i64> {
        if !input.len().is_multiple_of(SECTOR_SIZE)
            || (input.len() / SECTOR_SIZE) as u64 > self.sectors.saturating_sub(lba)
        {
            return Err(-errno::EINVAL);
        }
        let buffer = self.buffer.ok_or(-errno::EIO)?;
        self.cached_lba = None;
        for chunk in input.chunks(SECTORS_PER_PAGE as usize * SECTOR_SIZE) {
            let count = (chunk.len() / SECTOR_SIZE) as u32;
            // SAFETY: Each transfer fits the controller-owned DMA page. Wait
            // for completion before reusing it for the next transfer.
            unsafe {
                core::ptr::copy_nonoverlapping(chunk.as_ptr(), buffer as *mut u8, chunk.len());
            }
            self.io(
                IO_WRITE,
                1,
                buffer as u64,
                lba as u32,
                (lba >> 32) as u32,
                count - 1,
            )
            .ok_or(-errno::EIO)?;
            lba += u64::from(count);
        }
        Ok(())
    }

    pub(super) fn read_only(&self) -> bool {
        false
    }

    fn identify(&mut self, nsid: u32, cns: u32, buffer: usize) -> Option<()> {
        self.admin(ADMIN_IDENTIFY, nsid, buffer as u64, cns, 0, 0, 0)?;
        Some(())
    }

    fn doorbell(&self, qid: u32, tail: u32) {
        let offset = DOORBELL_BASE + (qid as usize * 2) * self.stride;
        wr32(self.base, offset, tail);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one command has a fixed set of SQE fields"
    )]
    fn admin(
        &mut self,
        opcode: u8,
        nsid: u32,
        prp1: u64,
        cdw10: u32,
        cdw11: u32,
        cdw12: u32,
        cdw13: u32,
    ) -> Option<u32> {
        let cid = self.cid;
        self.cid = self.cid.wrapping_add(1);
        let sqe = self.admin_sq + self.admin_tail * SQE_BYTES;
        // SAFETY: The admin submission queue memory belongs to this driver.
        unsafe {
            for word in 0..(SQE_BYTES / 4) {
                write_volatile((sqe + word * 4) as *mut u32, 0);
            }
            write_volatile(sqe as *mut u32, u32::from(opcode) | u32::from(cid) << 16);
            write_volatile((sqe + 4) as *mut u32, nsid);
            write_volatile((sqe + 24) as *mut u64, prp1);
            write_volatile((sqe + 40) as *mut u32, cdw10);
            write_volatile((sqe + 44) as *mut u32, cdw11);
            write_volatile((sqe + 48) as *mut u32, cdw12);
            write_volatile((sqe + 52) as *mut u32, cdw13);
        }
        // The controller may read the entry as soon as the doorbell lands, so
        // publish every store to it first.
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.admin_tail = (self.admin_tail + 1) % QUEUE_ENTRIES;
        self.doorbell(0, self.admin_tail as u32);
        let (cq, base, stride) = (self.admin_cq, self.base, self.stride);
        let doorbell = DOORBELL_BASE + stride;
        let Some(completion) = wait(
            cq,
            &mut self.admin_head,
            &mut self.admin_phase,
            doorbell,
            base,
        ) else {
            super::serial("HATOS x86 nvme admin timeout\r\n");
            return None;
        };
        if completion.code != 0 || completion.cid != cid {
            super::serial("HATOS x86 nvme admin op=");
            super::serial_hex(u64::from(opcode));
            super::serial(" code=");
            super::serial_hex(u64::from(completion.code));
            super::serial(" cid=");
            super::serial_hex(u64::from(completion.cid));
            super::serial(" want=");
            super::serial_hex(u64::from(cid));
            super::serial("\r\n");
            return None;
        }
        Some(completion.dw0)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one command has a fixed set of SQE fields"
    )]
    fn io(
        &mut self,
        opcode: u8,
        nsid: u32,
        prp1: u64,
        cdw10: u32,
        cdw11: u32,
        cdw12: u32,
    ) -> Option<()> {
        self.buffer?;
        let cid = self.cid;
        self.cid = self.cid.wrapping_add(1);
        let sqe = self.io_sq + self.io_tail * SQE_BYTES;
        // SAFETY: The I/O submission queue memory belongs to this driver.
        unsafe {
            for word in 0..(SQE_BYTES / 4) {
                write_volatile((sqe + word * 4) as *mut u32, 0);
            }
            write_volatile(sqe as *mut u32, u32::from(opcode) | u32::from(cid) << 16);
            write_volatile((sqe + 4) as *mut u32, nsid);
            write_volatile((sqe + 24) as *mut u64, prp1);
            write_volatile((sqe + 40) as *mut u32, cdw10);
            write_volatile((sqe + 44) as *mut u32, cdw11);
            write_volatile((sqe + 48) as *mut u32, cdw12);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.io_tail = (self.io_tail + 1) % QUEUE_ENTRIES;
        self.doorbell(1, self.io_tail as u32);
        let (cq, base, stride) = (self.io_cq, self.base, self.stride);
        let doorbell = DOORBELL_BASE + 3 * stride;
        let Some(completion) = wait(cq, &mut self.io_head, &mut self.io_phase, doorbell, base)
            .filter(|entry| entry.cid == cid)
        else {
            // A timeout or unrelated completion does not end DMA. The pool
            // never recycles pages. Refuse even cached reads until reset.
            self.buffer = None;
            self.cached_lba = None;
            super::serial("HATOS x86 nvme lost completion; controller offline\r\n");
            return None;
        };
        if completion.code != 0 {
            super::serial("HATOS x86 nvme io op=");
            super::serial_hex(u64::from(opcode));
            super::serial(" code=");
            super::serial_hex(u64::from(completion.code));
            super::serial("\r\n");
            return None;
        }
        Some(())
    }
}

impl BlockDevice for Device {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        if u64::from(lba) >= self.sectors {
            return Err(-errno::EINVAL);
        }
        let buffer = self.buffer.ok_or(-errno::EIO)?;
        let index = lba % SECTORS_PER_PAGE;
        let first = lba - index;
        if self.cached_lba != Some(first) {
            self.cached_lba = None;
            let remaining = self.sectors - u64::from(first);
            let count = u32::try_from(remaining)
                .unwrap_or(u32::MAX)
                .min(SECTORS_PER_PAGE);
            // NLB is zero-based. Never cross the end of the namespace.
            self.io(IO_READ, 1, buffer as u64, first, 0, count - 1)
                .ok_or(-errno::EIO)?;
            self.cached_lba = Some(first);
        }
        // SAFETY: The checked LBA is in the completed read, within the DMA page.
        let source = buffer + index as usize * SECTOR_SIZE;
        unsafe {
            core::ptr::copy_nonoverlapping(source as *const u8, buf.as_mut_ptr(), SECTOR_SIZE);
        }
        Ok(())
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.write_sectors(u64::from(lba), buf)
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.io(IO_FLUSH, 1, 0, 0, 0, 0).ok_or(-errno::EIO)
    }

    fn sector_count(&self) -> u64 {
        self.sectors
    }
}

/// Identifies a controller without touching the media; used by hardware
/// discovery.
pub(super) fn probe(function: pci::Function) -> Option<u64> {
    if function.class != CLASS_NVME {
        return None;
    }
    Device::open_at(function).map(|device| device.sectors)
}

/// Reports the step that stopped a controller from opening.
fn fail(step: &str) -> Option<Device> {
    super::serial("HATOS x86 nvme open failed: ");
    super::serial(step);
    super::serial("\r\n");
    None
}
