use super::{Frame, Snapshot};
use hatos_graphics::Rect;

#[derive(Debug)]
pub enum Expect {
    Fill(u16),
    Border(u16),
    BorderViewport(u16, usize),
    Gauge(f32, bool),
    Cursor,
    Divider,
    Glyphs,
    Scrollbar(usize),
    Panel(u16),
    ContainsColour(u16, usize),
    NotColour(u16),
}
pub struct Probe {
    pub name: &'static str,
    pub rect: Rect,
    pub expect: Expect,
}
const fn rgb(r: u16, g: u16, b: u16) -> u16 {
    (r >> 3) << 11 | (g >> 2) << 5 | (b >> 3)
}
const BACKGROUND: u16 = rgb(0x10, 0x19, 0x22);
const PANEL: u16 = rgb(0x17, 0x25, 0x30);
const FIELD: u16 = rgb(0x1c, 0x2b, 0x38);
const BORDER: u16 = rgb(0x34, 0x45, 0x54);
const TRACK: u16 = rgb(0x26, 0x39, 0x47);
const TERMINAL: u16 = rgb(0x0d, 0x15, 0x1d);
const MINT: u16 = rgb(0x76, 0xe4, 0xc0);
pub const fn mint() -> u16 {
    MINT
}
const fn rect(x: usize, y: usize, width: usize, height: usize) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

pub fn probes(mode: &str, snapshot: &Snapshot) -> Vec<Probe> {
    let mut result = Vec::new();
    let mut add = |name, rect, expect| result.push(Probe { name, rect, expect });
    for (name, x, y) in [
        ("top left", 0, 0),
        ("top right", 1008, 0),
        ("bottom left", 0, 752),
        ("bottom right", 1008, 752),
    ] {
        add(name, rect(x, y, 16, 16), Expect::Fill(BACKGROUND));
    }
    let console = mode == "console";
    add(
        "header title",
        if console {
            rect(16, 16, 180, 32)
        } else {
            rect(32, 32, 250, 48)
        },
        Expect::Glyphs,
    );
    let home = super::geometry::home_button(mode);
    if mode == "launcher" {
        add(
            "no home button",
            rect(800, 32, 192, 48),
            Expect::NotColour(FIELD),
        );
    } else {
        add("home button", home, Expect::Panel(FIELD));
    }
    match mode {
        "launcher" => launcher_probes(&mut add, snapshot),
        "monitor" => monitor_probes(&mut add, snapshot),
        "console" => {
            add(
                "terminal panel",
                super::geometry::terminal_panel(),
                Expect::Panel(TERMINAL),
            );
            if let Some((row, col)) = snapshot.cursor {
                let x = 28 + usize::from(col) * 10;
                let y = 84 + usize::from(row) * 18;
                add("terminal cursor", rect(x, y, 9, 2), Expect::Cursor);
            }
        }
        "notes" => add("notes panel", rect(32, 147, 960, 528), Expect::Panel(PANEL)),
        "files" => {
            add("path field", rect(136, 113, 856, 40), Expect::Panel(FIELD));
            add("query field", rect(136, 161, 856, 40), Expect::Panel(FIELD));
        }
        _ => {}
    }
    if mode != "launcher" && !console {
        let y = if mode == "monitor" { 264 } else { 96 };
        add("divider", rect(100, y, 600, 1), Expect::Divider);
    } else {
        add(
            "unexpected divider",
            rect(100, 93, 600, 7),
            Expect::NotColour(BORDER),
        );
    }
    result
}
// A fractional thumb edge can blend its fill with the track for one scanline.
fn scrollbar_transition(color: u16) -> bool {
    [0xf800, 0x07e0, 0x001f]
        .into_iter()
        .all(|mask| ((TRACK & mask)..=(MINT & mask)).contains(&(color & mask)))
}

