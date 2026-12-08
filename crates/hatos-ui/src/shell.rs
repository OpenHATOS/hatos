//! Shared Iced input, model, effects and software rendering loop.
use crate::{
    a11y::A11yBridge,
    apps,
    display::Modifiers,
    env::Env,
    files, input,
    render::Surface,
    terminal,
    ui::{self, Effect, FocusControl, Gauge, Message, Mode, State, view},
};
use iced_core::{
    Event, Size, Theme, clipboard, event, keyboard, mouse, renderer, widget::operation, window,
};
use iced_runtime::{UserInterface, user_interface::Cache};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

const VIEWPORT: Size = Size::new(1024.0, 768.0);
const TICK: Duration = Duration::from_secs(1);
const SEARCH_POLL: Duration = Duration::from_millis(16);

#[derive(Default)]
struct Clipboard {
    standard: Option<String>,
    primary: Option<String>,
}

impl clipboard::Clipboard for Clipboard {
    fn read(&self, kind: clipboard::Kind) -> Option<String> {
        match kind {
            clipboard::Kind::Standard => self.standard.clone(),
            clipboard::Kind::Primary => self.primary.clone(),
        }
    }

    fn write(&mut self, kind: clipboard::Kind, contents: String) {
        match kind {
            clipboard::Kind::Standard => self.standard = Some(contents),
            clipboard::Kind::Primary => self.primary = Some(contents),
        }
    }
}

pub struct Shell {
    pub(crate) state: State,
    surface: Surface,
    cache: Cache,
    clipboard: Clipboard,
    cursor: mouse::Cursor,
    pending: Vec<Event>,
    terminal: Option<terminal::Console>,
    sampler: hatos_telemetry::Sampler,
    next_tick: Option<Instant>,
    redraw_at: Option<Instant>,
    search: Option<mpsc::Receiver<String>>,
    update_count: u32,
    activation: u64,
    env: Env,
    last_focus_rect: Option<hatos_graphics::Rect>,
    dirty: bool,
    first: bool,
    a11y: Option<A11yBridge>,
}

impl Shell {
    pub fn new(role: &str) -> Self {
        Self::with_env(role, Env::guest())
    }

    pub fn with_env(role: &str, env: Env) -> Self {
        let mut state = State::new(Mode::from_role(role));
        state.accessibility = env.load_accessibility();
        apps::install(&mut state, &env);
        apps::update(&mut state, &env);
        let mut sampler = hatos_telemetry::Sampler::default();
        if state.mode == Mode::Monitor {
            state.readings = gauges(sampler.sample());
        }
        if state.mode == Mode::Files {
            files::install(&mut state, &env);
        }
        let terminal = (state.mode == Mode::Console)
            .then(|| terminal::Console::new(&mut state.terminal, &env));
        let focus_rect = view::focus_rect(&state);
        env.write_focus(focus_rect);
        let a11y = if cfg!(test) {
            None
        } else {
            A11yBridge::from_env(role)
        };
        Self {
            state,
            surface: Surface::new(),
            cache: Cache::default(),
            clipboard: Clipboard::default(),
            cursor: mouse::Cursor::Unavailable,
            pending: Vec::new(),
            terminal,
            sampler,
            next_tick: None,
            redraw_at: None,
            search: None,
            update_count: 0,
            activation: 0,
            env,
            last_focus_rect: Some(focus_rect),
            dirty: true,
            first: true,
            a11y,
        }
    }

    pub fn push(&mut self, event: Event) {
        self.pending.push(event);
    }

    pub fn evdev_key(&mut self, code: u16, down: bool, modifiers: &mut Modifiers) {
        if modifiers.update(code, down) {
            self.push(Event::Keyboard(keyboard::Event::ModifiersChanged(
                input::modifiers(modifiers),
            )));
        } else if down && code == 60 && self.state.mode == Mode::Launcher {
            let _ = self.apply(vec![Message::ToggleA11yPanel]);
            self.dirty = true;
        } else if let Some(terminal) = &mut self.terminal {
            if self.state.focus_target == FocusControl::HomeButton
                || (down && code == 15 && modifiers.shift)
            {
                if let Some(event) = input::keyboard_event(code, down, modifiers) {
                    self.push(event);
                }
            } else if down {
                self.dirty |= terminal.key(
                    &mut self.state.terminal,
                    code,
                    modifiers.shift,
                    modifiers.control,
                );
            }
        } else if let Some(event) = input::keyboard_event(code, down, modifiers) {
            self.push(event);
        }
    }

