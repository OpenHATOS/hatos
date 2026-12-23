//! xHCI encodings for isochronous OUT endpoints (issue #390, T068).
//!
//! Pure arithmetic and bit layouts shared by the x86 xHCI driver and the host
//! tests: the endpoint context Interval field, endpoint context words, isochronous
//! TRBs, frame-ID scheduling from MFINDEX, the in-flight ring model, and the
//! classification of completion codes (missed service and overrun are recoverable,
//! other errors are not). Field positions follow the xHCI register and TRB
//! layouts as used by Linux `xhci-mem.c`, `xhci.h` and `xhci-ring.c`.

/// Bus speed as the xHCI port status reports it (PORTSC speed field).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XhciSpeed {
    Full,
    Low,
    High,
    Super,
}

/// Endpoint timing class, which selects the Interval formula for full and low speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    Isochronous,
    Interrupt,
}

/// Refusals from [`interval_field`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntervalError {
    /// The speed or timing combination has no xHCI Interval rule (low-speed isochronous).
    Unsupported,
    /// bInterval is zero or too large for the speed's Interval field (0..=15).
    OutOfRange { b_interval: u8 },
}

/// Endpoint context Interval field for an endpoint with bInterval `b_interval`.
///
/// Units differ by speed. High and super speed count `2^(bInterval-1)` microframes.
/// Full-speed isochronous counts `2^(bInterval-1)` frames, which is `2^(bInterval+2)`
/// microframes, so the field is `bInterval + 2`. Full- and low-speed interrupt
/// endpoints use the largest power of two that does not exceed `bInterval * 8`
/// microframes, clamped to the 3..=10 range. Linux `xhci-mem.c` uses the same rules.
///
/// # Errors
/// Returns [`IntervalError::Unsupported`] for low-speed isochronous endpoints and
/// [`IntervalError::OutOfRange`] when bInterval cannot be encoded.
pub fn interval_field(
    speed: XhciSpeed,
    timing: Timing,
    b_interval: u8,
) -> Result<u8, IntervalError> {
    if b_interval == 0 {
        return Err(IntervalError::OutOfRange { b_interval });
    }
    match (speed, timing) {
        (XhciSpeed::Low, Timing::Isochronous) => Err(IntervalError::Unsupported),
        (XhciSpeed::Low | XhciSpeed::Full, Timing::Interrupt) => {
            let microframes = u32::from(b_interval) * 8;
            let exponent = microframes.ilog2().clamp(3, 10);
            // The clamp keeps the value in 3..=10, so the conversion is lossless.
            Ok(u8::try_from(exponent).unwrap_or(10))
        }
        (XhciSpeed::Full, Timing::Isochronous) => {
            if b_interval > 13 {
                Err(IntervalError::OutOfRange { b_interval })
            } else {
                Ok(b_interval + 2)
            }
        }
        (XhciSpeed::High | XhciSpeed::Super, _) => {
            if b_interval > 16 {
                Err(IntervalError::OutOfRange { b_interval })
            } else {
                Ok(b_interval - 1)
            }
        }
    }
}

/// Endpoint type value of an isochronous OUT endpoint (xHCI EP Type, bits 3..5 of DW1).
pub const EP_TYPE_ISOCH_OUT: u32 = 1;
/// Endpoint type value of an interrupt IN endpoint.
pub const EP_TYPE_INTERRUPT_IN: u32 = 7;

/// Endpoint context DW1: error count, endpoint type, max burst (0) and max packet size.
#[must_use]
pub fn endpoint_dw1(ep_type: u32, error_count: u32, max_packet: u16) -> u32 {
    (error_count & 3) << 1 | (ep_type & 7) << 3 | u32::from(max_packet) << 16
}

/// Endpoint context DW4: average TRB length and the low half of the max ESIT payload.
#[must_use]
pub fn endpoint_dw4(max_esit_payload: u16, average_trb_length: u16) -> u32 {
    u32::from(average_trb_length) | u32::from(max_esit_payload) << 16
}

/// Isochronous TRB type.
pub const TRB_TYPE_ISOCH: u32 = 5;
/// Link TRB type.
pub const TRB_TYPE_LINK: u32 = 6;
/// Reset Endpoint Command TRB type (xHCI §6.4.3.7).
pub const TRB_TYPE_RESET_ENDPOINT: u32 = 14;
/// Stop Endpoint Command TRB type (xHCI §6.4.3.8).
pub const TRB_TYPE_STOP_ENDPOINT: u32 = 15;
/// Set TR Dequeue Pointer Command TRB type (xHCI §6.4.3.9).
pub const TRB_TYPE_SET_TR_DEQUEUE: u32 = 16;
/// Interrupt-on-completion flag of a Transfer TRB.
pub const TRB_IOC: u32 = 1 << 5;
/// Frame-ID field modulus: frame numbers are 11 bits.
pub const FRAME_MODULUS: u16 = 2048;

/// xHCI Completion Code: Success.
pub const CC_SUCCESS: u8 = 1;
/// xHCI Completion Code: Short Packet.
pub const CC_SHORT_PACKET: u8 = 13;
/// xHCI Completion Code: Ring Underrun.
pub const CC_RING_UNDERRUN: u8 = 14;
/// xHCI Completion Code: Ring Overrun.
pub const CC_RING_OVERRUN: u8 = 15;
/// xHCI Completion Code: Context State Error.
pub const CC_CONTEXT_STATE_ERROR: u8 = 19;
/// xHCI Completion Code: Missed Service Error.
pub const CC_MISSED_SERVICE_ERROR: u8 = 23;

