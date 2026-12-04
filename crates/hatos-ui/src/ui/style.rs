use iced_core::{Border, Color, Theme};
use iced_widget::{button, container, scrollable, text_editor, text_input};

pub const BG: Color = Color::from_rgb8(0x10, 0x19, 0x22);
pub const PANEL: Color = Color::from_rgb8(0x17, 0x25, 0x30);
pub const FIELD: Color = Color::from_rgb8(0x1c, 0x2b, 0x38);
pub const BORDER: Color = Color::from_rgb8(0x34, 0x45, 0x54);
pub const MINT: Color = Color::from_rgb8(0x76, 0xe4, 0xc0);
pub const LIGHT: Color = Color::from_rgb8(0xe1, 0xea, 0xf0);
pub const MUTED: Color = Color::from_rgb8(0xa7, 0xba, 0xc8);
pub const TERMINAL: Color = Color::from_rgb8(0x0d, 0x15, 0x1d);

pub fn panel(color: Color, radius: f32) -> container::Style {
    container::Style::default()
        .background(color)
        .border(Border::default().rounded(radius))
}

pub fn home(_: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(
            if status == button::Status::Hovered {
                BORDER
            } else {
                FIELD
            }
            .into(),
        ),
        text_color: LIGHT,
        border: Border::default().rounded(8),
        ..button::Style::default()
    }
}

pub fn tile(status: button::Status, selected: bool) -> button::Style {
    button::Style {
        background: Some(
            if status == button::Status::Hovered {
                Color::from_rgb8(0x23, 0x3b, 0x49)
            } else {
                PANEL
            }
            .into(),
        ),
        text_color: LIGHT,
        border: Border::default()
            .rounded(12)
            .width(1)
            .color(if selected { MINT } else { BORDER }),
        ..button::Style::default()
    }
}

pub fn scroll(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    style.vertical_rail = scrollable::Rail {
        background: Some(Color::from_rgb8(0x26, 0x39, 0x47).into()),
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: MINT.into(),
            border: Border::default(),
        },
    };
    style
}

pub fn input(_: &Theme, _: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: FIELD.into(),
        border: Border::default().rounded(6),
        icon: MUTED,
        placeholder: MUTED,
        value: LIGHT,
        selection: BORDER,
    }
}

pub fn editor(_: &Theme, _: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: PANEL.into(),
        border: Border::default().rounded(12),
        placeholder: MUTED,
        value: LIGHT,
        selection: BORDER,
    }
}
