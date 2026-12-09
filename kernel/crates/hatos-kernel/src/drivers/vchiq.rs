//! Bare-metal BCM2835/BCM2837 `VideoCore` IV `VCHIQ` transport driver (`0x3f00_b840`).
//!
//! Implements the shared-memory slot ring, doorbell signaling (`BELL0`/`BELL2`),
//! `CONNECT` handshake, service `OPEN`/`OPENACK`, `DATA` messaging, and contiguous
//! `PAGELIST_WRITE` `BULK_TX` transfers against the Raspberry Pi 3 B firmware over a
//! 2 MiB hardware-coherent (`Normal-NC`) DMA block.
#![expect(
    unsafe_code,
    reason = "VCHIQ communicates with VideoCore IV via volatile doorbell MMIO and coherent shared memory"
)]
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "VCHIQ wire protocol uses fixed 32-bit signed/unsigned slot offsets and sizes bounded by 1 MiB"
)]

use crate::{arch, drivers::mailbox, kprintln, mm, sync::IrqSpinLock};
use alloc::{collections::VecDeque, format, string::String, vec::Vec};
use core::{
    mem::size_of,
    ptr::{read_volatile, write_volatile},
    sync::atomic::{AtomicBool, Ordering},
};
use kernel_core::vchiq_mmal::{
    VCHIQ_SLOT_MASK, VCHIQ_SLOT_SIZE, VchiqOpen, encode_contiguous_pagelist_entry,
    vchiq_calc_stride, vchiq_fourcc, vchiq_make_msg, vchiq_msg_dstport, vchiq_msg_srcport,
    vchiq_msg_type, vchiq_rx_admit, vchiq_rx_header, vchiq_rx_stride, vchiq_tx_recycled,
    vchiq_tx_slot,
};

const VCHIQ_PA: u64 = 0x3f00_b840;
const BELL0: usize = 0x00; // VC -> ARM doorbell status (read clears)
const BELL2: usize = 0x08; // ARM -> VC doorbell (write 0 triggers VC IRQ)

const VC_BUS_UNCACHED_BASE: u32 = 0xc000_0000;

const VCHIQ_MAGIC: i32 = vchiq_fourcc(b'V', b'C', b'H', b'I');
const VCHIQ_VERSION: i16 = 8;
const VCHIQ_VERSION_MIN: i16 = 3;
const VCHIQ_MAX_SLOTS: usize = 128;
const VCHIQ_MAX_SLOTS_PER_SIDE: usize = 64;
const VCHIQ_SLOT_QUEUE_MASK: usize = VCHIQ_MAX_SLOTS_PER_SIDE - 1;
const DEBUG_MAX: usize = 11;

const VCHIQ_SLOT_ZERO_SLOTS: usize = 1;
const NUM_DATA_SLOTS: usize = 64;
const TOTAL_SLOTS: usize = VCHIQ_SLOT_ZERO_SLOTS + NUM_DATA_SLOTS; // 65 slots = 260 KiB

const SLOT_MEM_BYTES: usize = TOTAL_SLOTS * VCHIQ_SLOT_SIZE; // 0x4_1000
const MAX_FRAGMENTS: i32 = 64;
const FRAGMENT_SIZE: usize = 128;
const FRAGMENTS_OFFSET: usize = SLOT_MEM_BYTES; // 0x4_1000
const FRAGMENTS_BYTES: usize = (MAX_FRAGMENTS as usize) * FRAGMENT_SIZE; // 0x2000
const PAGELIST_OFFSET: usize = FRAGMENTS_OFFSET + FRAGMENTS_BYTES; // 0x4_3000
const BULK_TX_OFFSET: usize = PAGELIST_OFFSET + VCHIQ_SLOT_SIZE; // 0x4_4000

/// Maximum single bulk transmit payload size supported by the coherent staging buffer (1 MiB).
pub const BULK_TX_MAX_BYTES: usize = 1024 * 1024;

const MSG_PADDING: i32 = 0;
const MSG_CONNECT: i32 = 1;
const MSG_OPEN: i32 = 2;
const MSG_OPENACK: i32 = 3;
const MSG_CLOSE: i32 = 4;
const MSG_DATA: i32 = 5;
const MSG_BULK_TX: i32 = 7;
const MSG_BULK_TX_DONE: i32 = 9;
const MSG_PAUSE: i32 = 10;
const MSG_REMOTE_USE: i32 = 12;
const MSG_REMOTE_USE_ACTIVE: i32 = 14;

const PAGELIST_WRITE: u16 = 0;

/// Construct a VCHIQ big-endian `FourCC` (used in `VCHIQ_MSG_OPEN`).
#[must_use]
pub const fn make_fourcc(a: u8, b: u8, c: u8, d: u8) -> i32 {
    vchiq_fourcc(a, b, c, d)
}

