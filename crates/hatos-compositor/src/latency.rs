//! Key-to-pixel and app-switch latency tracking for OpenTelemetry spans.
//!
//! The tracker only keeps timestamps and Wayland serials: nothing typed.

use hatos_otel::{Flow, Telemetry};

const MAX_PENDING: usize = 64;
const EXPIRY_NS: u64 = 5_000_000_000;
/// Evdev timestamps further than this from the read time come from another clock.
const MAX_SKEW_NS: u64 = 60_000_000_000;

static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Remember this run's session ID (32 hex characters) for the apps the compositor spawns.
pub fn set_session(hex: &str) {
    let _ = SESSION.set(hex.to_owned());
}

/// The session ID set by [`set_session`], if any.
#[must_use]
pub fn session() -> Option<&'static str> {
    SESSION.get().map(String::as_str)
}

/// A key press or app switch followed from input to presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finished {
    pub flow: Flow,
    pub serial: u32,
    pub event_ns: u64,
    pub read_ns: u64,
    pub commit_ns: u64,
    pub present_ns: u64,
}

struct Pending<W> {
    flow: Flow,
    serial: u32,
    event_ns: u64,
    read_ns: u64,
    window: W,
    commit_ns: Option<u64>,
}

/// Follows pending key and switch flows. `W` identifies a client window.
pub struct Tracker<W = wayland_server::backend::ClientId> {
    pending: Vec<Pending<W>>,
    /// `(event_ns, read_ns)` of the last Super press not yet matched to a focus change.
    super_press: Option<(u64, u64)>,
    /// Latest time seen by any call; used to age out entries.
    now_ns: u64,
}

impl<W> Default for Tracker<W> {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            super_press: None,
            now_ns: 0,
        }
    }
}

/// Time of an evdev event (`tv_sec`, `tv_usec`) in nanoseconds, if representable.
#[must_use]
pub fn event_time_ns(event: &[u8; 24]) -> Option<u64> {
    let sec = i64::from_ne_bytes(event[..8].try_into().ok()?);
    let usec = i64::from_ne_bytes(event[8..16].try_into().ok()?);
    let ns = u64::try_from(sec).ok()?.checked_mul(1_000_000_000)?;
    ns.checked_add(u64::try_from(usec).ok()?.checked_mul(1_000)?)
}

/// Use the event time only when it is on the same clock as `read_ns`
/// (`CLOCK_MONOTONIC`) and not in the future; otherwise `read_ns`.
#[must_use]
pub fn sanitize_event_ns(event_ns: u64, read_ns: u64) -> u64 {
    if event_ns != 0 && event_ns <= read_ns && read_ns - event_ns <= MAX_SKEW_NS {
        event_ns
    } else {
        read_ns
    }
}

impl<W: PartialEq> Tracker<W> {
    fn advance(&mut self, now_ns: u64) {
        self.now_ns = self.now_ns.max(now_ns);
        let now = self.now_ns;
        self.pending
            .retain(|p| now.saturating_sub(p.read_ns) <= EXPIRY_NS);
        if self
            .super_press
            .is_some_and(|(_, read)| now.saturating_sub(read) > EXPIRY_NS)
        {
            self.super_press = None;
        }
    }

