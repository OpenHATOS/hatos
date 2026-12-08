use super::{AppEntry, FocusControl, Gauge, Message, Mode, State, icons, style};
use crate::render::{Element, MONO};
use hatos_graphics::{
    Rect,
    accessibility::{MAX_TEXT_SCALE, MIN_TEXT_SCALE, scale_factor},
};
use iced_core::{
    Color,
    Length::Fill,
    Pixels, Point,
    alignment::{Horizontal, Vertical},
    text::{LineHeight, Wrapping},
};
use iced_widget::{
    Column, Row, Space, button, column, container, pin, row, scrollable, stack, svg, text,
    text_editor, text_input,
};

pub const LAUNCHER_SCROLL: &str = "launcher-grid";
pub const ROW_HEIGHT: f32 = 228.0;
pub const NOTES_EDITOR: &str = "notes-editor";
pub const FILES_PATH: &str = "files-path";
pub const FILES_QUERY: &str = "files-query";

#[must_use]
pub fn row_height(text_scale_percent: u16) -> f32 {
    if text_scale_percent <= 100 {
        ROW_HEIGHT
    } else {
        (214.0 * scale_factor(text_scale_percent)).round() + 14.0
    }
}

/// Compute the logical 1024x768 rectangle of the active keyboard focus target for compositor panning.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "computed coordinates are clamped to the 1024x768 display"
)]
pub fn focus_rect(state: &State) -> Rect {
    let factor = scale_factor(state.accessibility.text_scale_percent);
    let pad = if state.mode == Mode::Console { 16 } else { 32 };
    match state.focus_target {
        FocusControl::None => Rect::clip(0, 0, 16, 16).unwrap_or(Rect::FULL),
        FocusControl::LauncherGrid => {
            let row = i32::try_from(state.selected / 2).unwrap_or(0).min(2);
            let col = i32::try_from(state.selected % 2).unwrap_or(0);
            let tile_h = (214.0 * factor).round() as i32;
            let row_h = row_height(state.accessibility.text_scale_percent) as i32;
            let panel_offset = if state.a11y_panel_open { 68 } else { 0 };
            let y = (130 + panel_offset + row * row_h).min(680);
            let x = 39 + col * 479;
            Rect::clip(x, y, 467, tile_h).unwrap_or(Rect::FULL)
        }
        FocusControl::A11yToggle => {
            let w = (140.0 * factor.min(1.5)).round() as i32;
            let h = (36.0 * factor.min(1.5)).round() as i32;
            Rect::clip(1024 - pad - w, pad, w, h).unwrap_or(Rect::FULL)
        }
        FocusControl::A11yTheme => Rect::clip(32, 96, 260, 44).unwrap_or(Rect::FULL),
        FocusControl::A11yScaleDown => Rect::clip(304, 96, 80, 44).unwrap_or(Rect::FULL),
        FocusControl::A11yScaleUp => Rect::clip(460, 96, 80, 44).unwrap_or(Rect::FULL),
        FocusControl::A11yMotion => Rect::clip(552, 96, 240, 44).unwrap_or(Rect::FULL),
        FocusControl::HomeButton => {
            let (w, h) = if state.mode == Mode::Console {
                (
                    (80.0 * factor.min(1.5)).round() as i32,
                    (32.0 * factor.min(1.5)).round() as i32,
                )
            } else {
                (
                    (116.0 * factor.min(1.5)).round() as i32,
                    (40.0 * factor.min(1.5)).round() as i32,
                )
            };
            Rect::clip(1024 - pad - w, pad, w, h).unwrap_or(Rect::FULL)
        }
        FocusControl::FilesPath => {
            let h = (40.0 * factor).round() as i32;
            Rect::clip(136, 113, 856, h).unwrap_or(Rect::FULL)
        }
        FocusControl::FilesQuery => {
            let h = (40.0 * factor).round() as i32;
            Rect::clip(136, 113 + h + 8, 856, h).unwrap_or(Rect::FULL)
        }
        FocusControl::NotesEditor => Rect::clip(32, 140, 960, 520).unwrap_or(Rect::FULL),
        FocusControl::ConsoleTerminal => {
            if let Some((row, col)) = state.terminal.cursor {
                let col_pitch = if factor <= 1.0 { 10.0 } else { 10.0 * factor };
                let row_pitch = if factor <= 1.0 { 18.0 } else { 18.0 * factor };
                let x = (28.0 + f32::from(col) * col_pitch).round() as i32;
                let y = (76.0 + f32::from(row) * row_pitch).round() as i32;
                Rect::clip(x.saturating_sub(24), y.saturating_sub(24), 96, 72).unwrap_or(Rect::FULL)
            } else {
                Rect::clip(16, 56, 992, 696).unwrap_or(Rect::FULL)
            }
        }
    }
}