const fn make_msg(msg_type: i32, srcport: u16, dstport: u16) -> i32 {
    vchiq_make_msg(msg_type, srcport, dstport)
}

const fn msg_type(msgid: i32) -> i32 {
    vchiq_msg_type(msgid)
}

const fn msg_srcport(msgid: i32) -> u16 {
    vchiq_msg_srcport(msgid)
}

const fn msg_dstport(msgid: i32) -> u16 {
    vchiq_msg_dstport(msgid)
}

const fn calc_stride(size: usize) -> usize {
    vchiq_calc_stride(size)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RemoteEvent {
    armed: i32,
    fired: i32,
    _unused: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VchiqSlotInfo {
    use_count: i16,
    release_count: i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VchiqSharedState {
    initialised: i32,
    slot_first: i32,
    slot_last: i32,
    slot_sync: i32,
    trigger: RemoteEvent,
    tx_pos: i32,
    recycle: RemoteEvent,
    slot_queue_recycle: i32,
    sync_trigger: RemoteEvent,
    sync_release: RemoteEvent,
    slot_queue: [i32; VCHIQ_MAX_SLOTS_PER_SIDE],
    debug: [i32; DEBUG_MAX],
}

#[repr(C)]
struct VchiqSlotZero {
    magic: i32,
    version: i16,
    version_min: i16,
    slot_zero_size: i32,
    slot_size: i32,
    max_slots: i32,
    max_slots_per_side: i32,
    platform_data: [i32; 2],
    master: VchiqSharedState,
    slave: VchiqSharedState,
    slots: [VchiqSlotInfo; VCHIQ_MAX_SLOTS],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VchiqHeader {
    msgid: i32,
    size: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VchiqOpenPayload {
    fourcc: i32,
    client_id: i32,
    version: i16,
    version_min: i16,
}

#[repr(C)]
struct VchiqPagelist {
    length: u32,
    transfer_type: u16,
    offset: u16,
    addrs: [u32; 1],
}

const _: () = assert!(size_of::<RemoteEvent>() == 12);
const _: () = assert!(size_of::<VchiqSharedState>() == 372);
const _: () = assert!(size_of::<VchiqSlotZero>() == 1288);
const _: () = assert!(size_of::<VchiqSlotZero>() <= VCHIQ_SLOT_SIZE);
const _: () = assert!(size_of::<VchiqHeader>() == 8);
const _: () = assert!(size_of::<VchiqOpenPayload>() == 12);

/// Open VCHIQ service handle.
#[derive(Debug, Clone, Copy)]
pub struct ServiceHandle {
    pub local_port: u16,
    pub remote_port: u16,
    #[expect(
        dead_code,
        reason = "Retained for diagnostics and future protocol version checks"
    )]
    pub peer_version: i16,
}

struct VchiqState {
    ready: bool,
    connected: bool,
    vc_version: i16,
    regs_va: usize,
    base_pa: u64,
    base_va: usize,
    base_bus: u32,
    local_tx_pos: usize,
    slot_queue_available: usize,
    rx_pos: usize,
    next_local_port: u16,
    open: VchiqOpen,
    /// Bulk TX completion counter & last `actual` byte count.
    bulk_tx_done_seq: u64,
    bulk_tx_last_actual: i32,
    /// Incoming `MSG_DATA` queue (`(dstport, payload)`).
    rx_messages: VecDeque<(u16, Vec<u8>)>,
    rx_bytes: usize,
    open_ports: Vec<u16>,
    closing_ports: Vec<u16>,
    /// Counters for `/proc/vchiq`.
    tx_msgs: u64,
    rx_msgs: u64,
    bulk_tx_count: u64,
    bulk_tx_bytes: u64,
}

impl VchiqState {
    const fn empty() -> Self {
        Self {
            ready: false,
            connected: false,
            vc_version: 0,
            regs_va: 0,
            base_pa: 0,
            base_va: 0,
            base_bus: 0,
            local_tx_pos: 0,
            slot_queue_available: 0,
            rx_pos: 0,
            next_local_port: 1,
            open: VchiqOpen::new(),
            bulk_tx_done_seq: 0,
            bulk_tx_last_actual: 0,
            rx_messages: VecDeque::new(),
            rx_bytes: 0,
            open_ports: Vec::new(),
            closing_ports: Vec::new(),
            tx_msgs: 0,
            rx_msgs: 0,
            bulk_tx_count: 0,
            bulk_tx_bytes: 0,
        }
    }

    fn slot_zero(&self) -> *mut VchiqSlotZero {
        self.base_va as *mut VchiqSlotZero
    }

    fn slot_ptr(&self, slot_idx: usize) -> *mut u8 {
        (self.base_va + slot_idx * VCHIQ_SLOT_SIZE) as *mut u8
    }

    fn ring_vc_doorbell(&self) {
        arch::dsb_sy();
        // SAFETY: `regs_va + BELL2` is the BCM2835 VCHIQ ARM->VC doorbell register.
        unsafe {
            write_volatile((self.regs_va + BELL2) as *mut u32, 0);
        }
    }

    fn clear_arm_doorbell(&self) {
        // SAFETY: Reading `BELL0` acknowledges and clears pending VC->ARM doorbells.
        let _ = unsafe { read_volatile((self.regs_va + BELL0) as *const u32) };
    }

    fn signal_remote_event(&self, event_ptr: *mut RemoteEvent) {
        arch::dsb_sy();
        // SAFETY: `event_ptr` points into the Normal-NC coherent `VchiqSlotZero`.
        unsafe {
            write_volatile(&raw mut (*event_ptr).fired, 1);
            arch::dsb_sy();
            if read_volatile(&raw const (*event_ptr).armed) != 0 {
                self.ring_vc_doorbell();
            }
        }
    }

    fn reap_recycled_tx_slots(&mut self) {
        let sz = self.slot_zero();
        // SAFETY: `sz` points to our coherent `VchiqSlotZero`.
        let recycle = unsafe { read_volatile(&raw const (*sz).slave.slot_queue_recycle) };
        let available = self.slot_queue_available as u32;
        let submitted = (self.local_tx_pos / VCHIQ_SLOT_SIZE) as u32;
        if let Some(count) = vchiq_tx_recycled(available, submitted, recycle as u32) {
            for n in 0..count {
                let idx = (available.wrapping_add(n) as usize) & VCHIQ_SLOT_QUEUE_MASK;
                // SAFETY: idx is within the shared queue.
                let slot = unsafe { read_volatile(&raw const (*sz).slave.slot_queue[idx]) };
                if vchiq_tx_slot(slot).is_none() {
                    return;
                }
            }
            self.slot_queue_available = available.wrapping_add(count) as usize;
        }
    }

    fn try_send_msg(&mut self, msgid: i32, payload: &[u8]) -> Result<(), ()> {
        let stride = calc_stride(payload.len());
        if stride > VCHIQ_SLOT_SIZE {
            return Err(());
        }

        self.reap_recycled_tx_slots();

        let sz = self.slot_zero();
        let mut tx_pos = self.local_tx_pos;
        let slot_space = VCHIQ_SLOT_SIZE - (tx_pos & VCHIQ_SLOT_MASK);

        if stride > slot_space {
            // Pad out the remainder of the current TX slot.
            let slot_q_idx = (tx_pos / VCHIQ_SLOT_SIZE) & VCHIQ_SLOT_QUEUE_MASK;
            // SAFETY: `slot_q_idx < 64` indexes `slave.slot_queue`.
            let slot_idx = vchiq_tx_slot(unsafe {
                read_volatile(&raw const (*sz).slave.slot_queue[slot_q_idx])
            })
            .ok_or(())?;
            let hdr_ptr =
                (self.slot_ptr(slot_idx) as usize + (tx_pos & VCHIQ_SLOT_MASK)) as *mut VchiqHeader;
            // SAFETY: `hdr_ptr` is 8-byte aligned within our coherent TX slot.
            unsafe {
                write_volatile(&raw mut (*hdr_ptr).msgid, make_msg(MSG_PADDING, 0, 0));
                write_volatile(
                    &raw mut (*hdr_ptr).size,
                    (slot_space - size_of::<VchiqHeader>()) as u32,
                );
            }
            tx_pos += slot_space;
        }

        if (tx_pos & VCHIQ_SLOT_MASK) == 0 {
            let needed_slot = tx_pos / VCHIQ_SLOT_SIZE;
            if needed_slot >= self.slot_queue_available {
                // Flush the previous slot to VC and tell caller to retry after polling.
                self.local_tx_pos = tx_pos;
                arch::dsb_sy();
                // SAFETY: Coherent `slave.tx_pos` write followed by remote trigger signal.
                let trigger_ptr = unsafe {
                    write_volatile(&raw mut (*sz).slave.tx_pos, tx_pos as i32);
                    &raw mut (*sz).master.trigger
                };
                self.signal_remote_event(trigger_ptr);
                return Err(());
            }
        }

        let slot_q_idx = (tx_pos / VCHIQ_SLOT_SIZE) & VCHIQ_SLOT_QUEUE_MASK;
        // SAFETY: `slot_q_idx < 64` indexes `slave.slot_queue`.
        let slot_idx =
            vchiq_tx_slot(unsafe { read_volatile(&raw const (*sz).slave.slot_queue[slot_q_idx]) })
                .ok_or(())?;
        let offset = tx_pos & VCHIQ_SLOT_MASK;
        let hdr_ptr = (self.slot_ptr(slot_idx) as usize + offset) as *mut VchiqHeader;
        let data_ptr = (hdr_ptr as usize + size_of::<VchiqHeader>()) as *mut u8;

        // SAFETY: `offset + stride <= VCHIQ_SLOT_SIZE` inside our coherent TX slot.
        unsafe {
            for (i, &b) in payload.iter().enumerate() {
                write_volatile(data_ptr.add(i), b);
            }
            write_volatile(&raw mut (*hdr_ptr).size, payload.len() as u32);
            write_volatile(&raw mut (*hdr_ptr).msgid, msgid);
        }

        tx_pos += stride;
        self.local_tx_pos = tx_pos;
        arch::dsb_sy();
        // SAFETY: Coherent `slave.tx_pos` update + `master.trigger` doorbell.
        let trigger_ptr = unsafe {
            write_volatile(&raw mut (*sz).slave.tx_pos, tx_pos as i32);
            &raw mut (*sz).master.trigger
        };
        self.tx_msgs = self.tx_msgs.wrapping_add(1);
        self.signal_remote_event(trigger_ptr);
        Ok(())
    }

    fn mark_closing(&mut self, port: u16) {
        if !self.closing_ports.contains(&port) {
            if self.closing_ports.len() >= 64 {
                self.closing_ports.remove(0);
            }
            self.closing_ports.push(port);
        }
    }

    fn clear_closing(&mut self, port: u16) {
        self.closing_ports.retain(|&p| p != port);
    }

    fn close_rx_port(&mut self, dst: u16) {
        self.open.close(dst);
        self.open_ports.retain(|port| *port != dst);
        self.rx_messages.retain(|(port, data)| {
            if *port == dst {
                self.rx_bytes -= data.len();
                false
            } else {
                true
            }
        });
    }

    fn enqueue_rx(&mut self, dst: u16, data_ptr: *const u8, bounded: usize) {
        if vchiq_rx_admit(
            self.open_ports.contains(&dst),
            self.rx_messages.len(),
            self.rx_bytes,
            bounded,
        ) {
            let mut buf = Vec::with_capacity(bounded);
            for i in 0..bounded {
                // SAFETY: The caller bounds the payload within the coherent RX slot.
                buf.push(unsafe { read_volatile(data_ptr.add(i)) });
            }
            self.rx_bytes += bounded;
            self.rx_messages.push_back((dst, buf));
            self.rx_msgs = self.rx_msgs.wrapping_add(1);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "RX validation and dispatch share one bounded slot walk"
    )]
    fn poll_rx(&mut self) -> bool {
        if !self.ready {
            return false;
        }
        self.clear_arm_doorbell();

        let sz = self.slot_zero();
        arch::dsb_sy();
        // SAFETY: Coherent read of `master.tx_pos`.
        let remote_tx_pos = unsafe { read_volatile(&raw const (*sz).master.tx_pos) } as u32;
        if !remote_tx_pos.is_multiple_of(size_of::<VchiqHeader>() as u32) {
            return false;
        }
        self.reap_recycled_tx_slots();
        let mut progressed = false;

        while self.rx_pos as u32 != remote_tx_pos {
            let slot_q_idx = (self.rx_pos / VCHIQ_SLOT_SIZE) & VCHIQ_SLOT_QUEUE_MASK;
            // SAFETY: `slot_q_idx < 64` indexes coherent `master.slot_queue`.
            let raw_slot = unsafe { read_volatile(&raw const (*sz).master.slot_queue[slot_q_idx]) };
            let Some(slot_idx) = vchiq_rx_header(raw_slot, self.rx_pos as u32, remote_tx_pos)
            else {
                break;
            };
            let offset = self.rx_pos & VCHIQ_SLOT_MASK;
            let hdr_ptr = (self.slot_ptr(slot_idx) as usize + offset) as *const VchiqHeader;
            // SAFETY: `hdr_ptr` lies within VideoCore's populated RX slot.
            let (msgid, size) = unsafe {
                (
                    read_volatile(&raw const (*hdr_ptr).msgid),
                    read_volatile(&raw const (*hdr_ptr).size) as usize,
                )
            };

            let Some(stride) = vchiq_rx_stride(self.rx_pos as u32, remote_tx_pos, size) else {
                break;
            };
            progressed = true;
            let data_ptr = (hdr_ptr as usize + size_of::<VchiqHeader>()) as *const u8;
            let mtype = msg_type(msgid);
            let src = msg_srcport(msgid);
            let dst = msg_dstport(msgid);

            match mtype {
                MSG_CONNECT => {
                    // SAFETY: Coherent read of negotiated `version`.
                    self.vc_version = unsafe { read_volatile(&raw const (*sz).version) };
                    self.connected = true;
                }
                MSG_OPENACK => {
                    let peer_ver = if size >= 2 {
                        // SAFETY: Payload length checked `>= 2`.
                        unsafe {
                            let b0 = read_volatile(data_ptr);
                            let b1 = read_volatile(data_ptr.add(1));
                            i16::from_le_bytes([b0, b1])
                        }
                    } else {
                        0
                    };
                    if self.open.ack(dst, src, peer_ver) {
                        self.open_ports.push(dst);
                    }
                }
                MSG_CLOSE => {
                    self.clear_closing(dst);
                    self.close_rx_port(dst);
                }
                MSG_DATA => {
                    self.enqueue_rx(dst, data_ptr, size);
                }
                MSG_BULK_TX_DONE => {
                    let actual = if size >= 4 {
                        // SAFETY: Payload length checked `>= 4`.
                        unsafe {
                            let bytes = [
                                read_volatile(data_ptr),
                                read_volatile(data_ptr.add(1)),
                                read_volatile(data_ptr.add(2)),
                                read_volatile(data_ptr.add(3)),
                            ];
                            i32::from_le_bytes(bytes)
                        }
                    } else {
                        -1
                    };
                    self.bulk_tx_last_actual = actual;
                    self.bulk_tx_done_seq = self.bulk_tx_done_seq.wrapping_add(1);
                }
                MSG_REMOTE_USE => {
                    let _ = self.try_send_msg(make_msg(MSG_REMOTE_USE_ACTIVE, 0, 0), &[]);
                }
                MSG_PAUSE => {
                    let _ = self.try_send_msg(make_msg(MSG_PAUSE, 0, 0), &[]);
                }
                _ => {}
            }

            self.rx_pos = (self.rx_pos as u32).wrapping_add(stride as u32) as usize;

            if (self.rx_pos & VCHIQ_SLOT_MASK) == 0 {
                // Recycle the completed RX slot back to VideoCore immediately.
                // SAFETY: Coherent update of `master.slot_queue` + `slot_queue_recycle`.
                let recycle_ptr = unsafe {
                    let rec = read_volatile(&raw const (*sz).master.slot_queue_recycle);
                    let idx = (rec as usize) & VCHIQ_SLOT_QUEUE_MASK;
                    write_volatile(&raw mut (*sz).master.slot_queue[idx], slot_idx as i32);
                    arch::dsb_sy();
                    write_volatile(
                        &raw mut (*sz).master.slot_queue_recycle,
                        rec.wrapping_add(1),
                    );
                    &raw mut (*sz).master.recycle
                };
                self.signal_remote_event(recycle_ptr);
            }
        }

        progressed
    }
}

static VCHIQ: IrqSpinLock<VchiqState> = IrqSpinLock::new(VchiqState::empty());
static VCHIQ_READY: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    let freq = arch::cntfrq_el0().max(1);
    arch::cntpct_el0().saturating_mul(1000) / freq
}

fn delay_poll_step() {
    crate::drivers::audio::poll_periodic();
    for _ in 0..256 {
        core::hint::spin_loop();
    }
}

/// Probe and initialize `VideoCore` IV `VCHIQ` transport over a 2 MiB coherent block.
///
/// On QEMU `-M raspi3b`, the stub mailbox does not implement `TAG_VCHIQ_INIT` (`0x0004_8010`),
/// so initialization exits cleanly without affecting QEMU boots.
#[expect(
    clippy::too_many_lines,
    reason = "Sequential VCHIQ slot-zero setup, mailbox registration, and CONNECT handshake"
)]
pub fn init() {
    let Some(base_pa) = mm::alloc_coherent_2m() else {
        kprintln!("vchiq: coherent 2 MiB allocation failed");
        return;
    };
    let Ok(base_pa32) = u32::try_from(base_pa) else {
        kprintln!("vchiq: physical base {base_pa:#x} exceeds 32-bit VC bus address");
        return;
    };
    let virt_base = mm::phys_to_virt(base_pa);
    let base_bus = VC_BUS_UNCACHED_BASE | base_pa32;
    let regs_va = mm::phys_to_virt(VCHIQ_PA);

    // Populate VchiqSlotZero inside slot 0 of the coherent block.
    let sz = virt_base as *mut VchiqSlotZero;
    let first_data_slot = VCHIQ_SLOT_ZERO_SLOTS as i32; // 1
    let half = (NUM_DATA_SLOTS / 2) as i32; // 32

    // SAFETY: `base_va..base_va+2MiB` is freshly zeroed Normal-NC coherent RAM.
    unsafe {
        write_volatile(&raw mut (*sz).magic, VCHIQ_MAGIC);
        write_volatile(&raw mut (*sz).version, VCHIQ_VERSION);
        write_volatile(&raw mut (*sz).version_min, VCHIQ_VERSION_MIN);
        write_volatile(
            &raw mut (*sz).slot_zero_size,
            size_of::<VchiqSlotZero>() as i32,
        );
        write_volatile(&raw mut (*sz).slot_size, VCHIQ_SLOT_SIZE as i32);
        write_volatile(&raw mut (*sz).max_slots, VCHIQ_MAX_SLOTS as i32);
        write_volatile(
            &raw mut (*sz).max_slots_per_side,
            VCHIQ_MAX_SLOTS_PER_SIDE as i32,
        );
        write_volatile(
            &raw mut (*sz).platform_data[0],
            (base_bus + FRAGMENTS_OFFSET as u32) as i32,
        );
        write_volatile(&raw mut (*sz).platform_data[1], MAX_FRAGMENTS);

        // Master (VideoCore) owns slots 1..=32 (sync=1, data=2..=32).
        write_volatile(&raw mut (*sz).master.slot_sync, first_data_slot);
        write_volatile(&raw mut (*sz).master.slot_first, first_data_slot + 1);
        write_volatile(&raw mut (*sz).master.slot_last, first_data_slot + half - 1);

        // Slave (ARM) owns slots 33..=64 (sync=33, data=34..=64).
        let slave_sync = first_data_slot + half;
        let slave_first = slave_sync + 1;
        let slave_last = first_data_slot + (NUM_DATA_SLOTS as i32) - 1;
        write_volatile(&raw mut (*sz).slave.slot_sync, slave_sync);
        write_volatile(&raw mut (*sz).slave.slot_first, slave_first);
        write_volatile(&raw mut (*sz).slave.slot_last, slave_last);

        let mut avail = 0usize;
        for s in slave_first..=slave_last {
            write_volatile(&raw mut (*sz).slave.slot_queue[avail], s);
            avail += 1;
        }
        write_volatile(&raw mut (*sz).slave.tx_pos, 0);
        write_volatile(&raw mut (*sz).slave.slot_queue_recycle, avail as i32);
        write_volatile(&raw mut (*sz).slave.sync_release.fired, 1);
        write_volatile(&raw mut (*sz).slave.debug[0], DEBUG_MAX as i32);

        // Mark ARM's sync slot empty (VCHIQ_MSGID_PADDING).
        let sync_hdr = (virt_base + (slave_sync as usize) * VCHIQ_SLOT_SIZE) as *mut VchiqHeader;
        write_volatile(&raw mut (*sync_hdr).msgid, 0);
        write_volatile(&raw mut (*sync_hdr).size, 0);

        arch::dsb_sy();
        write_volatile(&raw mut (*sz).slave.initialised, 1);
        arch::dsb_sy();
    }

    if !mailbox::vchiq_init(base_bus) {
        kprintln!("vchiq: unavailable (firmware mailbox TAG_VCHIQ_INIT not supported)");
        return;
    }

    // Wait up to 400 ms for VideoCore to initialize `master.initialised` (real Pi 3 B completes
    // in < 1 ms; QEMU's stub mailbox never sets it so QEMU boots cleanly without stalling).
    let start = now_ms();
    let mut vc_init = false;
    while now_ms().saturating_sub(start) < 400 {
        arch::dsb_sy();
        // SAFETY: Coherent read of `master.initialised`.
        if unsafe { read_volatile(&raw const (*sz).master.initialised) } != 0 {
            vc_init = true;
            break;
        }
        delay_poll_step();
    }
    if !vc_init {
        kprintln!("vchiq: unavailable (VideoCore master did not initialize)");
        return;
    }

    {
        let mut st = VCHIQ.lock();
        st.ready = true;
        st.regs_va = regs_va;
        st.base_pa = base_pa;
        st.base_va = virt_base;
        st.base_bus = base_bus;
        st.slot_queue_available = (NUM_DATA_SLOTS / 2) - 1; // 31 slots (34..=64)
        let _ = st.try_send_msg(make_msg(MSG_CONNECT, 0, 0), &[]);
    }

    // Wait up to 2 s for VideoCore's `MSG_CONNECT` reply.
    let conn_start = now_ms();
    let mut connected = false;
    let mut vc_ver = 0i16;
    while now_ms().saturating_sub(conn_start) < 2000 {
        {
            let mut st = VCHIQ.lock();
            let _ = st.poll_rx();
            if st.connected {
                connected = true;
                vc_ver = st.vc_version;
                break;
            }
        }
        delay_poll_step();
    }

    if !connected {
        kprintln!("vchiq: timeout waiting for VideoCore CONNECT handshake");
        return;
    }

    VCHIQ_READY.store(true, Ordering::Release);
    kprintln!(
        "vchiq: connected pa={base_pa:#x} bus={base_bus:#x} vc_ver={vc_ver} slots={TOTAL_SLOTS}"
    );
}

