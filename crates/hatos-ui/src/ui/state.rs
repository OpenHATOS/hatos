use crate::render::Renderer;
use hatos_graphics::accessibility::{
    AccessibilitySettings, ContrastTheme, step_text_scale_down, step_text_scale_up,
};
use iced_widget::text_editor::{Action, Content};
use std::path::PathBuf;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Launcher,
    Console,
    Monitor,
    Notes,
    Clock,
    Files,
    About,
}
impl Mode {
    pub fn from_role(role: &str) -> Self {
        match role {
            "launcher" => Self::Launcher,
            "monitor" => Self::Monitor,
            "notes" => Self::Notes,
            "clock" => Self::Clock,
            "files" => Self::Files,
            "about" => Self::About,
            _ => Self::Console,
        }
    }
}
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon_path: Option<PathBuf>,
    pub pid: Option<String>,
}
pub struct Gauge {
    pub title: String,
    pub value: String,
    pub detail: String,
    pub fraction: f32,
    pub available: bool,
}
pub struct TerminalView {
    pub rows: Vec<String>,
    pub status: String,
    pub cursor: Option<(u16, u16)>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusControl {
    None,
    LauncherGrid,
    A11yToggle,
    A11yTheme,
    A11yScaleDown,
    A11yScaleUp,
    A11yMotion,
    HomeButton,
    FilesPath,
    FilesQuery,
    NotesEditor,
    ConsoleTerminal,
}

pub struct State {
    pub mode: Mode,
    pub app_title: String,
    pub session_pid: String,
    pub entries: Vec<AppEntry>,
    pub(crate) rack_apps: Vec<hatos_rack::WaylandApp>,
    pub readings: Vec<Gauge>,
    pub terminal: TerminalView,
    pub note: Content<Renderer>,
    pub details: String,
    pub files_searching: bool,
    pub big_value: String,
    pub running_snapshot: String,
    pub launch_status: String,
    pub selected: usize,
    pub path: String,
    pub query: String,
    pub accessibility: AccessibilitySettings,
    pub a11y_panel_open: bool,
    pub focus_target: FocusControl,
}
impl State {
    pub fn new(mode: Mode) -> Self {
        if cfg!(test) {
            Self::with_data_dirs(mode, &[])
        } else {
            let dirs = hatos_apps::desktop::xdg_data_dirs_from_env();
            Self::with_data_dirs(mode, &dirs)
        }
    }