pub fn view(state: &State) -> Element<'_, Message> {
    let pal = style::palette(state.accessibility.theme);
    let factor = scale_factor(state.accessibility.text_scale_percent);
    let console = state.mode == Mode::Console;
    let mut body = column![header(state, pal, factor)]
        .width(Fill)
        .height(Fill)
        .padding(if console { 16 } else { 32 })
        .spacing(if console { 8 } else { 16 });
    if state.mode == Mode::Launcher {
        return launcher_view(state, body, pal, factor);
    }
    if console {
        return body.push(terminal(state, pal, factor)).into();
    }
    if state.mode == Mode::Monitor {
        body = body.push(monitor_gauges(state, pal, factor));
    }
    body = body.push(block(pal.divider, Fill, 1, 0.0));
    body = match state.mode {
        Mode::Notes => body
            .push(
                text("Scratchpad / kept while this app is running")
                    .size(16.0 * factor)
                    .line_height(Pixels(18.0 * factor))
                    .wrapping(Wrapping::WordOrGlyph)
                    .color(pal.muted),
            )
            .push(
                text_editor(&state.note)
                    .id(NOTES_EDITOR)
                    .height(Fill)
                    .padding(20)
                    .size(22.0 * factor)
                    .wrapping(Wrapping::WordOrGlyph)
                    .on_action(Message::NoteAction)
                    .style(move |_, status| {
                        style::editor(pal, state.focus_target == FocusControl::NotesEditor, status)
                    }),
            ),
        Mode::Clock => body
            .push(text("Guest uptime").size(20.0 * factor).color(pal.muted))
            .push(
                text(&state.big_value)
                    .size((94.0 * factor).min(136.0))
                    .color(pal.text)
                    .width(Fill)
                    .height(Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
            ),
        Mode::Files => body
            .push(
                column![
                    field(
                        state,
                        pal,
                        factor,
                        "Directory",
                        FILES_PATH,
                        &state.path,
                        state.focus_target == FocusControl::FilesPath,
                        Message::PathEdited
                    ),
                    field(
                        state,
                        pal,
                        factor,
                        "Search",
                        FILES_QUERY,
                        &state.query,
                        state.focus_target == FocusControl::FilesQuery,
                        Message::QueryEdited
                    ),
                ]
                .spacing(8),
            )
            .push(details(&state.details, true, pal, factor)),
        _ => body.push(details(&state.details, false, pal, factor)),
    };
    body.push(
        text("Super / Windows key returns to Applications")
            .size((14.0 * factor).min(20.0))
            .line_height(Pixels((16.0 * factor).min(24.0)))
            .color(pal.muted),
    )
    .push(
        text(format!("App process / PID {}", state.session_pid))
            .size((12.0 * factor).min(18.0))
            .line_height(Pixels((14.0 * factor).min(22.0)))
            .color(pal.muted),
    )
    .into()
}