/// Returns `true` when VCHIQ has completed the `CONNECT` handshake with `VideoCore` IV.
#[must_use]
pub fn is_ready() -> bool {
    VCHIQ_READY.load(Ordering::Acquire)
}

/// Send a message with retry if all 31 TX slots are temporarily waiting for VC recycle.
fn send_msg_blocking(msgid: i32, payload: &[u8], timeout_ms: u64) -> Result<(), &'static str> {
    let start = now_ms();
    loop {
        {
            let mut st = VCHIQ.lock();
            if !st.ready {
                return Err("vchiq not ready");
            }
            let _ = st.poll_rx();
            if st.try_send_msg(msgid, payload).is_ok() {
                return Ok(());
            }
        }
        if now_ms().saturating_sub(start) >= timeout_ms {
            return Err("vchiq tx slot timeout");
        }
        delay_poll_step();
    }
}

/// Open a VCHIQ service on `VideoCore` IV (e.g. `make_fourcc(b'm', b'm', b'a', b'l')`).
pub fn open_service(
    fourcc: i32,
    version: i16,
    version_min: i16,
) -> Result<ServiceHandle, &'static str> {
    let (local_port, token) = {
        let mut st = VCHIQ.lock();
        if !st.ready || !st.connected {
            return Err("vchiq not connected");
        }
        let VchiqState {
            open,
            next_local_port,
            open_ports,
            closing_ports,
            ..
        } = &mut *st;
        let (port, token) = open
            .reserve_next_free(next_local_port, |p| {
                open_ports.contains(&p) || closing_ports.contains(&p)
            })
            .ok_or("vchiq open already pending or ports exhausted")?;
        (port, token)
    };

    let payload = VchiqOpenPayload {
        fourcc,
        client_id: 1,
        version,
        version_min,
    };
    let mut bytes = [0u8; 12];
    bytes[0..4].copy_from_slice(&payload.fourcc.to_le_bytes());
    bytes[4..8].copy_from_slice(&payload.client_id.to_le_bytes());
    bytes[8..10].copy_from_slice(&payload.version.to_le_bytes());
    bytes[10..12].copy_from_slice(&payload.version_min.to_le_bytes());

    if let Err(error) = send_msg_blocking(make_msg(MSG_OPEN, local_port, 0), &bytes, 2000) {
        let mut st = VCHIQ.lock();
        if st.open.release(token) {
            st.close_rx_port(local_port);
        }
        return Err(error);
    }

    let start = now_ms();
    while now_ms().saturating_sub(start) < 2000 {
        {
            let mut st = VCHIQ.lock();
            let _ = st.poll_rx();
            if let Some(result) = st.open.result(token) {
                st.open.release(token);
                return if let Ok((remote, peer_ver)) = result {
                    Ok(ServiceHandle {
                        local_port,
                        remote_port: remote,
                        peer_version: peer_ver,
                    })
                } else {
                    st.close_rx_port(local_port);
                    Err("vchiq service rejected (CLOSE)")
                };
            }
        }
        delay_poll_step();
    }
    let mut st = VCHIQ.lock();
    if st.open.release(token) {
        st.close_rx_port(local_port);
        st.mark_closing(local_port);
    }
    drop(st);
    let _ = send_msg_blocking(make_msg(MSG_CLOSE, local_port, 0), &[], 200);
    Err("vchiq OPENACK timeout")
}