fn launcher_probes(add: &mut impl FnMut(&'static str, Rect, Expect), snapshot: &Snapshot) {
    let names = ["tile 0", "tile 1", "tile 2", "tile 3", "tile 4", "tile 5"];
    for (index, name) in names.into_iter().enumerate() {
        let x = 39 + index % 2 * 479;
        let y = 130 + index / 2 * 228;
        add(name, rect(x + 240, y + 50, 40, 20), Expect::Fill(PANEL));
        let color = if snapshot.selected == index {
            MINT
        } else {
            BORDER
        };
        if index < 4 {
            add(name, rect(x, y, 467, 214), Expect::Border(color));
        } else {
            add(
                name,
                rect(x, y, 467, 214),
                Expect::BorderViewport(color, 710),
            );
        }
    }
    add("scrollbar", rect(987, 130, 4, 574), Expect::Scrollbar(482));
}
fn monitor_probes(add: &mut impl FnMut(&'static str, Rect, Expect), snapshot: &Snapshot) {
    let names = ["gauge 0", "gauge 1", "gauge 2", "gauge 3"];
    for (index, name) in names.into_iter().enumerate() {
        let g = super::geometry::gauge_rect(index);
        add(name, rect(g.x + 180, g.y + 5, 20, 12), Expect::Fill(PANEL));
        if let (Some(&fraction), Some(reading)) = (
            snapshot.reading_fractions.get(index),
            snapshot.readings.get(index),
        ) {
            add(
                name,
                rect(g.x + 14, 197, 203, 7),
                Expect::Gauge(fraction, reading.2),
            );
        } else {
            add(
                "missing gauge reading",
                rect(g.x, g.y, 7, 7),
                Expect::ContainsColour(MINT, usize::MAX),
            );
        }
    }
}
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "fraction is clamped to the finite gauge width"
)]
fn bar_width(fraction: f32) -> usize {
    (fraction.clamp(0.0, 1.0) * 203.0).round() as usize
}