    fn push(&mut self, entry: Pending<W>) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        self.pending.push(entry);
    }

    /// A key reached `window`'s keyboard with Wayland serial `serial`.
    pub fn key_delivered(&mut self, serial: u32, event_ns: u64, read_ns: u64, window: W) {
        self.advance(read_ns);
        self.push(Pending {
            flow: Flow::Key,
            serial,
            event_ns,
            read_ns,
            window,
            commit_ns: None,
        });
    }

    /// The Super key went down.
    pub fn super_pressed(&mut self, event_ns: u64, read_ns: u64) {
        self.advance(read_ns);
        self.super_press = Some((event_ns, read_ns));
    }

    /// Focus changed to `window` with configure serial `serial`.
    pub fn switch_configured(&mut self, serial: u32, window: W) {
        if let Some((event_ns, read_ns)) = self.super_press.take() {
            self.push(Pending {
                flow: Flow::Switch,
                serial,
                event_ns,
                read_ns,
                window,
                commit_ns: None,
            });
        }
    }

    /// `window` committed a buffer that updates the screen.
    pub fn committed(&mut self, window: &W, now_ns: u64) {
        self.advance(now_ns);
        for entry in &mut self.pending {
            if entry.commit_ns.is_none() && entry.window == *window {
                entry.commit_ns = Some(now_ns.max(entry.read_ns));
            }
        }
    }

    /// The framebuffer was updated: finish every flow whose window has committed.
    pub fn presented(&mut self, now_ns: u64) -> Vec<Finished> {
        self.advance(now_ns);
        let mut done = Vec::new();
        self.pending.retain(|entry| {
            // A key needs the client's new frame. A switch is visible as soon as the compositor
            // presents the new app's cached frame, even if the client never repaints.
            let commit_ns = match (entry.commit_ns, entry.flow) {
                (Some(commit_ns), _) => commit_ns,
                (None, Flow::Switch) => now_ns.max(entry.read_ns),
                (None, Flow::Key) => return true,
            };
            done.push(Finished {
                flow: entry.flow,
                serial: entry.serial,
                event_ns: entry.event_ns,
                read_ns: entry.read_ns,
                commit_ns,
                present_ns: now_ns.max(commit_ns),
            });
            false
        });
        done
    }
}

