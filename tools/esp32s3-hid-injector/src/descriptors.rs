//! HID report descriptors for the boot keyboard and boot mouse.

/// Boot keyboard: 8-byte input report (modifiers, reserved, six keys) and a
/// 5-bit LED output report.
pub const KEYBOARD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, // Generic Desktop, Keyboard, Application
    0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81,
    0x02, // modifier byte
    0x95, 0x01, 0x75, 0x08, 0x81, 0x01, // reserved byte
    0x95, 0x05, 0x75, 0x01, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, // LEDs
    0x95, 0x01, 0x75, 0x03, 0x91, 0x01, // LED padding
    0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81,
    0x00, // six key codes
    0xC0,
];

/// Boot mouse: 3-byte input report (buttons, relative X, relative Y).
pub const MOUSE_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, // Mouse, Application, Pointer
    0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81,
    0x02, // three buttons
    0x95, 0x01, 0x75, 0x05, 0x81, 0x01, // padding
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x02, 0x81,
    0x06, // relative X, Y
    0xC0, 0xC0,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_descriptor_is_a_generic_desktop_keyboard() {
        assert_eq!(&KEYBOARD_REPORT_DESCRIPTOR[..4], &[0x05, 0x01, 0x09, 0x06]);
        assert_eq!(KEYBOARD_REPORT_DESCRIPTOR.last(), Some(&0xC0));
    }

    #[test]
    fn mouse_descriptor_is_a_generic_desktop_mouse() {
        assert_eq!(&MOUSE_REPORT_DESCRIPTOR[..4], &[0x05, 0x01, 0x09, 0x02]);
        assert_eq!(MOUSE_REPORT_DESCRIPTOR.last(), Some(&0xC0));
    }

    #[test]
    fn collections_are_balanced() {
        assert_eq!(collection_depth(KEYBOARD_REPORT_DESCRIPTOR), Some(0));
        assert_eq!(collection_depth(MOUSE_REPORT_DESCRIPTOR), Some(0));
    }

    #[test]
    fn depth_parser_ignores_data_bytes_that_look_like_tags() {
        // Logical Minimum with data byte 0xA1, then a real collection and its end.
        assert_eq!(collection_depth(&[0x15, 0xA1, 0xA1, 0x01, 0xC0]), Some(0));
        // A lone data byte 0xC0 after Logical Maximum must not close anything.
        assert_eq!(collection_depth(&[0xA1, 0x01, 0x25, 0xC0]), Some(1));
    }

    #[test]
    fn depth_parser_rejects_an_item_that_runs_off_the_end() {
        assert_eq!(collection_depth(&[0x05]), None);
    }

    #[test]
    fn descriptors_walk_to_the_end_without_leftover_bytes() {
        for d in [KEYBOARD_REPORT_DESCRIPTOR, MOUSE_REPORT_DESCRIPTOR] {
            assert!(collection_depth(d).is_some());
        }
    }

    /// Walk the short items of a HID descriptor and return the final collection
    /// depth, or `None` when an item's data runs past the end.
    fn collection_depth(d: &[u8]) -> Option<i32> {
        let (mut i, mut depth) = (0, 0);
        while i < d.len() {
            let prefix = d[i];
            let size = match prefix & 0x03 {
                3 => 4,
                n => usize::from(n),
            };
            if i + 1 + size > d.len() {
                return None;
            }
            match prefix & 0xFC {
                0xA0 => depth += 1, // Main item: Collection
                0xC0 => depth -= 1, // Main item: End Collection
                _ => {}
            }
            i += 1 + size;
        }
        Some(depth)
    }
}