/// Parameter and control words of one xHCI Command Ring TRB (cycle bit added by the ring).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandTrb {
    pub parameter: u64,
    pub control: u32,
}

/// Encodes a Reset Endpoint Command TRB with `TSP = 0` so transfer state is cleared (#550).
#[must_use]
pub fn reset_endpoint_trb(slot: u32, dci: u32) -> CommandTrb {
    CommandTrb {
        parameter: 0,
        control: (slot & 0xff) << 24 | (dci & 0x1f) << 16 | TRB_TYPE_RESET_ENDPOINT << 10,
    }
}

/// Encodes a Stop Endpoint Command TRB with `SP = 0` (#550).
#[must_use]
pub fn stop_endpoint_trb(slot: u32, dci: u32) -> CommandTrb {
    CommandTrb {
        parameter: 0,
        control: (slot & 0xff) << 24 | (dci & 0x1f) << 16 | TRB_TYPE_STOP_ENDPOINT << 10,
    }
}

/// Encodes a Set TR Dequeue Pointer Command TRB pointing at 16-byte-aligned `dequeue_ptr`
/// with Dequeue Cycle State `dcs & 1` and `SCT = 0` (#550).
#[must_use]
pub fn set_tr_dequeue_trb(slot: u32, dci: u32, dequeue_ptr: u64, dcs: u32) -> CommandTrb {
    CommandTrb {
        parameter: (dequeue_ptr & !0xf) | u64::from(dcs & 1),
        control: (slot & 0xff) << 24 | (dci & 0x1f) << 16 | TRB_TYPE_SET_TR_DEQUEUE << 10,
    }
}

/// The three words of an isochronous TRB as the controller reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsochTrb {
    pub buffer: u64,
    /// Transfer length in bits 0..16, TD size zero, interrupter target zero.
    pub status: u32,
    /// Type, frame ID (or SIA), IOC, and the cycle bit.
    pub control: u32,
}

/// Encodes one isochronous OUT TRB that forms a whole TD on its own.
///
/// The TD size is zero because each packet is its own TD, so no chain bit is set.
/// The frame ID schedules the packet in that frame; SIA is not used, so the
/// schedule stays under software control.
#[must_use]
pub fn isoch_trb(buffer: u64, length: u32, frame_id: u16, ioc: bool, cycle: u32) -> IsochTrb {
    IsochTrb {
        buffer,
        status: length & 0x1_ffff,
        control: TRB_TYPE_ISOCH << 10
            | (u32::from(frame_id) % u32::from(FRAME_MODULUS)) << 20
            | if ioc { TRB_IOC } else { 0 }
            | cycle & 1,
    }
}

/// Control word of a Link TRB that points back to the ring start and toggles the cycle.
#[must_use]
pub fn link_control(cycle: u32) -> u32 {
    TRB_TYPE_LINK << 10 | 2 | cycle & 1
}

/// Frame number from the runtime MFINDEX register (bits 13:3 are the 1 ms frame).
#[must_use]
pub fn frame_of_mfindex(mfindex: u32) -> u16 {
    ((mfindex >> 3) & 0x7ff) as u16
}

/// Frames ahead of the current frame that a new packet is scheduled for after a restart.
pub const START_LEAD_FRAMES: u16 = 8;
/// Shortest lead accepted for a queued frame. A packet scheduled at or behind this
/// lead is treated as already missed.
pub const MIN_LEAD_FRAMES: u16 = 2;
/// Longest lead accepted. A queue that is further ahead than this has lost its place.
pub const MAX_LEAD_FRAMES: u16 = 64;

/// Frame-ID schedule for one isochronous OUT endpoint.
///
/// Each packet is placed `interval_frames` after the previous one. When the schedule
/// falls outside the window (it was never started, or the controller ran past it),
/// it restarts `START_LEAD_FRAMES` after the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSchedule {
    next: Option<u16>,
    interval_frames: u16,
    restarts: u32,
}

impl FrameSchedule {
    /// A schedule for an endpoint whose service interval is `interval_frames` frames.
    #[must_use]
    pub fn new(interval_frames: u16) -> Self {
        Self {
            next: None,
            interval_frames: interval_frames.max(1),
            restarts: 0,
        }
    }

    /// Frame ID for the next packet, given the current frame.
    pub fn next_frame_id(&mut self, now: u16) -> u16 {
        let now = now % FRAME_MODULUS;
        let lead = self
            .next
            .map(|next| (next + FRAME_MODULUS - now) % FRAME_MODULUS);
        let usable = lead.is_some_and(|lead| (MIN_LEAD_FRAMES..=MAX_LEAD_FRAMES).contains(&lead));
        if !usable {
            if self.next.is_some() {
                self.restarts += 1;
            }
            self.next = Some((now + START_LEAD_FRAMES) % FRAME_MODULUS);
        }
        let frame = self.next.unwrap_or(0);
        self.next = Some((frame + self.interval_frames) % FRAME_MODULUS);
        frame
    }

