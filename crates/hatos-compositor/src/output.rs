//! Copy only damaged pixels to the framebuffer; cursor movement never clones a frame.
use crate::{Buffer, HEIGHT, WIDTH};
use hatos_graphics::{FRAME_BYTES, Rect, STRIDE};
use std::{io, os::unix::fs::FileExt};
use wayland_server::{Resource, protocol::wl_buffer};

pub(super) fn read_damage(
    buffer: &wl_buffer::WlBuffer,
    cache: &mut Vec<u8>,
    rect: Rect,
) -> io::Result<()> {
    let data = buffer
        .data::<Buffer>()
        .ok_or_else(|| io::Error::other("missing buffer data"))?;
    cache.resize(FRAME_BYTES, 0);
    if data.stride == STRIDE {
        // Copy the contiguous row span in one syscall rather than one syscall per row.
        // Pixels outside the damage columns are still valid in the reused client buffer.
        let start = rect.y * STRIDE;
        data.pool.file.read_exact_at(
            &mut cache[start..start + rect.height * STRIDE],
            (data.offset + start) as u64,
        )?;
    } else {
        // Compatibility path for existing XRGB/ARGB8888 clients; native clients use RGB565.
        let mut source = [0u8; WIDTH * 4];
        for row in rect.y..rect.y + rect.height {
            data.pool.file.read_exact_at(
                &mut source[..rect.width * 4],
                (data.offset + row * data.stride + rect.x * 4) as u64,
            )?;
            for (column, pixel) in source[..rect.width * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
            {
                let value = (u16::from(pixel[2] >> 3) << 11)
                    | (u16::from(pixel[1] >> 2) << 5)
                    | u16::from(pixel[0] >> 3);
                let at = row * STRIDE + (rect.x + column) * 2;
                cache[at..at + 2].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    Ok(())
}
#[expect(
    clippy::cast_possible_truncation,
    reason = "Cursor position is clamped to display bounds at the input boundary"
)]
#[must_use]
pub fn cursor_rect(position: (f64, f64)) -> Rect {
    Rect::clip(position.0 as i32, position.1 as i32, 10, 18).unwrap_or(Rect {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    })
}
/// Restore damaged cache pixels, then redraw the small cursor if those pixels touch it.
///
/// # Errors
/// Returns an error when either framebuffer has an invalid length or damage is out of range.
pub fn present(
    fb: &mut [u8],
    cache: &[u8],
    damage: &[Rect],
    pointer: (f64, f64),
) -> io::Result<()> {
    if fb.len() != FRAME_BYTES || cache.len() != FRAME_BYTES {
        return Err(io::Error::other("invalid framebuffer/cache length"));
    }
    for rect in damage {
        if rect.x.checked_add(rect.width).is_none_or(|end| end > WIDTH)
            || rect
                .y
                .checked_add(rect.height)
                .is_none_or(|end| end > HEIGHT)
        {
            return Err(io::Error::other("damage rectangle out of range"));
        }
    }
    for rect in damage {
        if rect.width == WIDTH {
            let start = rect.y * STRIDE;
            fb[start..start + rect.height * STRIDE]
                .copy_from_slice(&cache[start..start + rect.height * STRIDE]);
        } else {
            for row in rect.y..rect.y + rect.height {
                let start = row * STRIDE + rect.x * 2;
                fb[start..start + rect.width * 2]
                    .copy_from_slice(&cache[start..start + rect.width * 2]);
            }
        }
    }
    let cursor = cursor_rect(pointer);
    if damage.iter().any(|rect| rect.intersects(cursor)) {
        let mut row = [0u8; 20];
        for y in 0..cursor.height {
            let start = (cursor.y + y) * STRIDE + cursor.x * 2;
            row[..cursor.width * 2].copy_from_slice(&cache[start..start + cursor.width * 2]);
            for x in 0..=y / 2 {
                if x >= cursor.width || cursor.y + y >= HEIGHT {
                    continue;
                }
                let color: u16 = if x == 0 || x == y / 2 || y == 17 {
                    0
                } else {
                    0xffff
                };
                row[x * 2..x * 2 + 2].copy_from_slice(&color.to_le_bytes());
            }
            fb[start..start + cursor.width * 2].copy_from_slice(&row[..cursor.width * 2]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_present_preserves_pixels_outside_damage() -> io::Result<()> {
        let mut fb = vec![0x11; FRAME_BYTES];
        let cache = vec![0x22; FRAME_BYTES];
        let rect = Rect::clip(10, 20, 4, 3).ok_or_else(|| io::Error::other("rectangle"))?;
        present(&mut fb, &cache, &[rect], (900.0, 700.0))?;
        let mut expected = vec![0x11; FRAME_BYTES];
        for row in 20..23 {
            expected[row * STRIDE + 20..row * STRIDE + 28].fill(0x22);
        }
        assert_eq!(fb, expected);
        Ok(())
    }
    #[test]
    fn cursor_move_restores_old_pixels_and_clips_at_display_edge() -> io::Result<()> {
        let mut fb = vec![0; FRAME_BYTES];
        let cache = vec![0x33; FRAME_BYTES];
        let before = (100.0, 100.0);
        let after = (1023.0, 767.0);
        present(&mut fb, &cache, &[Rect::FULL], before)?;
        assert_eq!(&fb[100 * STRIDE + 200..100 * STRIDE + 202], &[0, 0]);
        present(
            &mut fb,
            &cache,
            &[cursor_rect(before), cursor_rect(after)],
            after,
        )?;
        assert_eq!(&fb[100 * STRIDE + 200..100 * STRIDE + 202], &[0x33, 0x33]);
        assert_eq!(&fb[FRAME_BYTES - 2..], &[0, 0]);
        assert_eq!(fb.len(), FRAME_BYTES);
        Ok(())
    }
    mod negative {
        use super::*;
        #[test]
        fn present_rejects_wrong_framebuffer_length() {
            let mut fb = vec![0; 1];
            let cache = vec![0; FRAME_BYTES];
            assert_eq!(
                present(&mut fb, &cache, &[], (0.0, 0.0))
                    .unwrap_err()
                    .to_string(),
                "invalid framebuffer/cache length"
            );
        }
        #[test]
        fn present_rejects_wrong_cache_length() {
            let mut fb = vec![0; FRAME_BYTES];
            let cache = vec![0; 1];
            assert_eq!(
                present(&mut fb, &cache, &[], (0.0, 0.0))
                    .unwrap_err()
                    .to_string(),
                "invalid framebuffer/cache length"
            );
        }
        #[test]
        fn present_rejects_out_of_range_rect() {
            let mut fb = vec![0; FRAME_BYTES];
            let cache = vec![0; FRAME_BYTES];
            let invalid = Rect {
                x: WIDTH,
                y: HEIGHT - 1,
                width: 1,
                height: 1,
            };
            assert_eq!(
                present(&mut fb, &cache, &[invalid], (0.0, 0.0))
                    .unwrap_err()
                    .to_string(),
                "damage rectangle out of range"
            );
        }
    }
    mod robustness {
        use super::*;
        use proptest::prelude::*;
        #[test]
        fn cursor_edge_contact_preserves_cursor_but_one_pixel_overlap_redraws() {
            let cache = vec![0x55; FRAME_BYTES];
            for (damage, redraw) in [
                (Rect::clip(109, 100, 1, 1).unwrap(), true),
                (Rect::clip(110, 100, 1, 1).unwrap(), false),
            ] {
                let mut fb = vec![0x22; FRAME_BYTES];
                present(&mut fb, &cache, &[damage], (100.0, 100.0)).unwrap();
                let at = 100 * STRIDE + 100 * 2;
                assert_eq!(
                    &fb[at..at + 2],
                    if redraw { &[0, 0] } else { &[0x22, 0x22] }
                );
            }
        }
        #[test]
        fn cursor_rect_handles_nan_negative_and_infinite_positions() {
            let fallback = Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            };
            assert_eq!(
                cursor_rect((f64::NAN, f64::NAN)),
                Rect {
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 18
                }
            );
            assert_eq!(
                cursor_rect((-1.0, -1.0)),
                Rect {
                    x: 0,
                    y: 0,
                    width: 9,
                    height: 17
                }
            );
            assert_eq!(cursor_rect((-100.0, 0.0)), fallback);
            assert_eq!(cursor_rect((f64::INFINITY, 0.0)), fallback);
            assert_eq!(cursor_rect((f64::NEG_INFINITY, 0.0)), fallback);
        }
        proptest! {
            #![proptest_config(ProptestConfig { cases: 32, failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn present_matches_a_naive_pixel_model(
                rects in prop::collection::vec(prop_oneof![
                    3 => (-20i32..1045, -20i32..789, 1i32..40, 1i32..40),
                    2 => (prop_oneof![Just(-20i32), Just(-1), Just(0), Just(1023), Just(1024)], -20i32..789, 1i32..40, 1i32..40),
                    2 => (-20i32..1045, prop_oneof![Just(-20i32), Just(-1), Just(0), Just(767), Just(768)], 1i32..40, 1i32..40),
                    3 => (Just(0i32), 0i32..768, Just(1024i32), 1i32..40),
                ], 1..5),
                x in prop_oneof![0i32..1024, 0i32..12, 1012i32..1024],
                y in prop_oneof![0i32..768, 0i32..20, 748i32..768],
                cursor_damage in any::<bool>(),
            ) {
                let mut damage: Vec<_> = rects.into_iter().filter_map(|(x,y,w,h)| Rect::clip(x,y,w,h)).collect();
                if cursor_damage { damage.push(Rect::clip(x, y, 1, 1).unwrap()); }
                let cache = vec![0x55; FRAME_BYTES];
                let mut fb = vec![0x22; FRAME_BYTES];
                let mut expected = fb.clone();
                for rect in &damage {
                    for y in rect.y..rect.y + rect.height {
                        for x in rect.x..rect.x + rect.width {
                            let at = y * STRIDE + x * 2;
                            expected[at..at+2].copy_from_slice(&cache[at..at+2]);
                        }
                    }
                }
                let cursor = cursor_rect((f64::from(x), f64::from(y)));
                if damage.iter().any(|r| {
                    (r.x..r.x + r.width).any(|px| (cursor.x..cursor.x + cursor.width).contains(&px))
                        && (r.y..r.y + r.height).any(|py| (cursor.y..cursor.y + cursor.height).contains(&py))
                }) {
                    for cy in 0..cursor.height {
                        for cx in 0..cursor.width {
                            let at = (cursor.y + cy) * STRIDE + (cursor.x + cx) * 2;
                            expected[at..at+2].copy_from_slice(&cache[at..at+2]);
                            if cx <= cy / 2 {
                                let value = if cx == 0 || cx == cy / 2 || cy == 17 { 0u16 } else { 0xffffu16 };
                                expected[at..at+2].copy_from_slice(&value.to_le_bytes());
                            }
                        }
                    }
                }
                prop_assert!(present(&mut fb, &cache, &damage, (f64::from(x), f64::from(y))).is_ok());
                prop_assert_eq!(fb, expected);
            }
        }
    }
}
