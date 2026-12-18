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
/// Interrupt-on-completion flag of a Transfer TRB.
pub const TRB_IOC: u32 = 1 << 5;
/// Frame-ID field modulus: frame numbers are 11 bits.
pub const FRAME_MODULUS: u16 = 2048;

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
}

/// What a completion code means for an isochronous OUT transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsoCompletion {
    /// The packet was sent (success, or a short packet on OUT).
    Done,
    /// The packet was lost (missed service, overrun, underrun or transaction error).
    /// The stream continues and the lost packet is counted.
    Lost,
    /// Any other code ends the stream.
    Fatal,
}

/// Completion code 1 is success, 13 a short packet. 4 is a USB transaction error,
/// 14 and 15 ring underrun and overrun, 23 missed service error, and 31 isoch
/// buffer overrun.
#[must_use]
pub fn classify_iso_completion(code: u8) -> IsoCompletion {
    match code {
        1 | 13 => IsoCompletion::Done,
        4 | 14 | 15 | 23 | 31 => IsoCompletion::Lost,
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
    fn completion_codes_split_into_done_lost_and_fatal() {
        assert_eq!(classify_iso_completion(1), IsoCompletion::Done);
        assert_eq!(classify_iso_completion(13), IsoCompletion::Done);
        for code in [4, 14, 15, 23, 31] {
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
}