    /// How many times the schedule restarted after the first start.
    #[must_use]
    pub fn restarts(&self) -> u32 {
        self.restarts
    }

    /// Resets the schedule after an endpoint recovery so the next packet starts
    /// `START_LEAD_FRAMES` ahead of the current frame (#550).
    pub fn reset(&mut self) {
        if self.next.is_some() {
            self.restarts += 1;
        }
        self.next = None;
    }
}

/// What a completion code means for an isochronous OUT transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsoCompletion {
    /// The packet was sent (success, or a short packet on OUT).
    Done,
    /// Missed Service Error (23) or Ring Overrun (15): recover the endpoint with
    /// Reset Endpoint (falling back to Stop Endpoint when not Halted) and Set TR
    /// Dequeue Pointer before queueing new packets (#550).
    Recover,
    /// The packet was lost without requiring an endpoint reset (transaction error 4,
    /// ring underrun 14, or isoch buffer overrun 31).
    Lost,
    /// Any other code ends the stream.
    Fatal,
}

/// Completion code 1 is success, 13 a short packet. 15 (ring overrun) and 23
/// (missed service error) trigger endpoint recovery. 4 (USB transaction error),
/// 14 (ring underrun) and 31 (isoch buffer overrun) count a lost packet.
#[must_use]
pub fn classify_iso_completion(code: u8) -> IsoCompletion {
    match code {
        CC_SUCCESS | CC_SHORT_PACKET => IsoCompletion::Done,
        CC_RING_OVERRUN | CC_MISSED_SERVICE_ERROR => IsoCompletion::Recover,
        4 | CC_RING_UNDERRUN | 31 => IsoCompletion::Lost,
        _ => IsoCompletion::Fatal,
    }
}

/// In-flight bookkeeping for the isochronous OUT transfer ring.
///
/// The ring has `usable` TRB slots and one Link TRB at index `usable`. Each slot
/// carries one packet. Completions arrive in ring order, and an event for slot `i`
/// completes every slot from the oldest in-flight slot through `i`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoOutRing {
    usable: usize,
    depth: usize,
    head: usize,
    tail: usize,
    in_flight: usize,
    cycle: u32,
}

/// A slot handed out by [`IsoOutRing::queue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedSlot {
    /// TRB index (0..usable).
    pub index: usize,
    /// Cycle bit to write into this TRB.
    pub cycle: u32,
    /// True when this TRB was the last usable slot, so the Link TRB at `usable`
    /// must be written with `cycle` before the producer wraps.
    pub link_needed: bool,
}

impl IsoOutRing {
    /// A ring with `usable` slots and at most `depth` packets in flight.
    #[must_use]
    pub fn new(usable: usize, depth: usize) -> Self {
        Self {
            usable: usable.max(1),
            depth: depth.clamp(1, usable.max(1)),
            head: 0,
            tail: 0,
            in_flight: 0,
            // The first producer cycle is 1, matching the ring's initial dequeue state.
            cycle: 1,
        }
    }

    /// Whether another packet may be queued.
    #[must_use]
    pub fn has_room(&self) -> bool {
        self.in_flight < self.depth
    }

    /// Packets queued and not yet completed.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// Hand out the next slot, or `None` when the in-flight limit is reached.
    pub fn queue(&mut self) -> Option<QueuedSlot> {
        if !self.has_room() {
            return None;
        }
        let slot = QueuedSlot {
            index: self.head,
            cycle: self.cycle,
            link_needed: self.head + 1 == self.usable,
        };
        self.head += 1;
        if self.head == self.usable {
            self.head = 0;
            self.cycle ^= 1;
        }
        self.in_flight += 1;
        Some(slot)
    }

    /// Record a completion for slot `index`. Returns how many slots it completed, or
    /// `None` when `index` is not in flight (a stale or foreign event).
    pub fn complete_through(&mut self, index: usize) -> Option<usize> {
        if index >= self.usable {
            return None;
        }
        let count = (index + self.usable - self.tail) % self.usable + 1;
        if count > self.in_flight {
            return None;
        }
        self.tail = (index + 1) % self.usable;
        self.in_flight -= count;
        Some(count)
    }

    /// Returns the `(index, cycle)` where the next TRB will be enqueued.
    #[must_use]
    pub fn next_enqueue(&self) -> (usize, u32) {
        (self.head, self.cycle)
    }

    /// Abandons all remaining in-flight TRBs after the hardware TR Dequeue Pointer
    /// has been moved to the producer's `head`, returning `(head, cycle)` (#550).
    pub fn reset_to_head(&mut self) -> (usize, u32) {
        self.tail = self.head;
        self.in_flight = 0;
        (self.head, self.cycle)
    }
}

/// Outcome of [`recover_iso_endpoint`] (#550).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryResult {
    /// The endpoint was reset/stopped and its hardware TR Dequeue Pointer now matches
    /// `(next_index, dcs)` on the software ring.
    Recovered { next_index: usize, dcs: u32 },
    /// One of the recovery commands timed out (`code == 0`) or failed with `code`.
    Failed { command: u32, code: u8 },
}