    pub fn poll(&mut self, now: Instant, active: bool, activation: u64) {
        if let Some(terminal) = &mut self.terminal {
            self.dirty |= terminal.update(&mut self.state.terminal);
        }
        self.dirty |= files::poll(&mut self.state, &mut self.search);
        if active && self.redraw_at.is_some_and(|deadline| now >= deadline) {
            self.dirty = true;
            self.redraw_at = None;
        }
        if active && activation != self.activation {
            self.sync_accessibility();
        }
        let deadline = self.next_tick.get_or_insert(now + TICK);
        if active && now >= *deadline {
            *deadline = now + TICK;
            self.sync_accessibility();
            if matches!(
                self.state.mode,
                Mode::Launcher | Mode::Clock | Mode::Monitor
            ) {
                self.dirty |= apps::update(&mut self.state, &self.env);
                if self.state.mode == Mode::Monitor {
                    self.sample(activation);
                }
            }
        }
        if let Some(bridge) = self.a11y.as_mut() {
            let msgs = bridge.sync(&self.state);
            if !msgs.is_empty() {
                self.apply(msgs);
            }
        }
    }

    fn sync_accessibility(&mut self) {
        let latest = self.env.load_accessibility();
        if latest != self.state.accessibility {
            self.state.accessibility = latest;
            self.dirty = true;
        }
    }

    fn sample(&mut self, activation: u64) {
        if activation != self.activation {
            self.sampler = hatos_telemetry::Sampler::default();
            self.activation = activation;
        }
        let readings = self.sampler.sample();
        self.update_count = self.update_count.saturating_add(1);
        if matches!(self.update_count, 2 | 3) {
            let report = readings
                .iter()
                .map(|r| format!("{}={} ({})", r.title, r.value, r.available))
                .collect::<Vec<_>>()
                .join("; ");
            self.env
                .serial_line(&format!("TELEMETRY UPDATE {}: {report}", self.update_count));
        }
        self.state.readings = gauges(readings);
        self.dirty = true;
    }

