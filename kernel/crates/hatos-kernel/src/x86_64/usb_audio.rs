//! USB Audio Class 1.0 playback on the x86-64 xHCI controller (issue #390, T070).
//!
//! `xhci.rs` probes the device, selects its 48 kHz stereo S16LE alternate setting
//! (`kernel_core::usb_class::select_uac1_alt`), and configures the isochronous OUT
//! endpoint. This module owns the PCM feed behind `/dev/hatos-pcm`: it stages the
//! written frames, cuts them into one packet per service interval with
//! `kernel_core::usb_class::IsoCadence`, and queues one isochronous TRB per packet
//! through the ring model in `kernel_core::xhci_iso`. It depends only on kernel-core
//! logic for its arithmetic. Only full-speed devices are supported. One device is
//! attached at a time.

use super::{clock, serial, serial_hex};
use crate::sync::SpinLock;
use alloc::collections::VecDeque;
use core::{
    hint::spin_loop,
    ptr::{read_volatile, write_volatile},
    sync::atomic::{AtomicBool, Ordering, fence},
};
use kernel_core::abi::errno;
use kernel_core::usb_class::{IsoCadence, IsoSpeed, PcmFrameLayout, packet_bytes};
use kernel_core::xhci_iso::{
    CommandTrb, FrameSchedule, IsoCompletion, IsoOutRing, RecoveryResult, classify_iso_completion,
    frame_of_mfindex, isoch_trb, link_control, recover_iso_endpoint,
};

/// Usable TRB slots in the isochronous ring; index 15 holds the Link TRB.
pub(super) const RING_USABLE: usize = 15;
/// Bytes between packet buffers, enough for the largest full-speed isochronous packet.
pub(super) const PACKET_STRIDE: usize = 1024;
/// Packets in flight at most (8 ms of audio at 1 ms service intervals).
const DEPTH: usize = 8;
/// Bytes staged from `write` before the writer waits for the controller.
const STAGE_LIMIT: usize = 16 * 1024;
/// A writer waits this long (nanoseconds) without a completion before it gives up.
const STALL_NS: i128 = 2_000_000_000;
/// Sampling rate fixed by the request: 48 kHz stereo S16LE.
const RATE: u32 = 48_000;

/// Where the xHCI driver put a configured isochronous OUT endpoint.
#[derive(Clone, Copy)]
pub(super) struct Endpoint {
    pub(super) slot: u32,
    /// Device context index of the OUT endpoint (twice its number).
    pub(super) dci: u32,
    /// TRB ring of [`RING_USABLE`] + 1 entries, `PACKET_STRIDE` buffers after `buffers`.
    pub(super) ring: usize,
    pub(super) buffers: usize,
    /// Doorbell register for this slot.
    pub(super) doorbell: usize,
    /// MFINDEX register in the runtime register space.
    pub(super) mfindex: usize,
    pub(super) max_packet: u16,
    pub(super) b_interval: u8,
}

/// The attached device's stream state.
struct Sink {
    endpoint: Endpoint,
    layout: PcmFrameLayout,
    cadence: IsoCadence,
    ring: IsoOutRing,
    schedule: FrameSchedule,
    /// PCM bytes accepted but not yet sent.
    staged: VecDeque<u8>,
    failed: bool,
    /// Pending xHCI Reset Endpoint + Set TR Dequeue Pointer recovery (#550).
    needs_recovery: bool,
    /// Completions whose packet was lost (missed service, overrun, transaction error).
    lost: u32,
    /// Successful xHCI endpoint recoveries performed on this stream (#550).
    recoveries: u32,
    /// Packets the controller completed.
    completed: u64,
    /// Bytes sent in packets.
    sent: u64,
}

static SINK: SpinLock<Option<Sink>> = SpinLock::new(None);
static CLAIMED: AtomicBool = AtomicBool::new(false);