/// Runs the xHCI isochronous endpoint recovery sequence for Missed Service (23) or
/// Ring Overrun (15):
///
/// 1. Submits Reset Endpoint (`TSP = 0`) to move a Halted endpoint to Stopped.
/// 2. If Reset Endpoint returns Context State Error (19) because an isochronous
///    endpoint stayed Running (or was already Stopped), submits Stop Endpoint.
/// 3. Submits Set TR Dequeue Pointer targeting the producer's next enqueue slot
///    and cycle state.
/// 4. On success, advances `ring` to `head` (`in_flight = 0`) and resets `schedule`.
///
/// `submit` sends one [`CommandTrb`] on the controller command ring and returns its
/// completion code (`None` on timeout).
pub fn recover_iso_endpoint(
    slot: u32,
    dci: u32,
    ring_base: u64,
    ring: &mut IsoOutRing,
    schedule: &mut FrameSchedule,
    mut submit: impl FnMut(CommandTrb) -> Option<u8>,
) -> RecoveryResult {
    match submit(reset_endpoint_trb(slot, dci)) {
        Some(CC_SUCCESS) => {}
        Some(CC_CONTEXT_STATE_ERROR) => match submit(stop_endpoint_trb(slot, dci)) {
            Some(CC_SUCCESS | CC_CONTEXT_STATE_ERROR) => {}
            code => {
                return RecoveryResult::Failed {
                    command: TRB_TYPE_STOP_ENDPOINT,
                    code: code.unwrap_or(0),
                };
            }
        },
        code => {
            return RecoveryResult::Failed {
                command: TRB_TYPE_RESET_ENDPOINT,
                code: code.unwrap_or(0),
            };
        }
    }

    let (next_index, dcs) = ring.next_enqueue();
    let dequeue_ptr = ring_base + (next_index as u64) * 16;
    match submit(set_tr_dequeue_trb(slot, dci, dequeue_ptr, dcs)) {
        Some(CC_SUCCESS) => {
            ring.reset_to_head();
            schedule.reset();
            RecoveryResult::Recovered { next_index, dcs }
        }
        code => RecoveryResult::Failed {
            command: TRB_TYPE_SET_TR_DEQUEUE,
            code: code.unwrap_or(0),
        },
    }
}

/// USB HID boot-protocol keyboard identifier.
pub const HID_PROTOCOL_KEYBOARD: u8 = 1;
/// Capacity of the xHCI-owned pending HID report queue used when non-input drivers
/// (such as USB audio) pump the shared xHCI event ring (#552).
pub const HID_QUEUE_CAPACITY: usize = 64;

/// A completed USB HID boot report buffered by the xHCI event-ring pump until the
/// input subsystem polls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidReport {
    pub source: u8,
    pub protocol: u8,
    pub len: u8,
    pub data: [u8; 8],
}

const EMPTY_HID_REPORT: HidReport = HidReport {
    source: 0,
    protocol: 0,
    len: 0,
    data: [0; 8],
};

impl HidReport {
    /// Builds a fixed-size report copy from up to 8 bytes.
    #[must_use]
    pub fn new(source: u8, protocol: u8, bytes: &[u8]) -> Self {
        let count = bytes.len().min(8);
        let mut data = [0u8; 8];
        data[..count].copy_from_slice(&bytes[..count]);
        // `count <= 8`, so the conversion to `u8` is lossless.
        #[allow(clippy::cast_possible_truncation)]
        Self {
            source,
            protocol,
            len: count as u8,
            data,
        }
    }

    /// The valid payload bytes of the report.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.data[..usize::from(self.len).min(8)]
    }
}

/// Bounded FIFO buffer for completed USB HID reports drained by the xHCI event pump (#552).
///
/// When full, non-keyboard reports never displace buffered keyboard reports: the oldest
/// non-keyboard entry is evicted instead (or the incoming non-keyboard report is dropped if
/// every slot holds a keyboard report). Incoming keyboard reports evict the oldest
/// non-keyboard entry first, falling back to the oldest entry.
#[derive(Debug, Clone)]
pub struct HidReportQueue<const N: usize = HID_QUEUE_CAPACITY> {
    slots: [HidReport; N],
    head: usize,
    len: usize,
}