impl Finished {
    /// Record the root span, its three stage spans and the latency histogram.
    pub fn record(&self, telemetry: &Telemetry) {
        let (root, kind) = match self.flow {
            Flow::Key => ("input.key", "key"),
            Flow::Switch => ("app.switch", "switch"),
        };
        let (f, s) = (self.flow, self.serial);
        telemetry.span(root, f, s, true, self.event_ns, self.present_ns, &[]);
        telemetry.span(
            "compositor.read",
            f,
            s,
            false,
            self.event_ns,
            self.read_ns,
            &[],
        );
        telemetry.span("client", f, s, false, self.read_ns, self.commit_ns, &[]);
        telemetry.span(
            "compositor.present",
            f,
            s,
            false,
            self.commit_ns,
            self.present_ns,
            &[],
        );
        #[expect(
            clippy::cast_precision_loss,
            reason = "millisecond latencies are far below 2^52 ns"
        )]
        telemetry.latency_ms(
            "hatos.input.latency",
            kind,
            self.present_ns.saturating_sub(self.event_ns) as f64 / 1e6,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn tracker() -> Tracker<u32> {
        Tracker::default()
    }

    #[test]
    fn key_finishes_after_commit_and_present() {
        let mut t = tracker();
        t.key_delivered(7, 100 * MS, 101 * MS, 1);
        t.committed(&1, 105 * MS);
        let done = t.presented(110 * MS);
        assert_eq!(
            done,
            vec![Finished {
                flow: Flow::Key,
                serial: 7,
                event_ns: 100 * MS,
                read_ns: 101 * MS,
                commit_ns: 105 * MS,
                present_ns: 110 * MS
            }]
        );
        assert_eq!(t.presented(120 * MS).len(), 0);
    }

    #[test]
    fn present_without_commit_does_not_finish() {
        let mut t = tracker();
        t.key_delivered(7, 100 * MS, 101 * MS, 1);
        assert_eq!(t.presented(110 * MS).len(), 0);
        t.committed(&1, 112 * MS);
        assert_eq!(t.presented(115 * MS).len(), 1);
    }

    #[test]
    fn commit_from_other_window_does_not_finish() {
        let mut t = tracker();
        t.key_delivered(7, 100 * MS, 101 * MS, 1);
        t.committed(&2, 105 * MS);
        assert_eq!(t.presented(110 * MS).len(), 0);
    }

    #[test]
    fn commit_before_the_key_is_not_attributed_to_it() {
        let mut t = tracker();
        t.committed(&1, 90 * MS);
        t.key_delivered(7, 100 * MS, 101 * MS, 1);
        assert_eq!(t.presented(110 * MS).len(), 0);
    }

    #[test]
    fn switch_measured_from_super_press() {
        let mut t = tracker();
        t.super_pressed(100 * MS, 101 * MS);
        t.switch_configured(5, 2);
        t.committed(&2, 130 * MS);
        let done = t.presented(135 * MS);
        assert_eq!(done.len(), 1);
        assert_eq!(
            (done[0].flow, done[0].serial, done[0].event_ns),
            (Flow::Switch, 5, 100 * MS)
        );
        assert_eq!(
            (done[0].read_ns, done[0].commit_ns, done[0].present_ns),
            (101 * MS, 130 * MS, 135 * MS)
        );
    }

    #[test]
    fn switch_finishes_at_first_present_when_the_client_does_not_repaint() {
        // The compositor shows the new app's cached frame at once; an idle client never commits.
        let mut t = tracker();
        t.super_pressed(100 * MS, 101 * MS);
        t.switch_configured(6, 2);
        let done = t.presented(110 * MS);
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].flow, done[0].serial), (Flow::Switch, 6));
        assert_eq!(
            (done[0].commit_ns, done[0].present_ns),
            (110 * MS, 110 * MS)
        );
    }

    #[test]
    fn focus_without_super_press_is_not_a_switch() {
        let mut t = tracker();
        t.switch_configured(5, 2);
        t.committed(&2, 130 * MS);
        assert_eq!(t.presented(135 * MS).len(), 0);
    }

    #[test]
    fn stale_entries_expire_after_5s() {
        let mut t = tracker();
        t.key_delivered(7, 100 * MS, 101 * MS, 1);
        t.committed(&1, 105 * MS);
        assert_eq!(t.presented(101 * MS + 5_001 * MS).len(), 0);
        t.super_pressed(100 * MS, 101 * MS);
        assert_eq!(t.presented(101 * MS + 5_001 * MS).len(), 0);
        t.switch_configured(1, 2);
        t.committed(&2, 101 * MS + 5_002 * MS);
        assert_eq!(t.presented(101 * MS + 5_003 * MS).len(), 0);
    }

    #[test]
    fn pending_is_bounded_to_64() {
        let mut t = tracker();
        for serial in 0..100u32 {
            t.key_delivered(serial, MS, MS, 1);
        }
        t.committed(&1, 2 * MS);
        let done = t.presented(3 * MS);
        assert_eq!(done.len(), 64);
        assert_eq!(done[0].serial, 36, "the oldest entries are dropped first");
    }

    #[test]
    fn serial_wrap_keeps_entries_distinct() {
        let mut t = tracker();
        t.key_delivered(u32::MAX, 100 * MS, 101 * MS, 1);
        t.key_delivered(0, 102 * MS, 103 * MS, 1);
        t.committed(&1, 105 * MS);
        let done = t.presented(110 * MS);
        let serials: Vec<u32> = done.iter().map(|f| f.serial).collect();
        assert_eq!(serials, vec![u32::MAX, 0]);
        assert!(
            done.iter()
                .all(|f| f.commit_ns >= f.read_ns && f.present_ns >= f.commit_ns)
        );
    }

    #[test]
    fn rejects_timestamp_from_other_clock() {
        let read = 10_000_000 * MS;
        assert_eq!(sanitize_event_ns(read - 5 * MS, read), read - 5 * MS);
        assert_eq!(sanitize_event_ns(read - 3_600_000 * MS, read), read);
        assert_eq!(sanitize_event_ns(read + 1_000 * MS, read), read);
        assert_eq!(sanitize_event_ns(0, read), read);
    }

    #[test]
    fn event_time_reads_timeval() {
        let mut event = [0u8; 24];
        event[..8].copy_from_slice(&12i64.to_ne_bytes());
        event[8..16].copy_from_slice(&500_000i64.to_ne_bytes());
        assert_eq!(event_time_ns(&event), Some(12_500_000_000));
        event[..8].copy_from_slice(&(-1i64).to_ne_bytes());
        assert_eq!(event_time_ns(&event), None);
    }
}
