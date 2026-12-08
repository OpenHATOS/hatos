use hatos_graphics::accessibility::ContrastTheme;
use iced_core::{Border, Color, Theme};
use iced_widget::{button, container, scrollable, text_editor, text_input};

pub const BG: Color = Color::from_rgb8(0x10, 0x19, 0x22);
pub const PANEL: Color = Color::from_rgb8(0x17, 0x25, 0x30);
pub const FIELD: Color = Color::from_rgb8(0x1c, 0x2b, 0x38);
pub const BORDER: Color = Color::from_rgb8(0x6b, 0x83, 0x96);
pub const MINT: Color = Color::from_rgb8(0x76, 0xe4, 0xc0);
pub const LIGHT: Color = Color::from_rgb8(0xe1, 0xea, 0xf0);
pub const MUTED: Color = Color::from_rgb8(0xa7, 0xba, 0xc8);
pub const TERMINAL: Color = Color::from_rgb8(0x0d, 0x15, 0x1d);

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub panel: Color,
    pub panel_hover: Color,
    pub field: Color,
    pub border: Color,
    pub accent: Color,
    pub text: Color,
    pub muted: Color,
    pub terminal: Color,
    pub focus: Color,
    pub alert_bg: Color,
    pub alert_border: Color,
    pub alert_text: Color,
    pub scroll_track: Color,
    pub divider: Color,
}

#[must_use]
pub const fn palette(theme: ContrastTheme) -> Palette {
    match theme {
        ContrastTheme::Dark => Palette {
            bg: BG,
            panel: PANEL,
            panel_hover: Color::from_rgb8(0x23, 0x3b, 0x49),
            field: FIELD,
            border: BORDER,
            accent: MINT,
            text: LIGHT,
            muted: MUTED,
            terminal: TERMINAL,
            focus: MINT,
            alert_bg: Color::from_rgb8(0x3b, 0x1d, 0x1d),
            alert_border: Color::from_rgb8(0xff, 0x9e, 0x8a),
            alert_text: Color::from_rgb8(0xff, 0xdf, 0xd8),
            scroll_track: Color::from_rgb8(0x26, 0x39, 0x47),
            divider: BORDER,
        },
        ContrastTheme::Light => Palette {
            bg: Color::from_rgb8(0xf4, 0xf7, 0xfa),
            panel: Color::from_rgb8(0xff, 0xff, 0xff),
            panel_hover: Color::from_rgb8(0xe6, 0xee, 0xf5),
            field: Color::from_rgb8(0xee, 0xf3, 0xf7),
            border: Color::from_rgb8(0x5b, 0x6d, 0x7c),
            accent: Color::from_rgb8(0x0b, 0x5d, 0x47),
            text: Color::from_rgb8(0x10, 0x19, 0x22),
            muted: Color::from_rgb8(0x3b, 0x4c, 0x5a),
            terminal: Color::from_rgb8(0xff, 0xff, 0xff),
            focus: Color::from_rgb8(0x00, 0x44, 0xcc),
            alert_bg: Color::from_rgb8(0xfd, 0xec, 0xea),
            alert_border: Color::from_rgb8(0x9e, 0x1c, 0x1c),
            alert_text: Color::from_rgb8(0x6e, 0x11, 0x11),
            scroll_track: Color::from_rgb8(0xd0, 0xdc, 0xe6),
            divider: Color::from_rgb8(0x5b, 0x6d, 0x7c),
        },
        ContrastTheme::HighContrastDark => Palette {
            bg: Color::from_rgb8(0x00, 0x00, 0x00),
            panel: Color::from_rgb8(0x0a, 0x0a, 0x0a),
            panel_hover: Color::from_rgb8(0x1f, 0x1f, 0x1f),
            field: Color::from_rgb8(0x00, 0x00, 0x00),
            border: Color::from_rgb8(0xff, 0xff, 0xff),
            accent: Color::from_rgb8(0xff, 0xea, 0x00),
            text: Color::from_rgb8(0xff, 0xff, 0xff),
            muted: Color::from_rgb8(0xe6, 0xe6, 0xe6),
            terminal: Color::from_rgb8(0x00, 0x00, 0x00),
            focus: Color::from_rgb8(0x00, 0xff, 0xff),
            alert_bg: Color::from_rgb8(0x2b, 0x00, 0x00),
            alert_border: Color::from_rgb8(0xff, 0xea, 0x00),
            alert_text: Color::from_rgb8(0xff, 0xff, 0xff),
            scroll_track: Color::from_rgb8(0x2a, 0x2a, 0x2a),
            divider: Color::from_rgb8(0xff, 0xff, 0xff),
        },
        ContrastTheme::HighContrastLight => Palette {
            bg: Color::from_rgb8(0xff, 0xff, 0xff),
            panel: Color::from_rgb8(0xff, 0xff, 0xff),
            panel_hover: Color::from_rgb8(0xe6, 0xe6, 0xe6),
            field: Color::from_rgb8(0xff, 0xff, 0xff),
            border: Color::from_rgb8(0x00, 0x00, 0x00),
            accent: Color::from_rgb8(0x00, 0x00, 0xaa),
            text: Color::from_rgb8(0x00, 0x00, 0x00),
            muted: Color::from_rgb8(0x1a, 0x1a, 0x1a),
            terminal: Color::from_rgb8(0xff, 0xff, 0xff),
            focus: Color::from_rgb8(0xb3, 0x00, 0x00),
            alert_bg: Color::from_rgb8(0xff, 0xf5, 0xcc),
            alert_border: Color::from_rgb8(0x00, 0x00, 0x00),
            alert_text: Color::from_rgb8(0x00, 0x00, 0x00),
            scroll_track: Color::from_rgb8(0xcc, 0xcc, 0xcc),
            divider: Color::from_rgb8(0x00, 0x00, 0x00),
        },
    }
}

