//! Compositor-level screen magnification, pointer/focus panning, and coordinate mapping.
use hatos_graphics::{HEIGHT, Rect, WIDTH};

pub const ZOOM_LEVELS: [f64; 5] = [1.0, 1.5, 2.0, 3.0, 4.0];

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Magnifier {
    pub zoom_index: usize,
    pub viewport_x: f64,
    pub viewport_y: f64,
    pub reduced_motion: bool,
}

impl Magnifier {
    #[must_use]
    pub fn zoom(&self) -> f64 {
        ZOOM_LEVELS[self.zoom_index.min(ZOOM_LEVELS.len() - 1)]
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.zoom_index > 0
    }

    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "display dimensions 1024x768 are exact in f64"
    )]
    pub fn viewport_size(&self) -> (f64, f64) {
        let z = self.zoom();
        (WIDTH as f64 / z, HEIGHT as f64 / z)
    }

    pub fn zoom_in(&mut self, anchor: (f64, f64)) -> bool {
        if self.zoom_index + 1 >= ZOOM_LEVELS.len() {
            return false;
        }
        self.zoom_index += 1;
        self.center_on(anchor);
        true
    }

    pub fn zoom_out(&mut self, anchor: (f64, f64)) -> bool {
        if self.zoom_index == 0 {
            return false;
        }
        self.zoom_index -= 1;
        if self.zoom_index == 0 {
            self.viewport_x = 0.0;
            self.viewport_y = 0.0;
        } else {
            self.center_on(anchor);
        }
        true
    }

    pub fn reset(&mut self) -> bool {
        if self.zoom_index == 0 && self.viewport_x == 0.0 && self.viewport_y == 0.0 {
            return false;
        }
        self.zoom_index = 0;
        self.viewport_x = 0.0;
        self.viewport_y = 0.0;
        true
    }

    pub fn center_on(&mut self, anchor: (f64, f64)) {
        let (vw, vh) = self.viewport_size();
        self.viewport_x = anchor.0 - vw / 2.0;
        self.viewport_y = anchor.1 - vh / 2.0;
        self.clamp_viewport();
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "display dimensions 1024x768 are exact in f64"
    )]
    pub fn pan_for_pointer(&mut self, surface_pointer: (f64, f64)) -> bool {
        if !self.is_active() {
            return false;
        }
        let (vw, vh) = self.viewport_size();
        let max_x = (WIDTH as f64 - vw).max(0.0);
        let max_y = (HEIGHT as f64 - vh).max(0.0);
        let nx = (surface_pointer.0 / (WIDTH - 1) as f64).clamp(0.0, 1.0) * max_x;
        let ny = (surface_pointer.1 / (HEIGHT - 1) as f64).clamp(0.0, 1.0) * max_y;
        self.set_viewport(nx, ny)
    }

    #[expect(clippy::cast_precision_loss, reason = "display coordinates fit in f64")]
    pub fn pan_to_rect(&mut self, rect: Rect) -> bool {
        if !self.is_active() {
            return false;
        }
        let (vw, vh) = self.viewport_size();
        let margin = 16.0;
        let rx0 = rect.x as f64;
        let ry0 = rect.y as f64;
        let rx1 = (rect.x + rect.width) as f64;
        let ry1 = (rect.y + rect.height) as f64;

        let mut nx = self.viewport_x;
        let mut ny = self.viewport_y;

        if rx0 < nx {
            nx = (rx0 - margin).max(0.0);
        } else if rx1 > nx + vw {
            if rect.width as f64 <= vw {
                nx = rx1 - vw + margin;
            } else {
                nx = rx0;
            }
        }

        if ry0 < ny {
            ny = (ry0 - margin).max(0.0);
        } else if ry1 > ny + vh {
            if rect.height as f64 <= vh {
                ny = ry1 - vh + margin;
            } else {
                ny = ry0;
            }
        }

        self.set_viewport(nx, ny)
    }

    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "display dimensions 1024x768 are exact in f64"
    )]
    pub fn screen_to_surface(&self, screen: (f64, f64)) -> (f64, f64) {
        let z = self.zoom();
        (
            (self.viewport_x + screen.0 / z).clamp(0.0, (WIDTH - 1) as f64),
            (self.viewport_y + screen.1 / z).clamp(0.0, (HEIGHT - 1) as f64),
        )
    }

    #[must_use]
    pub fn surface_to_screen(&self, surface: (f64, f64)) -> (f64, f64) {
        let z = self.zoom();
        (
            (surface.0 - self.viewport_x) * z,
            (surface.1 - self.viewport_y) * z,
        )
    }

    fn set_viewport(&mut self, nx: f64, ny: f64) -> bool {
        let old = (self.viewport_x, self.viewport_y);
        self.viewport_x = nx;
        self.viewport_y = ny;
        self.clamp_viewport();
        (self.viewport_x - old.0).abs() > 0.25 || (self.viewport_y - old.1).abs() > 0.25
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "display dimensions 1024x768 are exact in f64"
    )]
    fn clamp_viewport(&mut self) {
        let (vw, vh) = self.viewport_size();
        let max_x = (WIDTH as f64 - vw).max(0.0);
        let max_y = (HEIGHT as f64 - vh).max(0.0);
        self.viewport_x = self.viewport_x.clamp(0.0, max_x);
        self.viewport_y = self.viewport_y.clamp(0.0, max_y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    mod positive {
        use super::*;

        #[test]
        fn zoom_levels_step_and_reset() {
            let mut mag = Magnifier::default();
            assert!(!mag.is_active());
            assert_eq!(mag.zoom(), 1.0);
            assert!(mag.zoom_in((512.0, 384.0)));
            assert!(mag.is_active());
            assert_eq!(mag.zoom(), 1.5);
            while mag.zoom_in((512.0, 384.0)) {}
            assert_eq!(mag.zoom(), 4.0);
            assert!(mag.zoom_out((512.0, 384.0)));
            assert_eq!(mag.zoom(), 3.0);
            assert!(mag.reset());
            assert!(!mag.is_active());
            assert_eq!(mag.zoom(), 1.0);
        }

        #[test]
        fn focus_pan_brings_offscreen_rect_into_viewport() {
            let mut mag = Magnifier::default();
            mag.zoom_in((0.0, 0.0)); // 1.5x at top-left
            mag.zoom_in((0.0, 0.0)); // 2.0x (512x384 viewport)
            let target = Rect {
                x: 800,
                y: 600,
                width: 120,
                height: 40,
            };
            assert!(mag.pan_to_rect(target));
            let (vw, vh) = mag.viewport_size();
            assert!(mag.viewport_x <= f64::from(800));
            assert!(mag.viewport_x + vw >= f64::from(920));
            assert!(mag.viewport_y <= f64::from(600));
            assert!(mag.viewport_y + vh >= f64::from(640));
        }

        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

            #[test]
            fn surface_and_screen_coordinates_round_trip(
                zoom_index in 0usize..5,
                px in 0.0f64..1023.0,
                py in 0.0f64..767.0,
            ) {
                let mut mag = Magnifier {
                    zoom_index,
                    ..Magnifier::default()
                };
                mag.pan_for_pointer((px, py));
                let screen = mag.surface_to_screen((px, py));
                prop_assert!(screen.0 >= -0.01 && screen.0 <= 1024.0);
                prop_assert!(screen.1 >= -0.01 && screen.1 <= 768.0);
                let back = mag.screen_to_surface(screen);
                prop_assert!((back.0 - px).abs() < 1e-6);
                prop_assert!((back.1 - py).abs() < 1e-6);
            }
        }
    }
}