    pub fn with_data_dirs(mode: Mode, data_dirs: &[PathBuf]) -> Self {
        let role = match mode {
            Mode::Launcher => "launcher",
            Mode::Console => "console",
            Mode::Monitor => "monitor",
            Mode::Notes => "notes",
            Mode::Clock => "clock",
            Mode::Files => "files",
            Mode::About => "about",
        };
        let focus_target = match mode {
            Mode::Launcher => FocusControl::LauncherGrid,
            Mode::Notes => FocusControl::NotesEditor,
            Mode::Files => FocusControl::FilesPath,
            Mode::Console | Mode::Monitor | Mode::Clock | Mode::About => FocusControl::None,
        };
        let discovered = if data_dirs.is_empty() {
            Vec::new()
        } else {
            hatos_apps::desktop::discover_applications(data_dirs, "HATOS")
        };
        let desktop_entries = if discovered.is_empty() {
            hatos_apps::desktop::builtin_desktop_entries()
        } else {
            discovered
        };
        Self {
            mode,
            app_title: hatos_apps::find(role)
                .map_or("Applications", |app| app.name)
                .into(),
            session_pid: String::new(),
            rack_apps: Vec::new(),
            entries: desktop_entries
                .into_iter()
                .map(|app| {
                    let icon_path = app.icon.as_deref().and_then(|icon_name| {
                        hatos_apps::desktop::resolve_icon(icon_name, data_dirs, "hicolor")
                    });
                    AppEntry {
                        id: app.id,
                        name: app.name,
                        description: app.comment,
                        icon_path,
                        pid: None,
                    }
                })
                .collect(),
            readings: Vec::new(),
            terminal: TerminalView {
                rows: Vec::new(),
                status: String::new(),
                cursor: None,
            },
            note: Content::new(),
            details: String::new(),
            files_searching: false,
            big_value: String::new(),
            running_snapshot: String::new(),
            launch_status: "Choose an app. Scroll down for more.".into(),
            selected: 0,
            path: "/".into(),
            query: String::new(),
            accessibility: AccessibilitySettings::default(),
            a11y_panel_open: false,
            focus_target,
        }
    }
}
#[derive(Clone)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}
#[derive(Clone)]
pub enum Message {
    Launch(String),
    Select(usize),
    Navigate(Direction),
    Activate,
    Home,
    NoteAction(Action),
    PathEdited(String),
    QueryEdited(String),
    Browse,
    ToggleA11yPanel,
    CycleTheme,
    SetTheme(ContrastTheme),
    ScaleUp,
    ScaleDown,
    ToggleReducedMotion,
    FocusNext,
    FocusPrev,
    ActivateFocused,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    Launch(String),
    Home,
    NoteEdited(usize),
    Browse { path: String, query: String },
    ScrollToRow(usize),
    SaveAccessibility(AccessibilitySettings),
    FocusWidget(Option<&'static str>),
}
pub fn update(state: &mut State, message: Message) -> Effect {
    match message {
        Message::Launch(id) => {
            if let Some(index) = state.entries.iter().position(|entry| entry.id == id) {
                state.selected = index;
            }
            Effect::Launch(id)
        }
        Message::Select(index) => {
            if index < state.entries.len() {
                state.selected = index;
            }
            Effect::None
        }
        Message::Navigate(direction) => {
            if state.mode != Mode::Launcher || state.entries.is_empty() {
                return Effect::None;
            }
            let last = state.entries.len() - 1;
            state.selected = match direction {
                Direction::Up => state.selected.saturating_sub(2),
                Direction::Down => state.selected.saturating_add(2),
                Direction::Left => state.selected.saturating_sub(1),
                Direction::Right => state.selected.saturating_add(1),
            }
            .min(last);
            Effect::ScrollToRow(state.selected / 2)
        }
        Message::Activate => state
            .entries
            .get(state.selected)
            .map_or(Effect::None, |entry| Effect::Launch(entry.id.clone())),
        Message::Home => Effect::Home,
        Message::NoteAction(action) => {
            let edited = action.is_edit();
            state.note.perform(action);
            if edited {
                Effect::NoteEdited(state.note.text().len())
            } else {
                Effect::None
            }
        }
        Message::PathEdited(path) => {
            if !state.files_searching {
                state.path = path;
            }
            Effect::None
        }
        Message::QueryEdited(query) => {
            if !state.files_searching {
                state.query = query;
            }
            Effect::None
        }
        Message::Browse => {
            if state.files_searching {
                Effect::None
            } else {
                Effect::Browse {
                    path: state.path.clone(),
                    query: state.query.clone(),
                }
            }
        }
        Message::ToggleA11yPanel
        | Message::CycleTheme
        | Message::SetTheme(_)
        | Message::ScaleUp
        | Message::ScaleDown
        | Message::ToggleReducedMotion
        | Message::FocusNext
        | Message::FocusPrev
        | Message::ActivateFocused => update_accessibility(state, &message),
    }
}

fn update_accessibility(state: &mut State, message: &Message) -> Effect {
    match message {
        Message::ToggleA11yPanel => {
            if state.mode != Mode::Launcher {
                return Effect::None;
            }
            state.a11y_panel_open = !state.a11y_panel_open;
            if !state.a11y_panel_open
                && matches!(
                    state.focus_target,
                    FocusControl::A11yTheme
                        | FocusControl::A11yScaleDown
                        | FocusControl::A11yScaleUp
                        | FocusControl::A11yMotion
                )
            {
                state.focus_target = FocusControl::A11yToggle;
            }
            Effect::None
        }
        Message::CycleTheme => {
            state.accessibility.theme = state.accessibility.theme.next();
            Effect::SaveAccessibility(state.accessibility)
        }
        Message::SetTheme(theme) => {
            state.accessibility.theme = *theme;
            Effect::SaveAccessibility(state.accessibility)
        }
        Message::ScaleUp => {
            state.accessibility.text_scale_percent =
                step_text_scale_up(state.accessibility.text_scale_percent);
            Effect::SaveAccessibility(state.accessibility)
        }
        Message::ScaleDown => {
            state.accessibility.text_scale_percent =
                step_text_scale_down(state.accessibility.text_scale_percent);
            Effect::SaveAccessibility(state.accessibility)
        }
        Message::ToggleReducedMotion => {
            state.accessibility.reduced_motion = !state.accessibility.reduced_motion;
            Effect::SaveAccessibility(state.accessibility)
        }
        Message::FocusNext => step_focus(state, true),
        Message::FocusPrev => step_focus(state, false),
        Message::ActivateFocused => activate_focused(state),
        _ => Effect::None,
    }
}

fn focus_ring_order(state: &State) -> &'static [FocusControl] {
    match state.mode {
        Mode::Launcher if state.a11y_panel_open => &[
            FocusControl::LauncherGrid,
            FocusControl::A11yToggle,
            FocusControl::A11yTheme,
            FocusControl::A11yScaleDown,
            FocusControl::A11yScaleUp,
            FocusControl::A11yMotion,
        ],
        Mode::Launcher => &[FocusControl::LauncherGrid, FocusControl::A11yToggle],
        Mode::Files => &[
            FocusControl::FilesPath,
            FocusControl::FilesQuery,
            FocusControl::HomeButton,
        ],
        Mode::Notes => &[FocusControl::NotesEditor, FocusControl::HomeButton],
        Mode::Console => &[FocusControl::ConsoleTerminal, FocusControl::HomeButton],
        Mode::Monitor | Mode::Clock | Mode::About => &[FocusControl::HomeButton],
    }
}

fn step_focus(state: &mut State, forward: bool) -> Effect {
    let order = focus_ring_order(state);
    let idx = order
        .iter()
        .position(|&c| c == state.focus_target)
        .unwrap_or(0);
    let next_idx = if forward {
        (idx + 1) % order.len()
    } else if idx == 0 {
        order.len() - 1
    } else {
        idx - 1
    };
    state.focus_target = order[next_idx];
    let widget_id = match state.focus_target {
        FocusControl::FilesPath => Some(super::view::FILES_PATH),
        FocusControl::FilesQuery => Some(super::view::FILES_QUERY),
        FocusControl::NotesEditor => Some(super::view::NOTES_EDITOR),
        _ => None,
    };
    Effect::FocusWidget(widget_id)
}

fn activate_focused(state: &mut State) -> Effect {
    match state.focus_target {
        FocusControl::LauncherGrid => state
            .entries
            .get(state.selected)
            .map_or(Effect::None, |entry| Effect::Launch(entry.id.clone())),
        FocusControl::A11yToggle => update(state, Message::ToggleA11yPanel),
        FocusControl::A11yTheme => update(state, Message::CycleTheme),
        FocusControl::A11yScaleDown => update(state, Message::ScaleDown),
        FocusControl::A11yScaleUp => update(state, Message::ScaleUp),
        FocusControl::A11yMotion => update(state, Message::ToggleReducedMotion),
        FocusControl::HomeButton => Effect::Home,
        FocusControl::None
        | FocusControl::FilesPath
        | FocusControl::FilesQuery
        | FocusControl::NotesEditor
        | FocusControl::ConsoleTerminal => Effect::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_core::text::editor::Edit;
    use std::sync::Arc;
    #[test]
    fn navigate_moves_two_per_row_and_clamps() {
        let mut state = State::new(Mode::Launcher);
        for (direction, selected) in [
            (Direction::Down, 2),
            (Direction::Down, 4),
            (Direction::Down, 5),
            (Direction::Up, 3),
            (Direction::Left, 2),
            (Direction::Right, 3),
            (Direction::Right, 4),
            (Direction::Right, 5),
            (Direction::Right, 5),
        ] {
            assert_eq!(
                update(&mut state, Message::Navigate(direction)),
                Effect::ScrollToRow(selected / 2)
            );
            assert_eq!(state.selected, selected);
        }
    }
    #[test]
    fn activate_launches_selected_entry() {
        let mut state = State::new(Mode::Launcher);
        state.selected = 3;
        let id = state.entries[3].id.clone();
        assert_eq!(update(&mut state, Message::Activate), Effect::Launch(id));
    }
    #[test]
    fn launch_selects_clicked_tile() {
        let mut state = State::new(Mode::Launcher);
        assert_eq!(
            update(&mut state, Message::Launch("files".into())),
            Effect::Launch("files".into())
        );
        assert_eq!(state.entries[state.selected].id, "files");
    }
    #[test]
    fn note_edit_reports_byte_length() {
        let mut state = State::new(Mode::Notes);
        assert_eq!(
            update(
                &mut state,
                Message::NoteAction(Action::Edit(Edit::Paste(Arc::new("héllo".into()))))
            ),
            Effect::NoteEdited(6)
        );
        assert_eq!(state.note.text(), "héllo");
    }
    #[test]
    fn browse_while_searching_is_ignored() {
        let mut state = State::new(Mode::Files);
        state.files_searching = true;
        state.path = "/etc".into();
        state.query = " abc ".into();
        state.details = "pending".into();
        assert_eq!(update(&mut state, Message::Browse), Effect::None);
        assert!(state.files_searching);
        assert_eq!(state.path, "/etc");
        assert_eq!(state.query, " abc ");
        assert_eq!(state.details, "pending");
    }
    #[test]
    fn browse_passes_untrimmed_inputs() {
        let mut state = State::new(Mode::Files);
        state.path = "/etc".into();
        state.query = " ab ".into();
        assert_eq!(
            update(&mut state, Message::Browse),
            Effect::Browse {
                path: "/etc".into(),
                query: " ab ".into()
            }
        );
    }
    #[test]
    fn from_role_maps_known_ids_and_defaults_to_console() {
        for (role, mode) in [
            ("launcher", Mode::Launcher),
            ("console", Mode::Console),
            ("monitor", Mode::Monitor),
            ("notes", Mode::Notes),
            ("clock", Mode::Clock),
            ("files", Mode::Files),
            ("about", Mode::About),
            ("other", Mode::Console),
        ] {
            assert_eq!(Mode::from_role(role), mode);
        }
    }
    #[test]
    fn navigation_and_activation_handle_empty_entries_and_other_modes() {
        let mut state = State::new(Mode::Files);
        assert_eq!(
            update(&mut state, Message::Navigate(Direction::Down)),
            Effect::None
        );
        assert_eq!(state.selected, 0);
        state.mode = Mode::Launcher;
        state.entries.clear();
        assert_eq!(
            update(&mut state, Message::Navigate(Direction::Down)),
            Effect::None
        );
        assert_eq!(update(&mut state, Message::Activate), Effect::None);
    }
    #[test]
    fn selection_edits_and_home_return_expected_effects() {
        let mut state = State::new(Mode::Launcher);
        assert_eq!(update(&mut state, Message::Select(2)), Effect::None);
        assert_eq!(state.selected, 2);
        assert_eq!(
            update(&mut state, Message::Select(usize::MAX)),
            Effect::None
        );
        assert_eq!(state.selected, 2);
        assert_eq!(
            update(&mut state, Message::PathEdited("/tmp".into())),
            Effect::None
        );
        assert_eq!(
            update(&mut state, Message::QueryEdited("x".into())),
            Effect::None
        );
        assert_eq!((&*state.path, &*state.query), ("/tmp", "x"));
        assert_eq!(update(&mut state, Message::Home), Effect::Home);
    }
    #[test]
    fn cursor_motion_does_not_report_note_edit() {
        let mut state = State::new(Mode::Notes);
        assert_eq!(
            update(
                &mut state,
                Message::NoteAction(Action::Move(iced_core::text::editor::Motion::Left))
            ),
            Effect::None
        );
    }
    #[test]
    fn navigation_clamps_to_actual_catalog_size() {
        let mut state = State::new(Mode::Launcher);
        state.entries.truncate(2);
        assert_eq!(
            update(&mut state, Message::Navigate(Direction::Down)),
            Effect::ScrollToRow(0)
        );
        assert_eq!(state.selected, 1);
    }
}