fn launcher_view<'a>(
    state: &'a State,
    mut body: Column<'a, Message, iced_core::Theme, crate::render::Renderer>,
    pal: style::Palette,
    factor: f32,
) -> Element<'a, Message> {
    if state.a11y_panel_open {
        body = body.push(a11y_panel(state, pal, factor));
    }
    let alert = state.launch_status.starts_with("Storage unavailable")
        || state.launch_status.starts_with("Could not open");
    let status_el: Element<'_, Message> = if alert {
        container(
            text(format!("ALERT: {}", state.launch_status))
                .size((16.0 * factor).min(24.0))
                .line_height(Pixels((18.0 * factor).min(28.0)))
                .wrapping(Wrapping::WordOrGlyph)
                .color(pal.alert_text),
        )
        .width(Fill)
        .padding([8, 12])
        .style(move |_| style::alert_panel(pal))
        .into()
    } else {
        text(&state.launch_status)
            .size((16.0 * factor).min(22.0))
            .line_height(Pixels((18.0 * factor).min(26.0)))
            .wrapping(Wrapping::WordOrGlyph)
            .color(pal.muted)
            .into()
    };
    body.push(status_el)
        .push(launcher(state, pal, factor))
        .push(
            text("Tab: focus / Arrows + Enter: launch / Ctrl+Alt+=/-/0: zoom")
                .size((14.0 * factor).min(20.0))
                .line_height(Pixels((16.0 * factor).min(24.0)))
                .wrapping(Wrapping::WordOrGlyph)
                .color(pal.muted),
        )
        .into()
}

fn header(state: &State, pal: style::Palette, factor: f32) -> Element<'_, Message> {
    let console = state.mode == Mode::Console;
    let title = if state.mode == Mode::Launcher {
        "Applications"
    } else {
        &state.app_title
    };
    let header_scale = factor.min(1.5);
    let mut header = row![
        text(title)
            .size(if console {
                18.0 * header_scale
            } else {
                29.0 * header_scale
            })
            .color(pal.accent),
        Space::new().width(Fill)
    ]
    .height(if console {
        32.0 * header_scale
    } else {
        48.0 * header_scale
    })
    .align_y(Vertical::Center);
    if state.mode == Mode::Launcher {
        let focused = state.focus_target == FocusControl::A11yToggle;
        let active = state.a11y_panel_open;
        let label = if active {
            "Accessibility [-]"
        } else {
            "Accessibility [+]"
        };
        header = header.push(
            button(
                text(label)
                    .size(14.0 * factor.min(1.25))
                    .width(Fill)
                    .height(Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
            )
            .width(152.0 * factor.min(1.35))
            .height(36.0 * factor.min(1.35))
            .padding([4, 10])
            .on_press(Message::ToggleA11yPanel)
            .style(move |_, status| style::a11y_button(pal, focused, active, status)),
        );
    } else {
        let focused = state.focus_target == FocusControl::HomeButton;
        header = header.push(
            button(
                text("< Apps")
                    .size(if console { 14.0 } else { 16.0 } * factor.min(1.35))
                    .width(Fill)
                    .height(Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
            )
            .width(if console {
                80.0 * header_scale
            } else {
                116.0 * header_scale
            })
            .height(if console {
                32.0 * header_scale
            } else {
                40.0 * header_scale
            })
            .padding(0)
            .on_press(Message::Home)
            .style(move |_, status| style::home(pal, focused, status)),
        );
    }
    header.into()
}

fn a11y_panel(state: &State, pal: style::Palette, factor: f32) -> Element<'_, Message> {
    let btn_size = (14.0 * factor).min(20.0);
    let btn_height = (38.0 * factor).min(52.0);
    let scale = state.accessibility.text_scale_percent;
    let theme_focused = state.focus_target == FocusControl::A11yTheme;
    let down_focused = state.focus_target == FocusControl::A11yScaleDown;
    let up_focused = state.focus_target == FocusControl::A11yScaleUp;
    let motion_focused = state.focus_target == FocusControl::A11yMotion;
    let motion_label = if state.accessibility.reduced_motion {
        "Motion: Reduced"
    } else {
        "Motion: Standard"
    };

    let controls = row![
        button(
            text(format!("Theme: {}", state.accessibility.theme.label()))
                .size(btn_size)
                .align_y(Vertical::Center),
        )
        .height(btn_height)
        .padding([6, 12])
        .on_press(Message::CycleTheme)
        .style(move |_, status| style::a11y_button(pal, theme_focused, false, status)),
        button(text("A-").size(btn_size).align_y(Vertical::Center))
            .height(btn_height)
            .padding([6, 12])
            .on_press(Message::ScaleDown)
            .style(move |_, status| {
                style::a11y_button(pal, down_focused, scale > MIN_TEXT_SCALE, status)
            }),
        container(
            text(format!("Text {scale}%"))
                .size(btn_size)
                .color(pal.text)
                .align_y(Vertical::Center),
        )
        .height(btn_height)
        .padding([6, 8])
        .align_y(Vertical::Center),
        button(text("A+").size(btn_size).align_y(Vertical::Center))
            .height(btn_height)
            .padding([6, 12])
            .on_press(Message::ScaleUp)
            .style(move |_, status| {
                style::a11y_button(pal, up_focused, scale >= MAX_TEXT_SCALE, status)
            }),
        button(text(motion_label).size(btn_size).align_y(Vertical::Center))
            .height(btn_height)
            .padding([6, 12])
            .on_press(Message::ToggleReducedMotion)
            .style(move |_, status| {
                style::a11y_button(
                    pal,
                    motion_focused,
                    state.accessibility.reduced_motion,
                    status,
                )
            }),
    ]
    .spacing(8)
    .align_y(Vertical::Center);

    container(controls)
        .width(Fill)
        .padding(8)
        .style(move |_| style::bordered_panel(pal.panel, pal.border, 1.0, 10.0))
        .into()
}