/// Registers a configured endpoint. Returns `false` when another device is already
/// attached, or when the cadence for 48 kHz stereo does not fit the endpoint.
pub(super) fn attach(endpoint: Endpoint) -> bool {
    let mut guard = SINK.lock();
    if guard.is_some() {
        serial("HATOS USB audio: second playback device ignored\r\n");
        return false;
    }
    let Ok(layout) = PcmFrameLayout::new(2, 2) else {
        return false;
    };
    let Ok(cadence) = IsoCadence::new(IsoSpeed::Full, endpoint.b_interval, RATE) else {
        return false;
    };
    let packet = cadence.max_samples() as usize * layout.frame_bytes();
    if packet > usize::from(endpoint.max_packet) || packet > PACKET_STRIDE {
        return false;
    }
    // Full-speed bInterval counts frames: the schedule steps by 2^(bInterval-1).
    let interval_frames = 1u16 << (endpoint.b_interval.max(1) - 1);
    *guard = Some(Sink {
        endpoint,
        layout,
        cadence,
        ring: IsoOutRing::new(RING_USABLE, DEPTH),
        schedule: FrameSchedule::new(interval_frames),
        staged: VecDeque::new(),
        failed: false,
        needs_recovery: false,
        lost: 0,
        recoveries: 0,
        completed: 0,
        sent: 0,
    });
    serial("HATOS USB audio: playback ready slot=");
    serial_hex(u64::from(endpoint.slot));
    serial(" dci=");
    serial_hex(u64::from(endpoint.dci));
    serial(" mps=");
    serial_hex(u64::from(endpoint.max_packet));
    serial("\r\n");
    true
}

/// Forgets the device on `slot` after it disconnects.
pub(super) fn detach(slot: u32) {
    let mut guard = SINK.lock();
    if guard
        .as_ref()
        .is_some_and(|sink| sink.endpoint.slot == slot)
    {
        *guard = None;
        serial("HATOS USB audio: device removed\r\n");
    }
}

/// Whether a playback device is attached and healthy.
pub(super) fn available() -> bool {
    SINK.lock().as_ref().is_some_and(|sink| !sink.failed)
}

/// Called from the xHCI event path with a transfer event for this endpoint.
/// `trb` is the completed TRB's address (or 0 for Ring Overrun/Underrun) and
/// `code` its completion code.
pub(super) fn complete(slot: u32, dci: u32, trb: u64, code: u8) {
    let mut guard = SINK.lock();
    let Some(sink) = guard.as_mut() else {
        return;
    };
    if sink.endpoint.slot != slot || sink.endpoint.dci != dci {
        return;
    }
    let ring = sink.endpoint.ring as u64;
    let completed = trb
        .checked_sub(ring)
        .filter(|offset| offset % 16 == 0 && offset / 16 < RING_USABLE as u64)
        .and_then(|offset| sink.ring.complete_through((offset / 16) as usize));
    match classify_iso_completion(code) {
        IsoCompletion::Done => {
            if let Some(count) = completed {
                sink.completed += count as u64;
            }
        }
        IsoCompletion::Recover => {
            if let Some(count) = completed {
                sink.completed += count as u64;
            }
            sink.lost += 1;
            sink.needs_recovery = true;
        }
        IsoCompletion::Lost => {
            if let Some(count) = completed {
                sink.completed += count as u64;
            }
            if completed.is_some() || trb == 0 {
                sink.lost += 1;
            }
        }
        IsoCompletion::Fatal => {
            sink.failed = true;
            sink.needs_recovery = false;
            serial("HATOS USB audio: endpoint failed code=");
            serial_hex(u64::from(code));
            serial("\r\n");
        }
    }
}

/// Whether the attached playback endpoint `(slot, dci)` has a pending xHCI recovery (#550).
pub(super) fn needs_recovery(slot: u32, dci: u32) -> bool {
    SINK.lock().as_ref().is_some_and(|sink| {
        sink.endpoint.slot == slot
            && sink.endpoint.dci == dci
            && sink.needs_recovery
            && !sink.failed
    })
}

