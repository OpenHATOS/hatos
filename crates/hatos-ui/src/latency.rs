//! Client-side latency tracking: which Wayland serials each frame answers.
//!
//! Only timestamps and serials are kept, never typed characters.

use hatos_otel::{Flow, Telemetry};

const MAX_PENDING: usize = 64;

/// Key and focus serials received since the last committed frame.
#[derive(Default)]
pub struct ClientTracker {
    pending: Vec<(Flow, u32, u64)>,
}

impl ClientTracker {
    fn push(&mut self, flow: Flow, serial: u32, now_ns: u64) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        self.pending.push((flow, serial, now_ns));
    }

    /// A key event with Wayland `serial` arrived at `now_ns`.
    pub fn key(&mut self, serial: u32, now_ns: u64) {
        self.push(Flow::Key, serial, now_ns);
    }

    /// An activating configure with `serial` arrived at `now_ns`.
    pub fn configured(&mut self, serial: u32, now_ns: u64) {
        self.push(Flow::Switch, serial, now_ns);
    }

    /// A frame was committed: return and forget the serials it answers, as
    /// `(flow, serial, received_ns)`.
    pub fn frame(
        &mut self,
        _update_start_ns: u64,
        _render_end_ns: u64,
        _commit_ns: u64,
    ) -> Vec<(Flow, u32, u64)> {
        std::mem::take(&mut self.pending)
    }
}

/// Total damaged pixels of a frame.
#[must_use]
pub fn damage_pixels(damage: &[hatos_graphics::Rect]) -> i64 {
    damage
        .iter()
        .map(|r| i64::try_from(r.width.saturating_mul(r.height)).unwrap_or(i64::MAX))
        .fold(0, i64::saturating_add)
}

/// Record the client's share of each answered serial and the frame histogram.
pub fn record_frame(
    telemetry: &Telemetry,
    app: &'static str,
    answered: &[(Flow, u32, u64)],
    update_start_ns: u64,
    render_end_ns: u64,
    commit_ns: u64,
    damage_px: i64,
) {
    for &(flow, serial, _) in answered {
        telemetry.span(
            "ui.update_render",
            flow,
            serial,
            false,
            update_start_ns,
            render_end_ns,
            &[],
        );
        telemetry.span(
            "ui.transfer",
            flow,
            serial,
            false,
            render_end_ns,
            commit_ns,
            &[("damage_px", damage_px)],
        );
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "millisecond latencies are far below 2^52 ns"
    )]
    telemetry.latency_ms(
        "hatos.ui.frame",
        app,
        commit_ns.saturating_sub(update_start_ns) as f64 / 1e6,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_claims_pending_keys() {
        let mut t = ClientTracker::default();
        t.key(7, 100);
        t.key(8, 150);
        let claimed = t.frame(200, 250, 260);
        assert_eq!(claimed, vec![(Flow::Key, 7, 100), (Flow::Key, 8, 150)]);
        assert_eq!(t.frame(300, 310, 320).len(), 0, "serials are claimed once");
    }

    #[test]
    fn frame_without_pending_returns_empty() {
        let mut t = ClientTracker::default();
        assert_eq!(t.frame(1, 2, 3).len(), 0);
    }

    #[test]
    fn configure_serial_tracked_as_switch() {
        let mut t = ClientTracker::default();
        t.configured(42, 500);
        assert_eq!(t.frame(600, 650, 660), vec![(Flow::Switch, 42, 500)]);
    }

    #[test]
    fn pending_bounded_to_64() {
        let mut t = ClientTracker::default();
        for serial in 0..100u32 {
            t.key(serial, u64::from(serial));
        }
        let claimed = t.frame(1000, 1001, 1002);
        assert_eq!(claimed.len(), 64);
        assert_eq!(claimed[0].1, 36, "oldest serials are dropped first");
    }

    #[test]
    fn damage_pixels_sums_rectangles() {
        use hatos_graphics::Rect;
        let a = Rect {
            x: 0,
            y: 0,
            width: 10,
            height: 4,
        };
        let b = Rect {
            x: 5,
            y: 5,
            width: 3,
            height: 3,
        };
        assert_eq!(damage_pixels(&[a, b]), 49);
        assert_eq!(damage_pixels(&[]), 0);
    }
}