/// Close a service and discard any queued messages for it.
pub fn close_service(svc: ServiceHandle) -> Result<(), &'static str> {
    {
        let mut st = VCHIQ.lock();
        st.close_rx_port(svc.local_port);
        st.mark_closing(svc.local_port);
    }
    send_msg_blocking(
        make_msg(MSG_CLOSE, svc.local_port, svc.remote_port),
        &[],
        2000,
    )?;
    let start = now_ms();
    while now_ms().saturating_sub(start) < 100 {
        {
            let mut st = VCHIQ.lock();
            let _ = st.poll_rx();
            if !st.closing_ports.contains(&svc.local_port) {
                break;
            }
        }
        delay_poll_step();
    }
    Ok(())
}

/// Queue a `VCHIQ_MSG_DATA` message on an open service.
pub fn send_data(svc: ServiceHandle, payload: &[u8]) -> Result<(), &'static str> {
    send_msg_blocking(
        make_msg(MSG_DATA, svc.local_port, svc.remote_port),
        payload,
        3000,
    )
}

/// Poll VCHIQ RX slots and return the next queued `VCHIQ_MSG_DATA` payload for `svc`, if any.
#[must_use]
pub fn try_recv_data(svc: ServiceHandle) -> Option<Vec<u8>> {
    let mut st = VCHIQ.lock();
    if !st.ready {
        return None;
    }
    let _ = st.poll_rx();
    if let Some(pos) = st
        .rx_messages
        .iter()
        .position(|(dst, _)| *dst == svc.local_port)
    {
        let (_, data) = st.rx_messages.remove(pos)?;
        st.rx_bytes -= data.len();
        Some(data)
    } else {
        None
    }
}