/// Executes Reset Endpoint (with Stop Endpoint fallback) and Set TR Dequeue Pointer
/// for `(slot, dci)` via `submit`, returning `true` if recovery succeeded (#550).
pub(super) fn recover_with(
    slot: u32,
    dci: u32,
    submit: impl FnMut(CommandTrb) -> Option<u8>,
) -> bool {
    let mut guard = SINK.lock();
    let Some(sink) = guard.as_mut() else {
        return false;
    };
    if sink.endpoint.slot != slot || sink.endpoint.dci != dci || !sink.needs_recovery || sink.failed
    {
        return false;
    }
    match recover_iso_endpoint(
        slot,
        dci,
        sink.endpoint.ring as u64,
        &mut sink.ring,
        &mut sink.schedule,
        submit,
    ) {
        RecoveryResult::Recovered { .. } => {
            sink.needs_recovery = false;
            sink.recoveries += 1;
            serial("HATOS USB audio: recovered slot=");
            serial_hex(u64::from(slot));
            serial(" dci=");
            serial_hex(u64::from(dci));
            serial("\r\n");
            true
        }
        RecoveryResult::Failed { command, code } => {
            sink.needs_recovery = false;
            sink.failed = true;
            serial("HATOS USB audio: recovery failed cmd=");
            serial_hex(u64::from(command));
            serial(" code=");
            serial_hex(u64::from(code));
            serial("\r\n");
            false
        }
    }
}

impl Sink {
    /// Frame number of the controller now.
    fn now_frame(&self) -> u16 {
        // SAFETY: `mfindex` is the runtime MFINDEX register of the running controller,
        // which the xHCI driver mapped below 4 GiB.
        frame_of_mfindex(unsafe { read_volatile(self.endpoint.mfindex as *const u32) })
    }

    /// Bytes in the packet the cadence would send next.
    fn next_packet_bytes(&self) -> usize {
        let mut peek = self.cadence.clone();
        packet_bytes(peek.next_samples(), self.layout)
    }

    /// Queues one isochronous TRB per full packet that the ring has room for.
    fn send_ready(&mut self) {
        if self.failed || self.needs_recovery {
            return;
        }
        let now = self.now_frame();
        let mut last = None;
        loop {
            let bytes = self.next_packet_bytes();
            if bytes > usize::from(self.endpoint.max_packet) || self.staged.len() < bytes {
                break;
            }
            let Some(slot) = self.ring.queue() else {
                break;
            };
            self.cadence.next_samples();
            let buffer = self.endpoint.buffers + slot.index * PACKET_STRIDE;
            for offset in 0..bytes {
                let byte = self.staged.pop_front().unwrap_or(0);
                // SAFETY: `buffer..buffer + bytes` lies in packet buffer `slot.index`, which
                // the ring model says is not in flight, and `bytes` is at most PACKET_STRIDE.
                unsafe { write_volatile((buffer + offset) as *mut u8, byte) };
            }
            let frame = self.schedule.next_frame_id(now);
            // IOC every fourth TRB keeps the event ring short. The last TRB of each
            // batch also raises one, so every queued packet completes with an event.
            let trb = isoch_trb(
                buffer as u64,
                bytes as u32,
                frame,
                slot.index % 4 == 3,
                slot.cycle,
            );
            let at = self.endpoint.ring + slot.index * 16;
            // SAFETY: `at` is usable TRB `slot.index` of the endpoint ring, and the controller
            // does not read it until the doorbell rings below. The cycle word is written last.
            unsafe {
                write_volatile(at as *mut u64, trb.buffer);
                write_volatile((at + 8) as *mut u32, trb.status);
                write_volatile((at + 12) as *mut u32, trb.control);
            }
            if slot.link_needed {
                let link = self.endpoint.ring + RING_USABLE * 16;
                // SAFETY: The Link TRB at index RING_USABLE points back to the ring start.
                unsafe {
                    write_volatile(link as *mut u64, self.endpoint.ring as u64);
                    write_volatile((link + 8) as *mut u32, 0);
                    write_volatile((link + 12) as *mut u32, link_control(slot.cycle));
                }
            }
            self.sent += bytes as u64;
            last = Some(at);
        }
        if let Some(at) = last {
            // SAFETY: `at` is the TRB queued last. The controller has not seen it yet
            // (no doorbell), so setting its IOC bit is safe.
            unsafe {
                let control = read_volatile((at + 12) as *const u32);
                write_volatile(
                    (at + 12) as *mut u32,
                    control | kernel_core::xhci_iso::TRB_IOC,
                );
            }
            fence(Ordering::SeqCst);
            // SAFETY: The doorbell register of this slot; writing the endpoint's DCI starts it.
            unsafe { write_volatile(self.endpoint.doorbell as *mut u32, self.endpoint.dci) };
        }
    }
}