impl<const N: usize> Default for HidReportQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> HidReportQueue<N> {
    /// An empty report queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [EMPTY_HID_REPORT; N],
            head: 0,
            len: 0,
        }
    }

    /// Number of buffered reports waiting to be delivered.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the queue has no buffered reports.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn slot_index(&self, offset: usize) -> usize {
        (self.head + offset) % N
    }

    fn remove_at(&mut self, offset: usize) {
        if offset == 0 {
            self.head = (self.head + 1) % N;
            self.len -= 1;
            return;
        }
        for i in offset..(self.len - 1) {
            let dst = self.slot_index(i);
            let src = self.slot_index(i + 1);
            self.slots[dst] = self.slots[src];
        }
        self.len -= 1;
    }

    /// Buffers `report`. Returns `false` only when the queue is full of keyboard reports
    /// and a non-keyboard report is dropped to preserve them.
    pub fn push(&mut self, report: HidReport) -> bool {
        if N == 0 {
            return false;
        }
        if self.len == N {
            let oldest_non_kbd = (0..self.len).find(|&offset| {
                self.slots[self.slot_index(offset)].protocol != HID_PROTOCOL_KEYBOARD
            });
            if let Some(offset) = oldest_non_kbd {
                self.remove_at(offset);
            } else if report.protocol == HID_PROTOCOL_KEYBOARD {
                self.remove_at(0);
            } else {
                return false;
            }
        }
        let tail = self.slot_index(self.len);
        self.slots[tail] = report;
        self.len += 1;
        true
    }

    /// Removes and returns the oldest buffered report, if any.
    pub fn pop(&mut self) -> Option<HidReport> {
        if self.len == 0 {
            return None;
        }
        let report = self.slots[self.head];
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(report)
    }

    /// Discards every buffered report belonging to `source`, preserving the FIFO order of
    /// reports from other sources (used when a USB HID device disconnects).
    pub fn purge_source(&mut self, source: u8) {
        let mut kept = 0;
        for offset in 0..self.len {
            let report = self.slots[self.slot_index(offset)];
            if report.source != source {
                let dst = self.slot_index(kept);
                self.slots[dst] = report;
                kept += 1;
            }
        }
        self.len = kept;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_speed_isochronous_interval_counts_frames_not_microframes() {
        // Issue #537: bInterval 4 is 8 frames (8 ms), so the field is 6 (2^6 microframes).
        assert_eq!(
            interval_field(XhciSpeed::Full, Timing::Isochronous, 4),
            Ok(6)
        );
        // bInterval 1 is one frame: 2^3 microframes.
        assert_eq!(
            interval_field(XhciSpeed::Full, Timing::Isochronous, 1),
            Ok(3)
        );
        assert_eq!(
            interval_field(XhciSpeed::Full, Timing::Isochronous, 13),
            Ok(15)
        );
        assert_eq!(
            interval_field(XhciSpeed::Full, Timing::Isochronous, 14),
            Err(IntervalError::OutOfRange { b_interval: 14 })
        );
    }

    #[test]
    fn full_speed_interrupt_keeps_the_microframe_log_rule() {
        assert_eq!(interval_field(XhciSpeed::Full, Timing::Interrupt, 1), Ok(3));
        assert_eq!(
            interval_field(XhciSpeed::Full, Timing::Interrupt, 10),
            Ok(6)
        );
        assert_eq!(
            interval_field(XhciSpeed::Full, Timing::Interrupt, 255),
            Ok(10)
        );
        assert_eq!(interval_field(XhciSpeed::Low, Timing::Interrupt, 10), Ok(6));
    }

    #[test]
    fn high_and_super_speed_use_the_exponent_for_both_timings() {
        assert_eq!(
            interval_field(XhciSpeed::High, Timing::Isochronous, 4),
            Ok(3)
        );
        assert_eq!(interval_field(XhciSpeed::High, Timing::Interrupt, 1), Ok(0));
        assert_eq!(
            interval_field(XhciSpeed::Super, Timing::Isochronous, 16),
            Ok(15)
        );
        assert_eq!(
            interval_field(XhciSpeed::High, Timing::Isochronous, 17),
            Err(IntervalError::OutOfRange { b_interval: 17 })
        );
    }

    #[test]
    fn zero_interval_and_low_speed_isochronous_are_refused() {
        assert_eq!(
            interval_field(XhciSpeed::Full, Timing::Interrupt, 0),
            Err(IntervalError::OutOfRange { b_interval: 0 })
        );
        assert_eq!(
            interval_field(XhciSpeed::Low, Timing::Isochronous, 1),
            Err(IntervalError::Unsupported)
        );
    }

    #[test]
    fn isochronous_out_endpoint_words() {
        // EP type 1 with no error retries (isochronous endpoints never retry), max packet 200.
        assert_eq!(EP_TYPE_ISOCH_OUT, 1);
        assert_eq!(endpoint_dw1(EP_TYPE_ISOCH_OUT, 0, 200), 0x8 | 0xc8 << 16);
        assert_eq!(
            endpoint_dw1(EP_TYPE_INTERRUPT_IN, 3, 64),
            3 << 1 | 7 << 3 | 64 << 16
        );
        assert_eq!(endpoint_dw4(200, 192), 0xc0 | 0xc8 << 16);
    }

    #[test]
    fn isoch_trb_carries_length_frame_and_cycle() {
        let trb = isoch_trb(0x1234_5000, 192, 0x7ff, true, 1);
        assert_eq!(trb.buffer, 0x1234_5000);
        assert_eq!(trb.status, 192);
        assert_eq!((trb.control >> 10) & 0x3f, 5);
        assert_eq!((trb.control >> 20) & 0x7ff, 0x7ff);
        assert_eq!(trb.control & TRB_IOC, TRB_IOC);
        assert_eq!(trb.control & 1, 1);
        // No IOC and cycle 0; frame ids wrap at 2048; TD size and SIA stay zero.
        let plain = isoch_trb(0, 4, 2050, false, 0);
        assert_eq!(plain.control, 2 << 20 | 5 << 10);
        assert_eq!(plain.status >> 17, 0);
    }

    #[test]
    fn link_trb_toggles_cycle() {
        assert_eq!(link_control(1), 6 << 10 | 2 | 1);
        assert_eq!(link_control(0), 6 << 10 | 2);
    }

    #[test]
    fn frame_comes_from_mfindex_bits_13_to_3() {
        assert_eq!(frame_of_mfindex(0), 0);
        assert_eq!(frame_of_mfindex(0x3fff), 0x7ff);
        assert_eq!(frame_of_mfindex(8 * 5 + 6), 5);
    }

    #[test]
    fn schedule_steps_by_interval_and_starts_ahead_of_now() {
        let mut schedule = FrameSchedule::new(1);
        assert_eq!(schedule.next_frame_id(100), 108);
        assert_eq!(schedule.next_frame_id(100), 109);
        assert_eq!(schedule.restarts(), 0);
    }

    #[test]
    fn schedule_wraps_at_2048_frames() {
        let mut schedule = FrameSchedule::new(2);
        assert_eq!(schedule.next_frame_id(2045), (2045 + 8) % 2048);
        let first = (2045 + 8) % 2048;
        assert_eq!(schedule.next_frame_id(2045), (first + 2) % 2048);
    }

    #[test]
    fn schedule_restarts_when_the_controller_ran_past_it() {
        let mut schedule = FrameSchedule::new(1);
        assert_eq!(schedule.next_frame_id(10), 18);
        // The controller is now at frame 30: frame 19 is behind it, so restart.
        assert_eq!(schedule.next_frame_id(30), 38);
        assert_eq!(schedule.restarts(), 1);
    }

    #[test]
    fn schedule_restarts_when_too_far_ahead() {
        let mut schedule = FrameSchedule::new(1);
        assert_eq!(schedule.next_frame_id(0), 8);
        // Nothing near the window: a schedule more than MAX_LEAD ahead is stale.
        let mut far = FrameSchedule::new(1);
        far.next = Some(500);
        assert_eq!(far.next_frame_id(0), 8);
        assert_eq!(far.restarts(), 1);
    }

    #[test]
    fn completion_codes_split_into_done_recover_lost_and_fatal() {
        assert_eq!(classify_iso_completion(CC_SUCCESS), IsoCompletion::Done);
        assert_eq!(
            classify_iso_completion(CC_SHORT_PACKET),
            IsoCompletion::Done
        );
        for code in [CC_RING_OVERRUN, CC_MISSED_SERVICE_ERROR] {
            assert_eq!(
                classify_iso_completion(code),
                IsoCompletion::Recover,
                "code {code}"
            );
        }
        for code in [4, CC_RING_UNDERRUN, 31] {
            assert_eq!(
                classify_iso_completion(code),
                IsoCompletion::Lost,
                "code {code}"
            );
        }
        assert_eq!(classify_iso_completion(6), IsoCompletion::Fatal);
        assert_eq!(classify_iso_completion(11), IsoCompletion::Fatal);
    }

    #[test]
    fn recovery_command_trbs_encode_slot_dci_type_and_dequeue_pointer() {
        let reset = reset_endpoint_trb(3, 4);
        assert_eq!(reset.parameter, 0);
        assert_eq!(reset.control, 3 << 24 | 4 << 16 | 14 << 10);

        let stop = stop_endpoint_trb(3, 4);
        assert_eq!(stop.parameter, 0);
        assert_eq!(stop.control, 3 << 24 | 4 << 16 | 15 << 10);

        // Low 4 bits of dequeue_ptr are masked; bit 0 carries DCS.
        let set_deq = set_tr_dequeue_trb(3, 4, 0x1000_004f, 1);
        assert_eq!(set_deq.parameter, 0x1000_0041);
        assert_eq!(set_deq.control, 3 << 24 | 4 << 16 | 16 << 10);

        let set_deq_zero = set_tr_dequeue_trb(3, 4, 0x1000_0040, 0);
        assert_eq!(set_deq_zero.parameter, 0x1000_0040);
    }

    #[test]
    fn injected_missed_service_recovers_halted_endpoint_and_resumes_queueing() {
        let ring_base = 0x2000_0000_u64;
        let mut ring = IsoOutRing::new(15, 8);
        let mut schedule = FrameSchedule::new(1);
        // Queue 5 packets (slots 0..5), complete slot 0, then inject Missed Service on slot 1.
        for _ in 0..5 {
            let _ = ring.queue().unwrap();
            let _ = schedule.next_frame_id(100);
        }
        assert_eq!(ring.complete_through(0), Some(1));
        assert_eq!(
            classify_iso_completion(CC_MISSED_SERVICE_ERROR),
            IsoCompletion::Recover
        );
        assert_eq!(ring.complete_through(1), Some(1));
        assert_eq!(ring.in_flight(), 3);

        let mut issued = [CommandTrb {
            parameter: 0,
            control: 0,
        }; 4];
        let mut count = 0;
        let result = recover_iso_endpoint(2, 4, ring_base, &mut ring, &mut schedule, |trb| {
            issued[count] = trb;
            count += 1;
            Some(CC_SUCCESS)
        });
        assert_eq!(
            result,
            RecoveryResult::Recovered {
                next_index: 5,
                dcs: 1
            }
        );
        assert_eq!(count, 2);
        assert_eq!(issued[0], reset_endpoint_trb(2, 4));
        assert_eq!(issued[1], set_tr_dequeue_trb(2, 4, ring_base + 5 * 16, 1));
        assert_eq!(ring.in_flight(), 0);
        assert_eq!(schedule.restarts(), 1);
        // Next queued packet lands at slot 5 with cycle 1 and restarts frame schedule cleanly.
        let next = ring.queue().unwrap();
        assert_eq!((next.index, next.cycle), (5, 1));
        assert_eq!(schedule.next_frame_id(500), 508);
        assert_eq!(ring.complete_through(5), Some(1));
        assert_eq!(ring.in_flight(), 0);
    }

    #[test]
    fn injected_ring_overrun_falls_back_to_stop_endpoint_and_preserves_wrapped_cycle() {
        let ring_base = 0x3000_0000_u64;
        let mut ring = IsoOutRing::new(3, 3);
        let mut schedule = FrameSchedule::new(1);
        // Fill and wrap the 3-slot ring so head returns to 0 with cycle 0.
        for _ in 0..3 {
            let _ = ring.queue().unwrap();
            let _ = schedule.next_frame_id(10);
        }
        assert_eq!(ring.next_enqueue(), (0, 0));
        assert_eq!(
            classify_iso_completion(CC_RING_OVERRUN),
            IsoCompletion::Recover
        );

        // Controller was Running (not Halted), so Reset Endpoint returns Context State Error (19),
        // triggering Stop Endpoint followed by Set TR Dequeue Pointer with DCS = 0.
        let mut commands = [0_u32; 4];
        let mut params = [0_u64; 4];
        let mut count = 0;
        let result = recover_iso_endpoint(5, 2, ring_base, &mut ring, &mut schedule, |trb| {
            let kind = (trb.control >> 10) & 0x3f;
            commands[count] = kind;
            params[count] = trb.parameter;
            count += 1;
            if kind == TRB_TYPE_RESET_ENDPOINT {
                Some(CC_CONTEXT_STATE_ERROR)
            } else {
                Some(CC_SUCCESS)
            }
        });
        assert_eq!(
            result,
            RecoveryResult::Recovered {
                next_index: 0,
                dcs: 0
            }
        );
        assert_eq!(
            &commands[..count],
            &[
                TRB_TYPE_RESET_ENDPOINT,
                TRB_TYPE_STOP_ENDPOINT,
                TRB_TYPE_SET_TR_DEQUEUE
            ]
        );
        assert_eq!(params[2], ring_base); // DCS = 0
        assert_eq!(ring.in_flight(), 0);

        // Already-Stopped endpoint: both Reset and Stop return Context State Error (19),
        // and Set TR Dequeue Pointer still succeeds.
        let mut step = 0;
        let stopped_result =
            recover_iso_endpoint(5, 2, ring_base, &mut ring, &mut schedule, |_trb| {
                step += 1;
                if step <= 2 {
                    Some(CC_CONTEXT_STATE_ERROR)
                } else {
                    Some(CC_SUCCESS)
                }
            });
        assert_eq!(
            stopped_result,
            RecoveryResult::Recovered {
                next_index: 0,
                dcs: 0
            }
        );
    }

    #[test]
    fn recovery_command_failures_report_command_and_preserve_ring_state() {
        let ring_base = 0x4000_0000_u64;
        let mut ring = IsoOutRing::new(15, 8);
        let mut schedule = FrameSchedule::new(1);
        let _ = ring.queue().unwrap();
        let _ = schedule.next_frame_id(50);

        // Reset Endpoint timeout.
        assert_eq!(
            recover_iso_endpoint(1, 2, ring_base, &mut ring, &mut schedule, |_| None),
            RecoveryResult::Failed {
                command: TRB_TYPE_RESET_ENDPOINT,
                code: 0
            }
        );
        assert_eq!(ring.in_flight(), 1);

        // Stop Endpoint error after Reset returned Context State Error.
        assert_eq!(
            recover_iso_endpoint(1, 2, ring_base, &mut ring, &mut schedule, |trb| {
                if (trb.control >> 10) & 0x3f == TRB_TYPE_RESET_ENDPOINT {
                    Some(CC_CONTEXT_STATE_ERROR)
                } else {
                    Some(11)
                }
            }),
            RecoveryResult::Failed {
                command: TRB_TYPE_STOP_ENDPOINT,
                code: 11
            }
        );
        assert_eq!(ring.in_flight(), 1);

        // Set TR Dequeue Pointer error leaves ring and schedule unchanged.
        assert_eq!(
            recover_iso_endpoint(1, 2, ring_base, &mut ring, &mut schedule, |trb| {
                if (trb.control >> 10) & 0x3f == TRB_TYPE_SET_TR_DEQUEUE {
                    Some(19)
                } else {
                    Some(CC_SUCCESS)
                }
            }),
            RecoveryResult::Failed {
                command: TRB_TYPE_SET_TR_DEQUEUE,
                code: 19
            }
        );
        assert_eq!(ring.in_flight(), 1);
        assert_eq!(schedule.restarts(), 0);
    }

    #[test]
    fn ring_hands_out_slots_then_refuses_past_the_depth() {
        let mut ring = IsoOutRing::new(15, 8);
        for expected in 0..8 {
            assert_eq!(ring.queue().map(|slot| slot.index), Some(expected));
        }
        assert!(!ring.has_room());
        assert_eq!(ring.queue(), None);
        assert_eq!(ring.in_flight(), 8);
    }

    #[test]
    fn completion_frees_every_slot_through_the_reported_one() {
        let mut ring = IsoOutRing::new(15, 8);
        for _ in 0..4 {
            ring.queue();
        }
        assert_eq!(ring.complete_through(2), Some(3));
        assert_eq!(ring.in_flight(), 1);
        // Slot 2 was already completed, and slot 9 was never queued.
        assert_eq!(ring.complete_through(2), None);
        assert_eq!(ring.complete_through(9), None);
        assert_eq!(ring.complete_through(3), Some(1));
        assert_eq!(ring.in_flight(), 0);
    }

    #[test]
    fn ring_wraps_with_a_link_and_toggles_cycle() {
        let mut ring = IsoOutRing::new(3, 2);
        let a = ring.queue().unwrap();
        let b = ring.queue().unwrap();
        assert_eq!((a.index, a.cycle, a.link_needed), (0, 1, false));
        assert_eq!((b.index, b.cycle, b.link_needed), (1, 1, false));
        assert_eq!(ring.complete_through(1), Some(2));
        // Slot 2 is the last usable slot, so its Link TRB is written with cycle 1.
        let c = ring.queue().unwrap();
        assert_eq!((c.index, c.cycle, c.link_needed), (2, 1, true));
        assert_eq!(ring.complete_through(2), Some(1));
        // After the wrap the producer uses cycle 0 at slot 0.
        let d = ring.queue().unwrap();
        assert_eq!((d.index, d.cycle, d.link_needed), (0, 0, false));
    }

    #[test]
    fn completion_across_the_wrap_counts_correctly() {
        let mut ring = IsoOutRing::new(3, 3);
        ring.queue();
        ring.queue();
        ring.queue();
        assert_eq!(ring.complete_through(1), Some(2));
        ring.queue(); // slot 0 again
        ring.queue(); // slot 1 again
        assert_eq!(ring.complete_through(2), Some(1));
        assert_eq!(ring.complete_through(0), Some(1));
        assert_eq!(ring.in_flight(), 1);
    }

    #[test]
    fn hid_report_queue_preserves_fifo_order_and_clamps_length() {
        let mut empty_cap: HidReportQueue<0> = HidReportQueue::default();
        assert!(!empty_cap.push(HidReport::new(0, HID_PROTOCOL_KEYBOARD, &[1])));
        let mut queue: HidReportQueue<4> = HidReportQueue::default();
        assert!(queue.is_empty());
        assert_eq!(queue.pop(), None);

        let long = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        let r1 = HidReport::new(3, HID_PROTOCOL_KEYBOARD, &long);
        let r2 = HidReport::new(4, 2, &[0xaa, 0xbb]);
        assert_eq!(r1.as_bytes(), &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(queue.push(r1));
        assert!(queue.push(r2));
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.pop(), Some(r1));
        assert_eq!(queue.pop(), Some(r2));
        assert!(queue.is_empty());
    }

    #[test]
    fn hid_report_queue_protects_keyboard_reports_from_mouse_flood() {
        let mut queue: HidReportQueue<3> = HidReportQueue::new();
        let k1 = HidReport::new(1, HID_PROTOCOL_KEYBOARD, &[0, 0, 4]);
        let k2 = HidReport::new(1, HID_PROTOCOL_KEYBOARD, &[0, 0, 5]);
        let m1 = HidReport::new(2, 2, &[1, 1, 0]);
        let m2 = HidReport::new(2, 2, &[2, 2, 0]);
        assert!(queue.push(k1));
        assert!(queue.push(m1));
        assert!(queue.push(k2));
        // Queue is full with one mouse entry; incoming mouse evicts oldest mouse, keeping k1 and k2.
        assert!(queue.push(m2));
        assert_eq!(queue.pop(), Some(k1));
        assert_eq!(queue.pop(), Some(k2));
        assert_eq!(queue.pop(), Some(m2));

        // When every slot holds a keyboard report, mouse traffic is dropped rather than displacing keys.
        let k3 = HidReport::new(1, HID_PROTOCOL_KEYBOARD, &[0, 0, 6]);
        let k4 = HidReport::new(1, HID_PROTOCOL_KEYBOARD, &[0, 0, 7]);
        assert!(queue.push(k1));
        assert!(queue.push(k2));
        assert!(queue.push(k3));
        assert!(!queue.push(m1));
        // An incoming keyboard report evicts the oldest keyboard report when all slots are keyboard.
        assert!(queue.push(k4));
        assert_eq!(queue.pop(), Some(k2));
        assert_eq!(queue.pop(), Some(k3));
        assert_eq!(queue.pop(), Some(k4));
    }

    #[test]
    fn hid_report_queue_purge_source_removes_only_disconnected_device() {
        let mut queue: HidReportQueue<4> = HidReportQueue::new();
        let a1 = HidReport::new(1, HID_PROTOCOL_KEYBOARD, &[1]);
        let b1 = HidReport::new(2, 2, &[2]);
        let a2 = HidReport::new(1, HID_PROTOCOL_KEYBOARD, &[3]);
        let c1 = HidReport::new(3, HID_PROTOCOL_KEYBOARD, &[4]);
        queue.push(a1);
        queue.push(b1);
        queue.push(a2);
        queue.push(c1);
        // Advance head to exercise wrapped indices.
        assert_eq!(queue.pop(), Some(a1));
        queue.push(a1);
        queue.purge_source(1);
        assert_eq!(queue.len(), 2);
        assert_eq!(queue.pop(), Some(b1));
        assert_eq!(queue.pop(), Some(c1));
        assert_eq!(queue.pop(), None);
    }
}