    pub fn frame(&mut self) -> Vec<hatos_graphics::Rect> {
        if !self.dirty && self.pending.is_empty() {
            return Vec::new();
        }
        self.dirty = false;
        let mode = self.state.mode;
        let mut ui = build_ui(&self.state, &mut self.surface, &mut self.cache);
        let focus = match (std::mem::take(&mut self.first), mode) {
            (true, Mode::Files) => Some(view::FILES_PATH),
            (true, Mode::Notes) => Some(view::NOTES_EDITOR),
            _ => None,
        };
        if let Some(id) = focus {
            ui.operate(
                self.surface.renderer(),
                &mut operation::focusable::focus(id.into()),
            );
        }

        let mut messages = Vec::new();
        for event in std::mem::take(&mut self.pending) {
            self.cursor = match event {
                Event::Mouse(mouse::Event::CursorMoved { position }) => {
                    mouse::Cursor::Available(position)
                }
                Event::Mouse(mouse::Event::CursorLeft) => mouse::Cursor::Unavailable,
                _ => self.cursor,
            };
            let (_, statuses) = ui.update(
                std::slice::from_ref(&event),
                self.cursor,
                self.surface.renderer(),
                &mut self.clipboard,
                &mut messages,
            );
            if statuses == [event::Status::Ignored]
                && let Some(message) = input::keyboard_message_for_state(&self.state, &event)
            {
                messages.push(message);
            }
            // The editor reads selection and text from the model on the next event,
            // and focus changes must apply before subsequent keystrokes in the same batch.
            let apply_now = !messages.is_empty()
                && (mode == Mode::Notes
                    || messages
                        .iter()
                        .any(|m| matches!(m, Message::FocusNext | Message::FocusPrev)));
            if apply_now {
                self.cache = ui.into_cache();
                let outcome = self.apply(std::mem::take(&mut messages));
                ui = build_ui(&self.state, &mut self.surface, &mut self.cache);
                apply_focus(&mut ui, self.surface.renderer(), outcome.focus_widget);
            }
        }

        if !messages.is_empty() {
            self.cache = ui.into_cache();
            let outcome = self.apply(messages);
            ui = build_ui(&self.state, &mut self.surface, &mut self.cache);
            apply_outcome(&mut ui, self.surface.renderer(), outcome, &self.state);
        }
        let (status, _) = ui.update(
            &[Event::Window(
                window::Event::RedrawRequested(Instant::now()),
            )],
            self.cursor,
            self.surface.renderer(),
            &mut self.clipboard,
            &mut Vec::new(),
        );
        self.redraw_at = if self.state.accessibility.reduced_motion {
            None
        } else {
            match status {
                iced_runtime::user_interface::State::Updated {
                    redraw_request: window::RedrawRequest::At(deadline),
                    ..
                } => Some(deadline),
                _ => None,
            }
        };
        ui.draw(
            self.surface.renderer(),
            &Theme::Dark,
            &renderer::Style::default(),
            self.cursor,
        );
        self.cache = ui.into_cache();
        let rect = view::focus_rect(&self.state);
        if self.last_focus_rect != Some(rect) {
            self.last_focus_rect = Some(rect);
            self.env.write_focus(rect);
        }
        self.surface
            .present(ui::style::palette(self.state.accessibility.theme).bg)
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "the launcher has a fixed, small catalog"
    )]
    fn apply(&mut self, messages: Vec<Message>) -> ApplyOutcome {
        let mut outcome = ApplyOutcome::default();
        for message in messages {
            match ui::update(&mut self.state, message) {
                Effect::None => {}
                Effect::Launch(id) => {
                    self.state.launch_status = apps::request_to(&self.env.launch_socket(), &id)
                        .map_or_else(|error| error.to_string(), |()| format!("Opening {id}..."));
                }
                Effect::Home => {
                    if let Err(error) = apps::request_to(&self.env.launch_socket(), "launcher") {
                        eprintln!("launcher: {error}");
                    }
                }
                Effect::NoteEdited(bytes) => {
                    self.env.serial_line(&format!("NOTES EDIT: {bytes} bytes"));
                }
                Effect::Browse { path, query } => {
                    self.search = files::start_search(&mut self.state, &self.env, &path, &query);
                }
                Effect::ScrollToRow(row) => outcome.scroll_row = Some(row as f32),
                Effect::SaveAccessibility(settings) => {
                    if let Err(error) = self.env.save_accessibility(settings) {
                        eprintln!("accessibility: {error}");
                    }
                }
                Effect::FocusWidget(id) => {
                    outcome.focus_widget = match id {
                        Some(name) => FocusChange::Widget(name),
                        None => FocusChange::Clear,
                    };
                }
            }
        }
        outcome
    }

    pub fn pixels(&self) -> &[u16] {
        self.surface.rgb565_pixels()
    }

    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.next_tick
            .map(|tick| tick.saturating_duration_since(now))
            .into_iter()
            .chain(
                self.redraw_at
                    .map(|deadline| deadline.saturating_duration_since(now)),
            )
            .chain(self.search.as_ref().map(|_| SEARCH_POLL))
            .min()
    }

    pub fn wait_for_input(
        &self,
        wayland: std::os::fd::BorrowedFd<'_>,
        timeout: Duration,
    ) -> std::io::Result<()> {
        if let Some(terminal) = &self.terminal {
            terminal.wait_for_input(wayland, timeout)
        } else {
            hatos_graphics::wait_for_input(&[wayland], timeout)
        }
    }

    #[cfg(test)]
    pub fn type_terminal(&mut self, text: &str) -> bool {
        if let Some(terminal) = &mut self.terminal {
            terminal.type_text(text);
            return true;
        }
        false
    }

    #[cfg(test)]
    pub fn wait_for_progress(&self, timeout: Duration) {
        if let Some(terminal) = &self.terminal {
            terminal.wait_for_output(timeout);
        } else {
            std::thread::yield_now();
        }
    }

    #[cfg(test)]
    pub fn set_gauges(&mut self, readings: [hatos_telemetry::Reading; 4]) {
        self.state.readings = gauges(readings);
        self.dirty = true;
    }
}