pub fn panel(color: Color, radius: f32) -> container::Style {
    container::Style::default()
        .background(color)
        .border(Border::default().rounded(radius))
}

pub fn bordered_panel(color: Color, border: Color, width: f32, radius: f32) -> container::Style {
    container::Style::default()
        .background(color)
        .border(Border::default().rounded(radius).width(width).color(border))
}

pub fn alert_panel(pal: Palette) -> container::Style {
    bordered_panel(pal.alert_bg, pal.alert_border, 2.0, 8.0)
}

pub fn home(pal: Palette, focused: bool, status: button::Status) -> button::Style {
    let border = if focused {
        Border::default().rounded(8).width(2.0).color(pal.focus)
    } else {
        Border::default().rounded(8)
    };
    button::Style {
        background: Some(
            if status == button::Status::Hovered {
                pal.panel_hover
            } else {
                pal.field
            }
            .into(),
        ),
        text_color: pal.text,
        border,
        ..button::Style::default()
    }
}

pub fn a11y_button(
    pal: Palette,
    focused: bool,
    active: bool,
    status: button::Status,
) -> button::Style {
    let border = if focused {
        Border::default().rounded(8).width(2.0).color(pal.focus)
    } else if active {
        Border::default().rounded(8).width(2.0).color(pal.accent)
    } else {
        Border::default().rounded(8).width(1.0).color(pal.border)
    };
    button::Style {
        background: Some(
            if status == button::Status::Hovered {
                pal.panel_hover
            } else {
                pal.panel
            }
            .into(),
        ),
        text_color: pal.text,
        border,
        ..button::Style::default()
    }
}

pub fn tile(pal: Palette, status: button::Status, selected: bool) -> button::Style {
    button::Style {
        background: Some(
            if status == button::Status::Hovered {
                pal.panel_hover
            } else {
                pal.panel
            }
            .into(),
        ),
        text_color: pal.text,
        border: Border::default()
            .rounded(12)
            .width(if selected { 3 } else { 1 })
            .color(if selected { pal.focus } else { pal.border }),
        ..button::Style::default()
    }
}

pub fn scroll(pal: Palette, theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    style.vertical_rail = scrollable::Rail {
        background: Some(pal.scroll_track.into()),
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: pal.accent.into(),
            border: Border::default(),
        },
    };
    style
}

pub fn input(pal: Palette, focused: bool, status: text_input::Status) -> text_input::Style {
    let is_focused = focused || matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: pal.field.into(),
        border: Border::default()
            .rounded(6)
            .width(if is_focused { 2.0 } else { 0.0 })
            .color(if is_focused { pal.focus } else { pal.border }),
        icon: pal.muted,
        placeholder: pal.muted,
        value: pal.text,
        selection: pal.panel_hover,
    }
}

pub fn editor(pal: Palette, focused: bool, status: text_editor::Status) -> text_editor::Style {
    let is_focused = focused || matches!(status, text_editor::Status::Focused { .. });
    text_editor::Style {
        background: pal.panel.into(),
        border: Border::default()
            .rounded(4)
            .width(if is_focused { 2.0 } else { 0.0 })
            .color(if is_focused { pal.focus } else { pal.border }),
        placeholder: pal.muted,
        value: pal.text,
        selection: pal.panel_hover,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(color: Color) -> f64 {
        fn channel(c: f32) -> f64 {
            let v = f64::from(c);
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
    }

    fn contrast_ratio(a: Color, b: Color) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn all_palettes_meet_wcag_aa_contrast() {
        for theme in ContrastTheme::ALL {
            let pal = palette(theme);
            let min_text = match theme {
                ContrastTheme::HighContrastDark | ContrastTheme::HighContrastLight => 7.0,
                ContrastTheme::Dark | ContrastTheme::Light => 4.5,
            };
            for (name, fg, bg) in [
                ("text on bg", pal.text, pal.bg),
                ("text on panel", pal.text, pal.panel),
                ("text on field", pal.text, pal.field),
                ("text on terminal", pal.text, pal.terminal),
                ("muted on bg", pal.muted, pal.bg),
                ("muted on panel", pal.muted, pal.panel),
                ("muted on field", pal.muted, pal.field),
                ("accent on bg", pal.accent, pal.bg),
                ("accent on panel", pal.accent, pal.panel),
                ("alert text on alert bg", pal.alert_text, pal.alert_bg),
            ] {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= min_text,
                    "{theme:?} {name}: contrast {ratio:.2} < {min_text}"
                );
            }
            for (name, fg, bg) in [
                ("border on bg", pal.border, pal.bg),
                ("border on panel", pal.border, pal.panel),
                ("focus on bg", pal.focus, pal.bg),
                ("focus on panel", pal.focus, pal.panel),
                ("focus on field", pal.focus, pal.field),
                ("alert border on bg", pal.alert_border, pal.bg),
                ("accent on scroll track", pal.accent, pal.scroll_track),
            ] {
                let ratio = contrast_ratio(fg, bg);
                assert!(ratio >= 3.0, "{theme:?} {name}: contrast {ratio:.2} < 3.0");
            }
        }
    }
}