fn launcher(state: &State, pal: style::Palette, factor: f32) -> Element<'_, Message> {
    let tile_height = if state.accessibility.text_scale_percent <= 100 {
        214.0
    } else {
        (214.0 * factor).round()
    };
    let spacer = row_height(state.accessibility.text_scale_percent) - tile_height;
    let grid_focused = state.focus_target == FocusControl::LauncherGrid;
    let rows = state
        .entries
        .chunks(2)
        .enumerate()
        .map(|(row_index, entries)| {
            let tiles = entries.iter().enumerate().map(|(col, entry)| {
                tile(
                    entry,
                    grid_focused && state.selected == row_index * 2 + col,
                    pal,
                    factor,
                    tile_height,
                )
            });
            column![
                Row::with_children(tiles).spacing(12),
                Space::new().height(spacer)
            ]
            .into()
        });
    let scroll = scrollable(Column::with_children(rows).padding(iced_core::padding::left(7)))
        .id(LAUNCHER_SCROLL)
        .height(Fill)
        .width(Fill)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(4)
                .scroller_width(4)
                .margin(1)
                .spacing(1),
        ))
        .style(move |theme, status| style::scroll(pal, theme, status));
    scroll.into()
}

fn tile(
    entry: &AppEntry,
    selected: bool,
    pal: style::Palette,
    factor: f32,
    tile_height: f32,
) -> Element<'_, Message> {
    let (label, color) = entry.pid.as_ref().map_or_else(
        || ("[--] Launch app".into(), pal.muted),
        |pid| (format!("[ON] Running / PID {pid}"), pal.accent),
    );
    let icon_size = if factor <= 1.0 {
        52.0
    } else {
        (52.0 * factor.min(1.35)).round()
    };
    button(
        column![
            svg(icons::icon_for(&entry.id, entry.icon_path.as_deref()))
                .width(icon_size)
                .height(icon_size),
            text(&entry.name)
                .size(22.0 * factor)
                .wrapping(Wrapping::WordOrGlyph)
                .color(pal.text),
            text(&entry.description)
                .size(14.0 * factor)
                .wrapping(Wrapping::WordOrGlyph)
                .color(pal.muted),
            text(label)
                .size(12.0 * factor)
                .wrapping(Wrapping::WordOrGlyph)
                .color(color),
        ]
        .spacing(8),
    )
    .width(467)
    .height(tile_height)
    .padding(20)
    .on_press(Message::Launch(entry.id.clone()))
    .style(move |_, status| style::tile(pal, status, selected))
    .into()
}