/// Perform a synchronous contiguous `VCHIQ_MSG_BULK_TX` transfer (`PAGELIST_WRITE`).
///
/// `data.len()` must be `1..=BULK_TX_MAX_BYTES`; the wire transfer length is rounded up to a
/// 4-byte multiple with zero padding as required by MMAL `VideoCore` bulk transfers.
pub fn bulk_transmit(svc: ServiceHandle, data: &[u8]) -> Result<usize, &'static str> {
    if data.is_empty() || data.len() > BULK_TX_MAX_BYTES {
        return Err("bulk_transmit invalid length");
    }
    let aligned_len = (data.len() + 3) & !3;

    let (pagelist_bus, target_seq) = {
        let mut st = VCHIQ.lock();
        if !st.ready || !st.connected {
            return Err("vchiq not connected");
        }
        let bulk_va = (st.base_va + BULK_TX_OFFSET) as *mut u8;
        let bulk_bus = st.base_bus + (BULK_TX_OFFSET as u32);
        let pl_entry = encode_contiguous_pagelist_entry(bulk_bus, aligned_len)
            .ok_or("invalid pagelist span")?;
        let pl_va = (st.base_va + PAGELIST_OFFSET) as *mut VchiqPagelist;
        let pl_bus = st.base_bus + (PAGELIST_OFFSET as u32);

        // SAFETY: `bulk_va..bulk_va+aligned_len` and `pl_va` lie within our 2 MiB coherent block.
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), bulk_va, data.len());
            for i in data.len()..aligned_len {
                write_volatile(bulk_va.add(i), 0);
            }
            write_volatile(&raw mut (*pl_va).length, aligned_len as u32);
            write_volatile(&raw mut (*pl_va).transfer_type, PAGELIST_WRITE);
            write_volatile(&raw mut (*pl_va).offset, 0);
            write_volatile(&raw mut (*pl_va).addrs[0], pl_entry);
        }
        arch::dsb_sy();
        let next_seq = st.bulk_tx_done_seq.wrapping_add(1);
        st.bulk_tx_count = st.bulk_tx_count.wrapping_add(1);
        st.bulk_tx_bytes = st.bulk_tx_bytes.wrapping_add(aligned_len as u64);
        (pl_bus, next_seq)
    };

    let mut payload = [0u8; 8];
    payload[0..4].copy_from_slice(&pagelist_bus.to_le_bytes());
    payload[4..8].copy_from_slice(&(aligned_len as u32).to_le_bytes());
    send_msg_blocking(
        make_msg(MSG_BULK_TX, svc.local_port, svc.remote_port),
        &payload,
        3000,
    )?;

    let start = now_ms();
    while now_ms().saturating_sub(start) < 3000 {
        {
            let mut st = VCHIQ.lock();
            let _ = st.poll_rx();
            if st.bulk_tx_done_seq >= target_seq {
                let actual = st.bulk_tx_last_actual;
                if actual < 0 {
                    return Err("vchiq bulk_tx aborted by VideoCore");
                }
                return Ok(actual as usize);
            }
        }
        delay_poll_step();
    }
    Err("vchiq BULK_TX_DONE timeout")
}

/// Format `/proc/vchiq` diagnostic status.
#[must_use]
pub fn proc_status() -> String {
    let st = VCHIQ.lock();
    format!(
        "ready={}\nconnected={}\nvc_version={}\nslot_zero_pa={:#x}\nslot_zero_bus={:#x}\ntx_msgs={}\nrx_msgs={}\nlocal_tx_pos={}\nrx_pos={}\nbulk_tx_count={}\nbulk_tx_bytes={}\n",
        st.ready,
        st.connected,
        st.vc_version,
        st.base_pa,
        st.base_bus,
        st.tx_msgs,
        st.rx_msgs,
        st.local_tx_pos,
        st.rx_pos,
        st.bulk_tx_count,
        st.bulk_tx_bytes
    )
}
