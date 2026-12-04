use super::{Frame, Snapshot};
use hatos_graphics::Rect;

#[derive(Debug)]
pub enum Expect {
    Fill(u16),
    Border(u16),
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
            rect(16, 16, 350, 32)
        } else {
            rect(32, 32, 500, 48)
        },
        Expect::ContainsColour(MINT, 10),
    );
    let home = super::geometry::home_button(mode);
    if mode == "launcher" {
        add("no home button", home, Expect::NotColour(FIELD));
    } else {
        add(
            "home button",
            rect(home.x + 10, home.y + 1, 30, 9),
            Expect::Fill(FIELD),
        );
    }
    match mode {
        "launcher" => launcher_probes(&mut add, snapshot),
        "monitor" => monitor_probes(&mut add, snapshot),
        "console" => {
            add(
                "terminal panel",
                rect(400, 300, 50, 40),
                Expect::Fill(TERMINAL),
            );
            if let Some((row, col)) = snapshot.cursor {
                let x = 28 + usize::from(col) * 10;
                let y = 84 + usize::from(row) * 18;
                if x + 12 <= 1024 && y + 5 <= 768 {
                    add(
                        "terminal cursor",
                        rect(x - 3, y - 3, 15, 8),
                        Expect::ContainsColour(MINT, 12),
                    );
                }
            }
        }
        "notes" => add("notes panel", rect(400, 300, 50, 40), Expect::Fill(PANEL)),
        "files" => {
            add("path field", rect(900, 130, 60, 20), Expect::Fill(FIELD));
            add("query field", rect(900, 180, 60, 20), Expect::Fill(FIELD));
        }
        _ => {}
    }
    if mode != "launcher" && !console {
        let y = if mode == "monitor" { 264 } else { 96 };
        add(
            "divider",
            rect(100, y - 3, 600, 7),
            Expect::ContainsColour(BORDER, 590),
        );
    }
    result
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
                rect(x, y - 3, 467, 7),
                Expect::ContainsColour(color, 200),
            );
        }
    }
    add(
        "scrollbar thumb",
        rect(984, 140, 10, 80),
        Expect::ContainsColour(MINT, 100),
    );
    add(
        "scrollbar track",
        rect(984, 630, 10, 60),
        Expect::ContainsColour(TRACK, 100),
    );
}
fn monitor_probes(add: &mut impl FnMut(&'static str, Rect, Expect), snapshot: &Snapshot) {
    let names = ["gauge 0", "gauge 1", "gauge 2", "gauge 3"];
    for (index, name) in names.into_iter().enumerate() {
        let g = super::geometry::gauge_rect(index);
        add(name, rect(g.x + 150, g.y + 25, 30, 15), Expect::Fill(PANEL));
        if let (Some(&fraction), Some(reading)) = (
            snapshot.reading_fractions.get(index),
            snapshot.readings.get(index),
        ) {
            let width = if reading.2 { bar_width(fraction) } else { 0 };
            if width > 8 {
                add(
                    name,
                    rect(g.x + 14 + width - 7, 197, 7, 7),
                    Expect::Fill(MINT),
                );
            }
            if width < 195 {
                add(
                    name,
                    rect(g.x + 14 + width + 1, 197, 7, 7),
                    Expect::Fill(BORDER),
                );
            }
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

pub fn check(frame: &Frame, probes: &[Probe]) -> Vec<String> {
    let mut errors = Vec::new();
    for p in probes {
        let r = p.rect;
        let valid = frame.pixels.len() == 1024 * 768
            && r.width > 6
            && r.height > 6
            && r.x.checked_add(r.width).is_some_and(|end| end <= 1024)
            && r.y.checked_add(r.height).is_some_and(|end| end <= 768);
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
            Expect::NotColour(color) => count(color) == 0,
            Expect::Border(color) => {
                let horizontal = |y0| {
                    (r.x + 3..r.x + r.width - 3)
                        .filter(|&x| (y0..y0 + 4).any(|y| pixel(x, y) == color))
                        .count()
                        >= (r.width - 6) / 2
                };
                let vertical = |x0| {
                    (r.y + 3..r.y + r.height - 3)
                        .filter(|&y| (x0..x0 + 4).any(|x| pixel(x, y) == color))
                        .count()
                        >= (r.height - 6) / 2
                };
                horizontal(r.y)
                    && horizontal(r.y + r.height - 4)
                    && vertical(r.x)
                    && vertical(r.x + r.width - 4)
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