#[derive(Default, Clone, Copy)]
enum FocusChange {
    #[default]
    Unchanged,
    Clear,
    Widget(&'static str),
}

#[derive(Default, Clone, Copy)]
struct ApplyOutcome {
    scroll_row: Option<f32>,
    focus_widget: FocusChange,
}

fn apply_outcome(
    ui: &mut UserInterface<'_, Message, Theme, crate::render::Renderer>,
    renderer: &crate::render::Renderer,
    outcome: ApplyOutcome,
    state: &State,
) {
    apply_focus(ui, renderer, outcome.focus_widget);
    if let Some(row) = outcome.scroll_row {
        let y = row * view::row_height(state.accessibility.text_scale_percent);
        ui.operate(
            renderer,
            &mut operation::scrollable::scroll_to(
                view::LAUNCHER_SCROLL.into(),
                operation::scrollable::AbsoluteOffset {
                    x: None,
                    y: Some(y),
                },
            ),
        );
    }
}

fn apply_focus(
    ui: &mut UserInterface<'_, Message, Theme, crate::render::Renderer>,
    renderer: &crate::render::Renderer,
    change: FocusChange,
) {
    let id = match change {
        FocusChange::Unchanged => return,
        FocusChange::Clear => "__none__",
        FocusChange::Widget(name) => name,
    };
    ui.operate(renderer, &mut operation::focusable::focus(id.into()));
}

fn build_ui<'a>(
    state: &'a State,
    surface: &mut Surface,
    cache: &mut Cache,
) -> UserInterface<'a, Message, Theme, crate::render::Renderer> {
    UserInterface::build(
        view::view(state),
        VIEWPORT,
        std::mem::take(cache),
        surface.renderer(),
    )
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "gauge fractions are within 0..=1"
)]
fn gauges(readings: [hatos_telemetry::Reading; 4]) -> Vec<Gauge> {
    readings
        .into_iter()
        .map(|reading| Gauge {
            title: reading.title,
            value: reading.value,
            detail: reading.detail,
            fraction: reading.fraction as f32,
            available: reading.available,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{fixture_env, unix_listener};

    #[test]
    fn launcher_enter_requests_selected_app() {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let socket = unix_listener(dir.path());
        let mut shell = Shell::with_env("launcher", env);
        let mut modifiers = Modifiers::default();
        shell.evdev_key(108, true, &mut modifiers);
        shell.frame();
        shell.evdev_key(28, true, &mut modifiers);
        shell.frame();
        let mut received = [0; 64];
        let n = socket.recv(&mut received).unwrap();
        assert_eq!(&received[..n], hatos_apps::APPS[2].id.as_bytes());
    }

    #[test]
    fn cut_and_paste_retains_notes_selection_across_frames() {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut shell = Shell::with_env("notes", env);
        shell.state.note = iced_widget::text_editor::Content::with_text("Retained text");
        let mut modifiers = Modifiers::default();
        // Select All and Cut can arrive together before the compositor releases its buffer.
        for code in [29, 30, 45] {
            shell.evdev_key(code, true, &mut modifiers);
        }
        shell.frame();
        assert_eq!(shell.state.note.text(), "");
        shell.evdev_key(47, true, &mut modifiers);
        shell.frame();
        assert_eq!(shell.state.note.text(), "Retained text");
    }

    #[test]
    fn files_can_cut_and_paste_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut shell = Shell::with_env("files", env);
        let path = shell.state.path.clone();
        let mut modifiers = Modifiers::default();
        for code in [29, 30, 45] {
            shell.evdev_key(code, true, &mut modifiers);
        }
        shell.frame();
        assert_eq!(shell.state.path, "");
        shell.evdev_key(47, true, &mut modifiers);
        shell.frame();
        assert_eq!(shell.state.path, path);
    }

    #[test]
    fn tab_moves_focus_from_path_to_query() {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut shell = Shell::with_env("files", env);
        let mut modifiers = Modifiers::default();
        shell.evdev_key(15, true, &mut modifiers);
        shell.evdev_key(30, true, &mut modifiers);
        shell.frame();
        assert_eq!(shell.state.query, "a");
    }

    #[test]
    fn idle_shell_produces_no_damage_after_first_frame() {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut shell = Shell::with_env("notes", env);
        shell.state.note = iced_widget::text_editor::Content::with_text("A non-empty note");
        assert_eq!(shell.frame(), vec![hatos_graphics::Rect::FULL]);
        assert_eq!(shell.frame(), Vec::<hatos_graphics::Rect>::new());
    }

    #[test]
    fn telemetry_marker_on_second_and_third_tick() {
        let dir = tempfile::tempdir().unwrap();
        let (env, serial) = fixture_env(dir.path());
        let mut shell = Shell::with_env("monitor", env);
        let start = Instant::now();
        for offset in 0..=4 {
            shell.poll(start + Duration::from_secs(offset), true, 0);
        }
        let output = String::from_utf8(serial.borrow().clone()).unwrap();
        let markers: Vec<_> = output.lines().collect();
        assert_eq!(markers.len(), 2);
        assert!(markers[0].starts_with("TELEMETRY UPDATE 2: "));
        assert!(markers[1].starts_with("TELEMETRY UPDATE 3: "));
    }

    #[test]
    fn search_result_arrives_through_poll() {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut shell = Shell::with_env("files", env);
        shell.apply(vec![Message::QueryEdited("gamma".into()), Message::Browse]);
        assert!(shell.state.files_searching);
        let end = Instant::now() + Duration::from_secs(3);
        while shell.state.files_searching && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            shell.poll(Instant::now(), true, 0);
        }
        assert!(!shell.state.files_searching);
        assert!(
            shell.state.details.contains("beta/gamma.rs"),
            "{}",
            shell.state.details
        );
    }

    #[test]
    fn launcher_accessibility_panel_persists_and_propagates_to_other_roles() {
        use hatos_graphics::accessibility::ContrastTheme;
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut launcher = Shell::with_env("launcher", env.clone());
        // F2 opens the Accessibility panel.
        let mut modifiers = Modifiers::default();
        launcher.evdev_key(60, true, &mut modifiers);
        launcher.frame();
        assert!(launcher.state.a11y_panel_open);

        // Cycle theme, scale to 200%, and enable reduced motion.
        launcher.apply(vec![
            Message::CycleTheme,
            Message::ScaleUp,
            Message::ScaleUp,
            Message::ScaleUp,
            Message::ScaleUp,
            Message::ToggleReducedMotion,
        ]);
        assert_eq!(launcher.state.accessibility.theme, ContrastTheme::Light);
        assert_eq!(launcher.state.accessibility.text_scale_percent, 200);
        assert!(launcher.state.accessibility.reduced_motion);

        // Another role picks up the persisted runtime settings on startup, poll, and activation.
        let mut notes = Shell::with_env("notes", env);
        assert_eq!(notes.state.accessibility, launcher.state.accessibility);
        notes.frame();
        // Reduced motion suppresses blinking caret redraw timers.
        assert_eq!(notes.redraw_at, None);

        let start = Instant::now();
        notes.poll(start, true, 0);
        launcher.apply(vec![Message::SetTheme(ContrastTheme::HighContrastDark)]);
        notes.poll(start + Duration::from_secs(2), true, 0);
        assert_eq!(
            notes.state.accessibility.theme,
            ContrastTheme::HighContrastDark
        );

        launcher.apply(vec![Message::SetTheme(ContrastTheme::HighContrastLight)]);
        notes.poll(start + Duration::from_secs(2), true, 1);
        assert_eq!(
            notes.state.accessibility.theme,
            ContrastTheme::HighContrastLight
        );
    }
}
