use super::{AppEntry, Gauge, Message, Mode, State, icons, style};
use crate::render::{Element, MONO};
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

pub fn view(state: &State) -> Element<'_, Message> {
    let console = state.mode == Mode::Console;
    let mut body = column![header(state)]
        .width(Fill)
        .height(Fill)
        .padding(if console { 16 } else { 32 })
        .spacing(if console { 8 } else { 16 });
    if state.mode == Mode::Launcher {
        return body
            .push(
                text(&state.launch_status)
                    .size(16)
                    .line_height(Pixels(18.0))
                    .color(style::MUTED),
            )
            .push(launcher(state))
            .push(
                text("Scroll to explore / arrows + Enter to launch")
                    .size(14)
                    .line_height(Pixels(16.0))
                    .color(style::MUTED),
            )
            .into();
    }
    if console {
        return body.push(terminal(state)).into();
    }
    if state.mode == Mode::Monitor {
        body = body.push(Row::with_children(state.readings.iter().map(gauge)).spacing(12));
    }
    body = body.push(block(style::BORDER, Fill, 1, 0.0));
    body = match state.mode {
        Mode::Notes => body
            .push(
                text("Scratchpad / kept while this app is running")
                    .size(16)
                    .line_height(Pixels(18.0))
                    .color(style::MUTED),
            )
            .push(
                text_editor(&state.note)
                    .id(NOTES_EDITOR)
                    .height(Fill)
                    .padding(20)
                    .size(22)
                    .wrapping(Wrapping::WordOrGlyph)
                    .on_action(Message::NoteAction)
                    .style(style::editor),
            ),
        Mode::Clock => body
            .push(text("Guest uptime").size(20).color(style::MUTED))
            .push(
                text(&state.big_value)
                    .size(94)
                    .color(style::LIGHT)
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
                        "Directory",
                        FILES_PATH,
                        &state.path,
                        Message::PathEdited
                    ),
                    field(
                        state,
                        "Search",
                        FILES_QUERY,
                        &state.query,
                        Message::QueryEdited
                    ),
                ]
                .spacing(8),
            )
            .push(details(&state.details, true)),
        _ => body.push(details(&state.details, false)),
    };
    body.push(
        text("Super / Windows key returns to Applications")
            .size(14)
            .line_height(Pixels(16.0))
            .color(style::MUTED),
    )
    .push(
        text(format!("App process / PID {}", state.session_pid))
            .size(12)
            .line_height(Pixels(14.0))
            .color(style::MUTED),
    )
    .into()
}

fn header(state: &State) -> Element<'_, Message> {
    let console = state.mode == Mode::Console;
    let title = if state.mode == Mode::Launcher {
        "Applications"
    } else {
        &state.app_title
    };
    let mut header = row![
        text(title)
            .size(if console { 18 } else { 29 })
            .color(style::MINT),
        Space::new().width(Fill)
    ]
    .height(if console { 32 } else { 48 })
    .align_y(Vertical::Center);
    if state.mode != Mode::Launcher {
        header = header.push(
            button(
                text("< Apps")
                    .width(Fill)
                    .height(Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
            )
            .width(if console { 80 } else { 116 })
            .height(if console { 32 } else { 40 })
            .padding(0)
            .on_press(Message::Home)
            .style(style::home),
        );
    }
    header.into()
}