fn monitor_gauges(state: &State, pal: style::Palette, factor: f32) -> Element<'_, Message> {
    if state.accessibility.text_scale_percent <= 125 {
        return Row::with_children(
            state
                .readings
                .iter()
                .map(|r| gauge(r, pal, factor, 231.0, 152.0, 203.0)),
        )
        .spacing(12)
        .into();
    }
    let card_h = (152.0 * factor).round();
    let rows = state.readings.chunks(2).map(|pair| {
        Row::with_children(
            pair.iter()
                .map(|r| gauge(r, pal, factor, 466.0, card_h, 438.0)),
        )
        .spacing(12)
        .into()
    });
    scrollable(Column::with_children(rows).spacing(12))
        .height(Fill)
        .width(Fill)
        .style(move |theme, status| style::scroll(pal, theme, status))
        .into()
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "percentage display clamps finite fractions to 0..=100"
)]
fn gauge(
    reading: &Gauge,
    pal: style::Palette,
    factor: f32,
    card_width: f32,
    card_height: f32,
    bar_width: f32,
) -> Element<'_, Message> {
    let fraction = if reading.available {
        reading.fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let status_badge = if reading.available {
        format!("[OK {}%]", (fraction * 100.0).round() as u32)
    } else {
        "[N/A]".into()
    };
    let detail_line = if reading.detail.is_empty() {
        status_badge
    } else {
        format!("{} {status_badge}", reading.detail)
    };
    let bar = stack![
        block(pal.border, Fill, 7, 3.0),
        block(pal.accent, bar_width * fraction, 7, 3.0),
    ]
    .width(Fill)
    .height(7);
    container(
        column![
            text(&reading.title)
                .size(15.0 * factor)
                .line_height(Pixels(22.0 * factor))
                .wrapping(Wrapping::WordOrGlyph)
                .color(pal.muted),
            text(&reading.value)
                .size(26.0 * factor)
                .line_height(Pixels(45.0 * factor))
                .wrapping(Wrapping::WordOrGlyph)
                .color(if reading.available {
                    pal.text
                } else {
                    pal.muted
                }),
            bar,
            text(detail_line)
                .size(11.0 * factor)
                .wrapping(Wrapping::WordOrGlyph)
                .color(pal.muted),
        ]
        .spacing(10),
    )
    .padding(14)
    .width(card_width)
    .height(card_height)
    .clip(true)
    .style(move |_| style::panel(pal.panel, 8.0))
    .into()
}

fn terminal(state: &State, pal: style::Palette, factor: f32) -> Element<'_, Message> {
    let font_size = if factor <= 1.0 {
        16.667
    } else {
        16.667 * factor
    };
    let line_height = if factor <= 1.0 { 18.0 } else { 18.0 * factor };
    let col_pitch = if factor <= 1.0 { 10.0 } else { 10.0 * factor };
    let focused = state.focus_target == FocusControl::ConsoleTerminal;
    let rows = Column::with_children(state.terminal.rows.iter().map(|line| {
        text(line)
            .font(MONO)
            .size(font_size)
            .line_height(LineHeight::Absolute(Pixels(line_height)))
            .wrapping(Wrapping::None)
            .height(line_height)
            .color(pal.text)
            .into()
    }));
    let status = container(
        text(&state.terminal.status)
            .size((14.0 * factor).min(20.0))
            .color(pal.accent),
    )
    .padding(iced_core::padding::left(12).bottom(7))
    .height(Fill)
    .align_y(Vertical::Bottom);
    let mut terminal = stack![
        container(Space::new())
            .width(Fill)
            .height(Fill)
            .style(move |_| {
                if focused {
                    style::bordered_panel(pal.terminal, pal.focus, 2.0, 8.0)
                } else {
                    style::panel(pal.terminal, 8.0)
                }
            }),
        pin(rows).position(Point::new(12.0, 12.0)),
        status,
    ]
    .width(Fill)
    .height(Fill)
    .clip(true);
    if let Some((row, col)) = state.terminal.cursor {
        terminal = terminal.push(pin(block(pal.accent, 9, 2, 0.0)).position(Point::new(
            12.0 + f32::from(col) * col_pitch,
            12.0 + line_height - 2.0 + f32::from(row) * line_height,
        )));
    }
    if factor > 1.0 {
        scrollable(terminal)
            .width(Fill)
            .height(Fill)
            .style(move |theme, status| style::scroll(pal, theme, status))
            .into()
    } else {
        terminal.into()
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "field builder keeps explicit label, focus, and palette parameters together"
)]
fn field<'a>(
    state: &State,
    pal: style::Palette,
    factor: f32,
    label: &'static str,
    id: &'static str,
    value: &'a str,
    focused: bool,
    edit: fn(String) -> Message,
) -> Element<'a, Message> {
    let mut input = text_input("", value)
        .id(id)
        .size(18.0 * factor)
        .line_height(Pixels(22.0 * factor))
        .padding([9, 12])
        .style(move |_, status| style::input(pal, focused, status));
    if !state.files_searching {
        input = input.on_input(edit).on_submit(Message::Browse);
    }
    row![
        text(label)
            .width(92.0 * factor.min(1.6))
            .size(16.0 * factor)
            .color(pal.muted),
        super::files_input::FilesInput(input)
    ]
    .spacing(12)
    .align_y(Vertical::Center)
    .into()
}

