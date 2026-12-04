//! HID boot-protocol reports and mouse motion splitting.

use crate::protocol::Button;

/// Six keys are already held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardFull;

/// Keyboard state that produces 8-byte boot-protocol reports.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyboardState {
    modifiers: u8,
    keys: [u8; 6],
}

impl KeyboardState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Press a key (usage 0 means modifier only).
    ///
    /// # Errors
    ///
    /// Returns [`KeyboardFull`] when six keys are already held.
    pub fn press(&mut self, usage: u8, modifiers: u8) -> Result<(), KeyboardFull> {
        if usage != 0 && !self.keys.contains(&usage) {
            let Some(slot) = self.keys.iter_mut().find(|k| **k == 0) else {
                return Err(KeyboardFull);
            };
            *slot = usage;
        }
        self.modifiers |= modifiers;
        Ok(())
    }

    pub fn release(&mut self, usage: u8, modifiers: u8) {
        self.modifiers &= !modifiers;
        if usage != 0 {
            for k in &mut self.keys {
                if *k == usage {
                    *k = 0;
                }
            }
        }
    }

    pub fn release_all(&mut self) {
        *self = Self::default();
    }

    #[must_use]
    pub fn report(&self) -> [u8; 8] {
        let k = &self.keys;
        [self.modifiers, 0, k[0], k[1], k[2], k[3], k[4], k[5]]
    }
}

/// Mouse button state that produces 3-byte boot-protocol reports.
#[derive(Debug, Default, Clone, Copy)]
pub struct MouseState {
    buttons: u8,
}

impl MouseState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn press(&mut self, b: Button) {
        self.buttons |= match b {
            Button::Left => 1,
            Button::Right => 2,
            Button::Middle => 4,
        };
    }

    pub fn release_all(&mut self) {
        self.buttons = 0;
    }

    #[must_use]
    pub fn report(&self, dx: i8, dy: i8) -> [u8; 3] {
        [self.buttons, dx.to_ne_bytes()[0], dy.to_ne_bytes()[0]]
    }
}

/// Iterator over mouse steps of at most 127 per axis summing to the total.
#[derive(Debug, Clone)]
pub struct SplitMotion {
    dx: i32,
    dy: i32,
}

/// Split a motion into boot-protocol sized steps.
#[must_use]
pub fn split_motion(dx: i32, dy: i32) -> SplitMotion {
    SplitMotion { dx, dy }
}

impl Iterator for SplitMotion {
    type Item = (i8, i8);

    fn next(&mut self) -> Option<(i8, i8)> {
        if self.dx == 0 && self.dy == 0 {
            return None;
        }
        let sx = self.dx.clamp(-127, 127);
        let sy = self.dy.clamp(-127, 127);
        self.dx -= sx;
        self.dy -= sy;
        // Clamped to -127..=127, so the casts cannot truncate.
        #[allow(clippy::cast_possible_truncation)]
        Some((sx as i8, sy as i8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Button;

    #[test]
    fn keyboard_report_with_a_pressed() {
        let mut k = KeyboardState::new();
        k.press(0x04, 0).unwrap();
        assert_eq!(k.report(), [0, 0, 0x04, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn shifted_key_sets_modifier_and_release_clears_it() {
        let mut k = KeyboardState::new();
        k.press(0x04, 0x02).unwrap();
        assert_eq!(k.report(), [0x02, 0, 0x04, 0, 0, 0, 0, 0]);
        k.release(0x04, 0x02);
        assert_eq!(k.report(), [0; 8]);
    }

    #[test]
    fn pressing_same_key_twice_uses_one_slot() {
        let mut k = KeyboardState::new();
        k.press(0x04, 0).unwrap();
        k.press(0x04, 0).unwrap();
        assert_eq!(k.report(), [0, 0, 0x04, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn seventh_key_is_rejected() {
        let mut k = KeyboardState::new();
        for usage in 0x04..0x0A {
            k.press(usage, 0).unwrap();
        }
        assert_eq!(k.press(0x0A, 0), Err(KeyboardFull));
    }

    #[test]
    fn release_all_clears_keys_and_modifiers() {
        let mut k = KeyboardState::new();
        k.press(0x04, 0x02).unwrap();
        k.press(0x05, 0x01).unwrap();
        k.release_all();
        assert_eq!(k.report(), [0; 8]);
    }

    #[test]
    fn mouse_report_with_left_held() {
        let mut m = MouseState::new();
        m.press(Button::Left);
        assert_eq!(m.report(3, -4), [1, 3, 0xFC]);
        m.press(Button::Middle);
        m.press(Button::Right);
        assert_eq!(m.report(0, 0), [7, 0, 0]);
        m.release_all();
        assert_eq!(m.report(0, 0), [0, 0, 0]);
    }

    #[test]
    fn split_motion_sums_exactly_and_stays_in_range() {
        let steps: [(i8, i8); 3] = {
            let mut it = split_motion(300, -5);
            [it.next().unwrap(), it.next().unwrap(), it.next().unwrap()]
        };
        assert_eq!(split_motion(300, -5).count(), 3);
        let (sx, sy) = steps.iter().fold((0i32, 0i32), |a, s| {
            (a.0 + i32::from(s.0), a.1 + i32::from(s.1))
        });
        assert_eq!((sx, sy), (300, -5));
        assert!(steps.iter().all(|s| s.0 >= -127 && s.1 >= -127));
    }

    #[test]
    fn split_motion_handles_large_negative_and_zero() {
        let total = split_motion(-1000, 1000).fold((0i32, 0i32), |a, s| {
            (a.0 + i32::from(s.0), a.1 + i32::from(s.1))
        });
        assert_eq!(total, (-1000, 1000));
        assert_eq!(split_motion(0, 0).count(), 0);
        assert_eq!(split_motion(i32::MIN, 0).next(), Some((-127, 0)));
        assert_eq!(split_motion(0, i32::MAX).next(), Some((0, 127)));
    }
}
