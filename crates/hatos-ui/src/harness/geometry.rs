use hatos_graphics::Rect;
pub fn tile_rect(index: usize) -> Rect {
    Rect {
        x: 32 + (index % 2) * 479,
        y: 131 + (index / 2) * 228,
        width: 467,
        height: 214,
    }
}
pub fn home_button(mode: &str) -> Rect {
    if mode == "console" {
        Rect {
            x: 928,
            y: 16,
            width: 80,
            height: 32,
        }
    } else {
        Rect {
            x: 876,
            y: 36,
            width: 116,
            height: 40,
        }
    }
}
pub fn gauge_rect(i: usize) -> Rect {
    Rect {
        x: 32 + i * 243,
        y: 96,
        width: 231,
        height: 152,
    }
}
pub fn terminal_panel() -> Rect {
    Rect {
        x: 16,
        y: 56,
        width: 992,
        height: 696,
    }
}
pub fn path_input() -> Rect {
    Rect {
        x: 136,
        y: 129,
        width: 856,
        height: 40,
    }
}
pub fn query_input() -> Rect {
    Rect {
        x: 136,
        y: 177,
        width: 856,
        height: 40,
    }
}