fn details(value: &str, files: bool, pal: style::Palette, factor: f32) -> Element<'_, Message> {
    let mut content = text(value).color(pal.text);
    content = if files {
        content
            .size(18.0 * factor)
            .font(MONO)
            .wrapping(Wrapping::WordOrGlyph)
    } else {
        content.size(20.0 * factor).wrapping(Wrapping::WordOrGlyph)
    };
    scrollable(container(content).width(Fill))
        .width(Fill)
        .height(Fill)
        .style(move |theme, status| style::scroll(pal, theme, status))
        .into()
}

fn block(
    color: Color,
    width: impl Into<iced_core::Length>,
    height: impl Into<iced_core::Length>,
    radius: f32,
) -> Element<'static, Message> {
    container(Space::new())
        .width(width)
        .height(height)
        .style(move |_| style::panel(color, radius))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        harness::{Frame, IcedHarness, UiHarness, fixture_env, probes},
        render::{Surface, rgb565},
    };
    use hatos_graphics::accessibility::ContrastTheme;
    use iced_core::{Size, Theme, mouse, renderer};
    use iced_runtime::{UserInterface, user_interface::Cache};

    const SIZE: Size = Size::new(1024.0, 768.0);
    const MINT: u16 = 0x7738;
    const BG: u16 = 0x10c4;
    const ROLES: [&str; 7] = [
        "launcher", "console", "monitor", "notes", "clock", "files", "about",
    ];

    fn color_565(color: Color) -> u16 {
        let [r, g, b, _] = color.into_rgba8();
        rgb565([r, g, b, 255])
    }

    fn frame(state: &State) -> Frame {
        let pal = style::palette(state.accessibility.theme);
        let mut surface = Surface::new();
        let mut ui = UserInterface::build(view(state), SIZE, Cache::default(), surface.renderer());
        ui.draw(
            surface.renderer(),
            &Theme::Dark,
            &renderer::Style::default(),
            mouse::Cursor::Unavailable,
        );
        let damaged = !surface.present(pal.bg).is_empty();
        Frame {
            pixels: surface.rgb565_pixels().to_vec(),
            damaged,
        }
    }

    #[test]
    fn every_mode_renders_mint_and_text() {
        for role in ROLES {
            let state = State::new(Mode::from_role(role));
            let pixels = frame(&state).pixels;
            assert!(
                pixels.iter().filter(|&&p| p == MINT).count() >= 100,
                "{role}"
            );
            assert!(pixels.iter().filter(|&&p| p != BG).count() >= 500, "{role}");
        }
    }

    #[test]
    fn selected_tile_has_mint_border() {
        let mut state = State::new(Mode::Launcher);
        state.selected = 3;
        let pixels = frame(&state).pixels;
        assert_eq!(pixels[(130 + 228 + 20) * 1024 + 518], MINT);
    }

    #[test]
    fn cursor_hidden_when_none() {
        let state = State::new(Mode::Console);
        let pixels = frame(&state).pixels;
        assert!(!pixels[56 * 1024..752 * 1024].contains(&MINT));
    }

    #[test]
    fn long_details_stay_inside_files_panel() {
        let mut state = State::new(Mode::Files);
        state.details = "Details".into();
        let before = frame(&state);
        state.details = "Details\n".repeat(400);
        let after = frame(&state);
        assert_eq!(before.pixels[690 * 1024..], after.pixels[690 * 1024..]);
    }

    #[test]
    fn idle_notes_editor_reports_no_damage() {
        let mut surface = Surface::new();
        let mut state = State::new(Mode::Notes);
        state.note = text_editor::Content::with_text("An idle note");
        let mut ui = UserInterface::build(view(&state), SIZE, Cache::default(), surface.renderer());
        ui.draw(
            surface.renderer(),
            &Theme::Dark,
            &renderer::Style::default(),
            mouse::Cursor::Unavailable,
        );
        assert_eq!(surface.present(style::BG), vec![hatos_graphics::Rect::FULL]);
        // Redrawing the same layout must keep the editor layer stable.
        ui.draw(
            surface.renderer(),
            &Theme::Dark,
            &renderer::Style::default(),
            mouse::Cursor::Unavailable,
        );
        assert_eq!(
            surface.present(style::BG),
            Vec::<hatos_graphics::Rect>::new()
        );
    }

    #[test]
    fn view_passes_layout_probes() {
        let dir = tempfile::tempdir().unwrap();
        for role in ROLES {
            let (env, _) = fixture_env(dir.path());
            let mut harness = IcedHarness::start(role, env);
            if role == "monitor" {
                harness.set_gauges([0.25, 0.5, 0.0, 1.0], [true, true, false, true]);
            }
            let snapshot = harness.snapshot();
            let mut state = State::new(Mode::from_role(role));
            state.app_title.clone_from(&snapshot.title);
            state.selected = snapshot.selected;
            state.launch_status.clone_from(&snapshot.launch_status);
            state.details.clone_from(&snapshot.details);
            state.note = text_editor::Content::with_text(&snapshot.note);
            state.big_value.clone_from(&snapshot.big_value);
            state.path.clone_from(&snapshot.files_path);
            state.query.clone_from(&snapshot.files_query);
            state.terminal.rows.clone_from(&snapshot.terminal_rows);
            state.terminal.status.clone_from(&snapshot.terminal_status);
            state.terminal.cursor = snapshot.cursor;
            state.readings = snapshot
                .readings
                .iter()
                .zip(&snapshot.reading_fractions)
                .map(|((title, value, available), fraction)| Gauge {
                    title: title.clone(),
                    value: value.clone(),
                    detail: String::new(),
                    fraction: *fraction,
                    available: *available,
                })
                .collect();
            let failures = probes::check(&frame(&state), &probes::probes(role, &snapshot));
            assert!(failures.is_empty(), "{role}: {failures:#?}");
        }
    }

    #[test]
    fn all_themes_and_200_percent_scale_render_cleanly_for_every_role() {
        for theme in ContrastTheme::ALL {
            let pal = style::palette(theme);
            let bg = color_565(pal.bg);
            let accent = color_565(pal.accent);
            for scale in [100, 150, 200] {
                for role in ROLES {
                    let mut state = State::new(Mode::from_role(role));
                    state.accessibility.theme = theme;
                    state.accessibility.text_scale_percent = scale;
                    if role == "launcher" {
                        state.a11y_panel_open = true;
                    } else if role == "monitor" {
                        state.readings = (0..4)
                            .map(|i| Gauge {
                                title: format!("Gauge {i}"),
                                value: "42%".into(),
                                detail: "Test".into(),
                                fraction: 0.42,
                                available: i != 2,
                            })
                            .collect();
                    } else if role == "clock" {
                        state.big_value = "12:34:56".into();
                    } else if role == "about" {
                        state.details = "HATOS\n\nVisual accessibility test\n".repeat(12);
                    }
                    let pixels = frame(&state).pixels;
                    assert_eq!(pixels.len(), 1024 * 768);
                    assert!(
                        pixels.iter().filter(|&&p| p == accent).count() >= 50,
                        "{theme:?} {scale}% {role}: missing accent pixels"
                    );
                    assert!(
                        pixels.iter().filter(|&&p| p != bg).count() >= 500,
                        "{theme:?} {scale}% {role}: empty frame"
                    );
                }
            }
        }
    }
}