#[expect(
    clippy::too_many_lines,
    reason = "The dispatcher keeps all shape checks together"
)]
pub fn check(frame: &Frame, probes: &[Probe]) -> Vec<String> {
    let mut errors = Vec::new();
    for p in probes {
        let r = p.rect;
        let valid = frame.pixels.len() == 1024 * 768
            && r.width > 0
            && r.height > 0
            && (matches!(
                p.expect,
                Expect::Cursor | Expect::Divider | Expect::Scrollbar(_)
            ) || (r.width > 6 && r.height > 6))
            && r.x.checked_add(r.width).is_some_and(|end| end <= 1024)
            && r.y < 768
            && r.y.checked_add(r.height).is_some_and(|end| {
                end <= 768 || matches!(p.expect, Expect::Border(_) | Expect::BorderViewport(_, _))
            });
        if !valid {
            errors.push(format!("{}: invalid rectangle or frame", p.name));
            continue;
        }
        let pixel = |x: usize, y: usize| frame.pixels[y * 1024 + x];
        let count = |color| {
            (r.y + 3..r.y + r.height - 3)
                .flat_map(|y| (r.x + 3..r.x + r.width - 3).map(move |x| pixel(x, y)))
                .filter(|&p| p == color)
                .count()
        };
        let ok = match p.expect {
            Expect::Fill(color) => count(color) == (r.width - 6) * (r.height - 6),
            Expect::ContainsColour(color, minimum) => count(color) >= minimum,
            Expect::NotColour(color) => {
                (r.y..r.y + r.height).all(|y| (r.x..r.x + r.width).all(|x| pixel(x, y) != color))
            }
            Expect::Panel(color) => {
                let xs = [r.x + 7, r.x + r.width - 8];
                let ys = [r.y + 7, r.y + r.height - 8];
                ys.into_iter().all(|y| {
                    xs.into_iter().all(|x| {
                        (y - 1..=y + 1).all(|yy| (x - 1..=x + 1).all(|xx| pixel(xx, yy) == color))
                    })
                })
            }
            Expect::Scrollbar(thumb) => (r.x.saturating_sub(2)..=(r.x + 2).min(1024 - r.width))
                .any(|x| {
                    (r.y.saturating_sub(2)..=(r.y + 2).min(768 - r.height)).any(|y| {
                        (0..r.height).all(|offset| {
                            (x..x + r.width).all(|xx| {
                                let color = pixel(xx, y + offset);
                                if offset + 4 < thumb {
                                    color == MINT
                                } else if offset >= thumb + 4 {
                                    color == TRACK
                                } else {
                                    scrollbar_transition(color)
                                }
                            })
                        })
                    })
                }),
            Expect::Glyphs => {
                let mut runs = 0;
                let mut in_run = false;
                let mut pixels = 0;
                let mut first = None;
                for x in r.x..r.x + r.width {
                    let column = (r.y..r.y + r.height)
                        .filter(|&y| {
                            let value = pixel(x, y);
                            let red = (value >> 11) & 31;
                            let green = (value >> 5) & 63;
                            let blue = value & 31;
                            green > red * 2 + 4 && green > blue + 3 && green > 14
                        })
                        .count();
                    pixels += column;
                    if column > 0 {
                        first.get_or_insert(x);
                    }
                    if column > 0 && !in_run {
                        runs += 1;
                    }
                    in_run = column > 0;
                }
                runs >= 3 && pixels >= 20 && first.is_some_and(|x| x <= r.x + 12)
            }
            Expect::Cursor => {
                r.x >= 28
                    && r.y >= 84
                    && r.x + 9 <= 1008
                    && r.y + 2 <= 752
                    && (r.y.saturating_sub(2)..=(r.y + 2).min(765)).any(|y| {
                        (r.x.saturating_sub(2)..=(r.x + 2).min(1014)).any(|x| {
                            (y..y + 2).all(|yy| (x..x + 9).all(|xx| pixel(xx, yy) == MINT))
                                && (x..x + 9).all(|xx| {
                                    (y == 0 || pixel(xx, y - 1) != MINT) && pixel(xx, y + 2) != MINT
                                })
                                && (y..y + 2).all(|yy| {
                                    (x == 0 || pixel(x - 1, yy) != MINT) && pixel(x + 9, yy) != MINT
                                })
                        })
                    })
            }
            Expect::Divider => (r.y.saturating_sub(2)..=(r.y + 2).min(765)).any(|y| {
                (r.x..r.x + r.width).all(|x| {
                    pixel(x, y) == BORDER
                        && (y == 0 || pixel(x, y - 1) != BORDER)
                        && pixel(x, y + 1) != BORDER
                })
            }),
            Expect::Gauge(fraction, available) => {
                if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
                    false
                } else {
                    let width = if available { bar_width(fraction) } else { 0 };
                    (r.y.saturating_sub(2)..=(r.y + 2)).any(|top| {
                        (r.x.saturating_sub(2)..=(r.x + 2).min(1024 - r.width)).any(|left| {
                            let y = top + 3;
                            (3..r.width - 3).all(|offset| {
                                let color = pixel(left + offset, y);
                                if offset + 4 < width {
                                    color == MINT
                                } else if offset >= width + 4 {
                                    color == BORDER
                                } else {
                                    true
                                }
                            })
                        })
                    })
                }
            }
            Expect::Border(color) | Expect::BorderViewport(color, _) => {
                let clip_bottom = match p.expect {
                    Expect::BorderViewport(_, bottom) => bottom.min(768),
                    _ => 768,
                };
                let longest = |values: Vec<bool>| {
                    let mut run = 0;
                    let mut best = 0;
                    for value in values {
                        run = if value { run + 1 } else { 0 };
                        best = best.max(run);
                    }
                    best
                };
                let horizontal =
                    |nominal: usize| nominal.saturating_sub(2)..=(nominal + 2).min(767);
                let x0 = r.x + 3;
                let x1 = r.x + r.width - 3;
                let y0 = r.y + 3;
                let y1 = (r.y + r.height - 3).min(clip_bottom);
                let row = |y: usize| {
                    horizontal(y).any(|candidate| {
                        longest((x0..x1).map(|x| pixel(x, candidate) == color).collect()) * 5
                            >= (x1 - x0) * 4
                    })
                };
                let col = |x: usize| {
                    (x.saturating_sub(2)..=(x + 2).min(1023)).any(|candidate| {
                        longest((y0..y1).map(|y| pixel(candidate, y) == color).collect()) * 5
                            >= (y1 - y0) * 4
                    })
                };
                row(r.y)
                    && (r.y + r.height > clip_bottom || row(r.y + r.height - 1))
                    && col(r.x)
                    && col(r.x + r.width - 1)
            }
        };
        if !ok {
            errors.push(format!("{}: {:?} failed at {:?}", p.name, p.expect, r));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    fn image() -> Frame {
        Frame {
            pixels: vec![0; 1024 * 768],
            damaged: true,
        }
    }
    fn rect(x: usize, y: usize, width: usize, height: usize) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }
    #[test]
    fn fill_contains_and_forbidden_check_inset_pixels() {
        let mut f = image();
        for y in 13..17 {
            for x in 13..17 {
                f.pixels[y * 1024 + x] = 7;
            }
        }
        let r = rect(10, 10, 10, 10);
        assert_eq!(
            check(
                &f,
                &[
                    Probe {
                        name: "fill",
                        rect: r,
                        expect: Expect::Fill(7)
                    },
                    Probe {
                        name: "contains",
                        rect: r,
                        expect: Expect::ContainsColour(7, 16)
                    },
                    Probe {
                        name: "not",
                        rect: r,
                        expect: Expect::NotColour(8)
                    }
                ]
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            check(
                &f,
                &[
                    Probe {
                        name: "wrong fill",
                        rect: r,
                        expect: Expect::Fill(8)
                    },
                    Probe {
                        name: "missing",
                        rect: r,
                        expect: Expect::ContainsColour(7, 17)
                    },
                    Probe {
                        name: "forbidden",
                        rect: r,
                        expect: Expect::NotColour(7)
                    }
                ]
            )
            .len(),
            3
        );
    }
    #[test]
    fn border_tolerates_two_pixel_drift_but_detects_missing_edge() {
        let mut f = image();
        for x in 12..28 {
            f.pixels[12 * 1024 + x] = 9;
            f.pixels[27 * 1024 + x] = 9;
        }
        for y in 12..28 {
            f.pixels[y * 1024 + 12] = 9;
            f.pixels[y * 1024 + 27] = 9;
        }
        let p = Probe {
            name: "border",
            rect: rect(10, 10, 20, 20),
            expect: Expect::Border(9),
        };
        assert_eq!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
        for y in 12..28 {
            f.pixels[y * 1024 + 27] = 0;
        }
        assert_eq!(check(&f, &[p]).len(), 1);
    }
    #[test]
    fn border_accepts_translations_in_both_directions() {
        for delta in [-2isize, 2] {
            let mut f = image();
            let start = usize::try_from(30isize + delta).unwrap();
            let end = start + 19;
            for x in start..=end {
                f.pixels[start * 1024 + x] = 9;
                f.pixels[end * 1024 + x] = 9;
            }
            for y in start..=end {
                f.pixels[y * 1024 + start] = 9;
                f.pixels[y * 1024 + end] = 9;
            }
            let p = Probe {
                name: "translated",
                rect: rect(30, 30, 20, 20),
                expect: Expect::Border(9),
            };
            assert!(check(&f, &[p]).is_empty(), "delta {delta}");
        }
    }
    #[test]
    fn unexpected_divider_at_edge_of_band_is_rejected() {
        let mut f = image();
        for x in 20..120 {
            f.pixels[38 * 1024 + x] = BORDER;
        }
        let p = Probe {
            name: "unexpected divider",
            rect: rect(20, 30, 100, 9),
            expect: Expect::NotColour(BORDER),
        };
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn panel_rejects_shrunken_fill_and_short_field() {
        let mut f = image();
        let p = Probe {
            name: "panel",
            rect: rect(20, 20, 100, 80),
            expect: Expect::Panel(PANEL),
        };
        for y in 20..100 {
            for x in 20..120 {
                f.pixels[y * 1024 + x] = PANEL;
            }
        }
        assert_eq!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
        for y in 20..100 {
            for x in 105..120 {
                f.pixels[y * 1024 + x] = 0;
            }
        }
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn scrollbar_rejects_disconnected_swatches() {
        let mut f = image();
        let p = Probe {
            name: "scrollbar",
            rect: rect(100, 100, 4, 100),
            expect: Expect::Scrollbar(80),
        };
        for y in 100..200 {
            for x in 100..104 {
                f.pixels[y * 1024 + x] = if y < 180 { MINT } else { TRACK };
            }
        }
        assert_eq!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
        for y in 120..170 {
            f.pixels[y * 1024 + 102] = TRACK;
        }
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn title_requires_glyph_clusters_not_a_solid_patch() {
        let mut f = image();
        let p = Probe {
            name: "title",
            rect: rect(20, 20, 100, 20),
            expect: Expect::Glyphs,
        };
        for x in 24..60 {
            for y in 25..35 {
                f.pixels[y * 1024 + x] = MINT;
            }
        }
        assert_ne!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
        for gap in [30, 40, 50] {
            for y in 20..40 {
                f.pixels[y * 1024 + gap] = 0;
            }
        }
        assert_eq!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn title_moved_away_from_alignment_is_rejected() {
        let mut f = image();
        let p = Probe {
            name: "title",
            rect: rect(20, 20, 100, 20),
            expect: Expect::Glyphs,
        };
        for start in [60, 70, 80] {
            for x in start..start + 5 {
                for y in 25..35 {
                    f.pixels[y * 1024 + x] = MINT;
                }
            }
        }
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn cursor_outside_terminal_panel_is_rejected() {
        let mut f = image();
        for y in 84..86 {
            for x in 1008..1017 {
                f.pixels[y * 1024 + x] = MINT;
            }
        }
        let p = Probe {
            name: "cursor",
            rect: rect(1008, 84, 9, 2),
            expect: Expect::Cursor,
        };
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn thin_shapes_accept_drift_and_reject_wrong_shapes() {
        for delta in [-2isize, 2] {
            let mut f = image();
            let x = usize::try_from(30isize + delta).unwrap();
            let y = usize::try_from(100isize + delta).unwrap();
            for yy in y..y + 2 {
                for xx in x..x + 9 {
                    f.pixels[yy * 1024 + xx] = MINT;
                }
            }
            let p = Probe {
                name: "cursor",
                rect: rect(30, 100, 9, 2),
                expect: Expect::Cursor,
            };
            assert_eq!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
            f.pixels[(y + 2) * 1024 + x] = MINT;
            assert_ne!(check(&f, &[p]), Vec::<String>::new());
        }
        let mut f = image();
        for x in 20..120 {
            f.pixels[32 * 1024 + x] = BORDER;
        }
        let p = Probe {
            name: "divider",
            rect: rect(20, 30, 100, 1),
            expect: Expect::Divider,
        };
        assert_eq!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
        f.pixels[33 * 1024 + 50] = BORDER;
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn misplaced_cursor_and_divider_are_rejected() {
        let mut f = image();
        for y in 100..102 {
            for x in 34..43 {
                f.pixels[y * 1024 + x] = MINT;
            }
        }
        for x in 20..120 {
            f.pixels[34 * 1024 + x] = BORDER;
        }
        let cursor = Probe {
            name: "cursor",
            rect: rect(30, 100, 9, 2),
            expect: Expect::Cursor,
        };
        let divider = Probe {
            name: "divider",
            rect: rect(20, 30, 100, 1),
            expect: Expect::Divider,
        };
        assert_eq!(check(&f, &[cursor, divider]).len(), 2);
    }
    #[test]
    fn clipped_border_requires_visible_sides() {
        let mut f = image();
        for x in 30..50 {
            f.pixels[760 * 1024 + x] = 9;
        }
        for y in 760..768 {
            f.pixels[y * 1024 + 30] = 9;
            f.pixels[y * 1024 + 49] = 9;
        }
        let p = Probe {
            name: "clipped",
            rect: rect(30, 760, 20, 20),
            expect: Expect::Border(9),
        };
        assert_eq!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
        for y in 763..768 {
            f.pixels[y * 1024 + 49] = 0;
        }
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn gauge_requires_continuous_fill_and_track() {
        let p = Probe {
            name: "gauge",
            rect: rect(20, 20, 203, 7),
            expect: Expect::Gauge(0.5, true),
        };
        let mut f = image();
        for y in 20..27 {
            for x in 20..223 {
                f.pixels[y * 1024 + x] = if x < 122 { MINT } else { BORDER };
            }
        }
        assert_eq!(check(&f, std::slice::from_ref(&p)), Vec::<String>::new());
        for y in 20..27 {
            for x in 20..110 {
                f.pixels[y * 1024 + x] = BORDER;
            }
        }
        assert_ne!(check(&f, &[p]), Vec::<String>::new());
    }
    #[test]
    fn gauges_reject_wrong_zero_full_and_nonfinite_values() {
        let mut f = image();
        let r = rect(20, 20, 203, 7);
        for y in 20..27 {
            for x in 20..223 {
                f.pixels[y * 1024 + x] = BORDER;
            }
        }
        let probe = |fraction, available| Probe {
            name: "gauge",
            rect: r,
            expect: Expect::Gauge(fraction, available),
        };
        assert_eq!(
            check(&f, &[probe(0.0, true), probe(0.5, false)]),
            Vec::<String>::new()
        );
        assert_ne!(
            check(&f, &[probe(1.0, true), probe(f32::NAN, true)]),
            Vec::<String>::new()
        );
        for y in 20..27 {
            for x in 20..223 {
                f.pixels[y * 1024 + x] = MINT;
            }
        }
        assert_eq!(check(&f, &[probe(1.0, true)]), Vec::<String>::new());
        assert_ne!(check(&f, &[probe(0.0, true)]), Vec::<String>::new());
    }
    #[test]
    fn missing_gauge_fraction_fails_instead_of_skipping_the_bar() {
        use crate::harness::{SlintHarness, UiHarness, fixture_env};
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut harness = SlintHarness::start("monitor", env);
        let frame = harness.frame();
        let mut snapshot = harness.snapshot();
        snapshot.reading_fractions.clear();
        assert_ne!(
            check(&frame, &probes("monitor", &snapshot)),
            Vec::<String>::new()
        );
    }
    #[test]
    fn invalid_regions_and_short_frames_report_errors() {
        let mut f = image();
        f.pixels.clear();
        assert_eq!(
            check(
                &f,
                &[Probe {
                    name: "short",
                    rect: rect(0, 0, 20, 20),
                    expect: Expect::Fill(0)
                }]
            )
            .len(),
            1
        );
        let f = image();
        for r in [
            rect(1023, 0, 20, 20),
            rect(0, 0, 0, 10),
            rect(usize::MAX, 0, 20, 20),
        ] {
            assert_eq!(
                check(
                    &f,
                    &[Probe {
                        name: "invalid",
                        rect: r,
                        expect: Expect::Fill(0)
                    }]
                )
                .len(),
                1
            );
        }
    }
}