/// Pumps the xHCI controller's event ring while a writer waits for ring room (#552).
/// Any HID reports completed on the shared controller are buffered inside `xhci` until
/// polled by the input path, keeping playback independent of PS/2 input code.
fn pump_wait(stall: &mut Option<(u64, i128)>) -> Result<(), i64> {
    super::xhci::pump_events();
    let now = clock::time_ns(1).map_err(|_| -errno::EIO)?;
    let progress = SINK.lock().as_ref().map_or(0, |sink| {
        sink.completed.saturating_add(u64::from(sink.recoveries))
    });
    match *stall {
        Some((count, since)) if count == progress => {
            if now - since > STALL_NS {
                return Err(-errno::EIO);
            }
        }
        _ => *stall = Some((progress, now)),
    }
    spin_loop();
    Ok(())
}

/// Stages `input` and sends the packets the ring has room for. A write larger than the
/// staging area is taken in pieces, and the writer waits for the controller between them.
/// Returns the number of bytes accepted, which is all of `input` unless an error occurs.
pub(super) fn write(input: &[u8]) -> Result<usize, i64> {
    let mut stall = None;
    let mut accepted = 0;
    while accepted < input.len() {
        let room = {
            let mut guard = SINK.lock();
            let sink = guard.as_mut().ok_or(-errno::ENODEV)?;
            if sink.failed {
                return Err(-errno::EIO);
            }
            sink.send_ready();
            let room = STAGE_LIMIT.saturating_sub(sink.staged.len());
            if room > 0 {
                let take = room.min(input.len() - accepted);
                sink.staged
                    .extend(input[accepted..accepted + take].iter().copied());
                accepted += take;
                sink.send_ready();
            }
            room
        };
        if room == 0 {
            pump_wait(&mut stall)?;
        }
    }
    Ok(accepted)
}

/// `/dev/hatos-pcm` opened on the USB device. Only one writer may hold it.
pub(super) struct Playback;

impl Playback {
    pub(super) fn open() -> Result<Self, i64> {
        if !available() {
            return Err(-errno::ENODEV);
        }
        if CLAIMED.swap(true, Ordering::Acquire) {
            return Err(-errno::EBUSY);
        }
        Ok(Self)
    }

    pub(super) fn write(&mut self, input: &[u8]) -> Result<usize, i64> {
        write(input)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        // Pad the last partial packet with silence, send it, and wait until every
        // queued packet has completed, so the audio is out before the file closes.
        let mut stall = None;
        loop {
            let mut guard = SINK.lock();
            let Some(sink) = guard.as_mut() else {
                break;
            };
            if sink.failed {
                break;
            }
            if sink.staged.is_empty() {
                if sink.ring.in_flight() == 0 && !sink.needs_recovery {
                    serial("HATOS USB audio: drained bytes=");
                    serial_hex(sink.sent);
                    serial(" lost=");
                    serial_hex(u64::from(sink.lost));
                    serial("\r\n");
                    break;
                }
            } else {
                while sink.staged.len() < sink.next_packet_bytes() {
                    sink.staged.push_back(0);
                }
                sink.send_ready();
            }
            drop(guard);
            if pump_wait(&mut stall).is_err() {
                serial("HATOS USB audio: drain timed out\r\n");
                break;
            }
        }
        CLAIMED.store(false, Ordering::Release);
    }
}

// The ring is 15 TRBs plus a Link TRB (the 16 entries Memory allocates), and a
// full-speed isochronous packet is at most 1023 bytes. The kernel crate is no_std,
// so these checks are compile-time assertions, not host tests.
const _: () = assert!(RING_USABLE + 1 == 16);
const _: () = assert!(PACKET_STRIDE >= 1023);