fn launcher(state: &State) -> Element<'_, Message> {
    let rows = state
        .entries
        .chunks(2)
        .enumerate()
        .map(|(row_index, entries)| {
            let tiles = entries
                .iter()
                .enumerate()
                .map(|(col, entry)| tile(entry, state.selected == row_index * 2 + col));
            column![
                Row::with_children(tiles).spacing(12),
                Space::new().height(ROW_HEIGHT - 214.0)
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
        .style(style::scroll);
    scroll.into()
}

fn tile(entry: &AppEntry, selected: bool) -> Element<'_, Message> {
    let (label, color) = entry.pid.as_ref().map_or_else(
        || ("Launch app".into(), style::MUTED),
        |pid| (format!("Running / PID {pid}"), style::MINT),
    );
    button(
        column![
            svg(icons::icon_for(&entry.id, entry.icon_path.as_deref()))
                .width(52)
                .height(52),
            text(&entry.name).size(22).color(style::LIGHT),
            text(&entry.description).size(14).color(style::MUTED),
            text(label).size(12).color(color),
        ]
        .spacing(8),
    )
    .width(467)
    .height(214)
    .padding(20)
    .on_press(Message::Launch(entry.id.clone()))
    .style(move |_, status| style::tile(status, selected))
    .into()
}

fn gauge(reading: &Gauge) -> Element<'_, Message> {
    let fraction = if reading.available {
        reading.fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar = stack![
        block(style::BORDER, Fill, 7, 3.0),
        block(style::MINT, 203.0 * fraction, 7, 3.0),
    ]
    .width(Fill)
    .height(7);
    container(
        column![
            text(&reading.title)
                .size(15)
                .line_height(Pixels(22.0))
                .color(style::MUTED),
            text(&reading.value)
                .size(26)
                .line_height(Pixels(45.0))
                .color(if reading.available {
                    style::LIGHT
                } else {
                    style::MUTED
                }),
            bar,
            text(&reading.detail).size(11).color(style::MUTED),
        ]
        .spacing(10),
    )
    .padding(14)
    .width(231)
    .height(152)
    .clip(true)
    .style(|_| style::panel(style::PANEL, 8.0))
    .into()
}

fn terminal(state: &State) -> Element<'_, Message> {
    let rows = Column::with_children(state.terminal.rows.iter().map(|line| {
        text(line)
            .font(MONO)
            .size(16.667)
            .line_height(LineHeight::Absolute(Pixels(18.0)))
            .wrapping(Wrapping::None)
            .height(18)
            .color(style::LIGHT)
            .into()
    }));
    let status = container(text(&state.terminal.status).size(14).color(style::MINT))
        .padding(iced_core::padding::left(12).bottom(7))
        .height(Fill)
        .align_y(Vertical::Bottom);
    let mut terminal = stack![
        block(style::TERMINAL, Fill, Fill, 8.0),
        pin(rows).position(Point::new(12.0, 12.0)),
        status,
    ]
    .width(Fill)
    .height(Fill)
    .clip(true);
    if let Some((row, col)) = state.terminal.cursor {
        terminal = terminal.push(pin(block(style::MINT, 9, 2, 0.0)).position(Point::new(
            12.0 + f32::from(col) * 10.0,
            28.0 + f32::from(row) * 18.0,
        )));
    }
    terminal.into()
}

fn field<'a>(
    state: &State,
    label: &'static str,
    id: &'static str,
    value: &'a str,
    edit: fn(String) -> Message,
) -> Element<'a, Message> {
    let mut input = text_input("", value)
        .id(id)
        .size(18)
        .line_height(Pixels(22.0))
        .padding([9, 12])
        .style(style::input);
    if !state.files_searching {
        input = input.on_input(edit).on_submit(Message::Browse);
    }
    row![
        text(label).width(92).size(16).color(style::MUTED),
        super::files_input::FilesInput(input)
    ]
    .spacing(12)
    .align_y(Vertical::Center)
    .into()
}

fn details(value: &str, files: bool) -> Element<'_, Message> {
    let mut content = text(value).color(style::LIGHT);
    content = if files {
        content.size(18).font(MONO).wrapping(Wrapping::None)
    } else {
        content.size(20).wrapping(Wrapping::WordOrGlyph)
    };
    container(content)
        .width(Fill)
        .height(Fill)
        .clip(true)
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
        render::Surface,
    };
    use iced_core::{Size, Theme, mouse, renderer};
    use iced_runtime::{UserInterface, user_interface::Cache};

    const SIZE: Size = Size::new(1024.0, 768.0);
    const MINT: u16 = 0x7738;
    const BG: u16 = 0x10c4;
    const ROLES: [&str; 7] = [
        "launcher", "console", "monitor", "notes", "clock", "files", "about",
    ];

    fn frame(state: &State) -> Frame {
        let mut surface = Surface::new();
        let mut ui = UserInterface::build(view(state), SIZE, Cache::default(), surface.renderer());
        ui.draw(
            surface.renderer(),
            &Theme::Dark,
            &renderer::Style::default(),
            mouse::Cursor::Unavailable,
        );
        let damaged = !surface.present(style::BG).is_empty();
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
}
