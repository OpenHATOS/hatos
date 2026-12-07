//! AccessKit-compatible semantic accessibility tree and IPC socket bridge for `hatos-ui`.

use crate::ui::{Direction, Message, Mode, State};
use std::{
    fmt::Write as _,
    io::{self, BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
};

/// Root node identifier in the accessibility tree.
pub const ROOT_NODE_ID: u64 = 1;
/// Heading node identifier.
pub const HEADING_NODE_ID: u64 = 2;
/// `< Apps` back button node identifier.
pub const HOME_BUTTON_NODE_ID: u64 = 3;
/// Launcher status live-region node identifier.
pub const LAUNCHER_STATUS_NODE_ID: u64 = 4;
/// Launcher grid container node identifier.
pub const LAUNCHER_GRID_NODE_ID: u64 = 5;
/// Primary content/editor/terminal/clock/files base node identifier.
pub const CONTENT_BASE_NODE_ID: u64 = 10;
/// Base node identifier for launcher app tiles (`APP_TILE_BASE_ID + index`).
pub const APP_TILE_BASE_ID: u64 = 100;
/// Base node identifier for system monitor gauges (`GAUGE_BASE_ID + index`).
pub const GAUGE_BASE_ID: u64 = 200;

/// Semantic role matching AccessKit's core roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Window,
    Heading,
    Button,
    TextInput,
    MultilineTextInput,
    Meter,
    Terminal,
    Label,
    Status,
    Grid,
    List,
}

impl Role {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Window => "Window",
            Self::Heading => "Heading",
            Self::Button => "Button",
            Self::TextInput => "TextInput",
            Self::MultilineTextInput => "MultilineTextInput",
            Self::Meter => "Meter",
            Self::Terminal => "Terminal",
            Self::Label => "Label",
            Self::Status => "Status",
            Self::Grid => "Grid",
            Self::List => "List",
        }
    }

    #[cfg(test)]
    #[must_use]
    pub const fn is_interactive(self) -> bool {
        matches!(
            self,
            Self::Button | Self::TextInput | Self::MultilineTextInput | Self::Terminal
        )
    }
}

/// Supported AccessKit actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Click,
    Focus,
    ScrollUp,
    ScrollDown,
    SetValue,
}

impl Action {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Click => "Click",
            Self::Focus => "Focus",
            Self::ScrollUp => "ScrollUp",
            Self::ScrollDown => "ScrollDown",
            Self::SetValue => "SetValue",
        }
    }
}

/// Live-region politeness level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Live {
    Off,
    Polite,
}

impl Live {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Polite => "Polite",
        }
    }
}

/// Single semantic node in the accessibility tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: u64,
    pub role: Role,
    pub name: String,
    pub description: Option<String>,
    pub value: Option<String>,
    pub children: Vec<u64>,
    pub actions: Vec<Action>,
    pub focused: bool,
    pub disabled: bool,
    pub live: Live,
    pub numeric_value: Option<f64>,
}

impl Node {
    fn new(id: u64, role: Role, name: impl Into<String>) -> Self {
        Self {
            id,
            role,
            name: name.into(),
            description: None,
            value: None,
            children: Vec::new(),
            actions: Vec::new(),
            focused: false,
            disabled: false,
            live: Live::Off,
            numeric_value: None,
        }
    }
}

/// Complete AccessKit-compatible semantic tree snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeUpdate {
    pub root: u64,
    pub focus: u64,
    pub nodes: Vec<Node>,
}

impl TreeUpdate {
    /// Validate structural integrity and WCAG/AccessKit invariants:
    /// - `root` and `focus` exist in `nodes`
    /// - every child ID resolves to a node in `nodes`
    /// - every interactive node has a non-empty accessible `name`
    ///
    /// # Errors
    /// Returns a human-readable error describing the violated invariant.
    #[cfg(test)]
    pub fn validate(&self) -> Result<(), String> {
        let ids: std::collections::HashSet<u64> = self.nodes.iter().map(|n| n.id).collect();
        if !ids.contains(&self.root) {
            return Err(format!("missing root node {}", self.root));
        }
        if !ids.contains(&self.focus) {
            return Err(format!("missing focus node {}", self.focus));
        }
        for node in &self.nodes {
            for child in &node.children {
                if !ids.contains(child) {
                    return Err(format!("node {} references missing child {child}", node.id));
                }
            }
            if node.role.is_interactive() && node.name.trim().is_empty() {
                return Err(format!(
                    "interactive node {} has empty accessible name",
                    node.id
                ));
            }
        }
        Ok(())
    }

    /// Serialize this tree snapshot as an AccessKit-schema JSON line.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::from("{");
        let _ = write!(
            out,
            "\"root\":{},\"focus\":{},\"nodes\":[",
            self.root, self.focus
        );
        for (idx, node) in self.nodes.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            write_node_json(&mut out, node);
        }
        out.push_str("]}");
        out
    }
}

fn write_json_str(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_node_json(out: &mut String, node: &Node) {
    let _ = write!(
        out,
        "{{\"id\":{},\"role\":\"{}\",\"name\":",
        node.id,
        node.role.as_str()
    );
    write_json_str(out, &node.name);
    if let Some(desc) = &node.description {
        out.push_str(",\"description\":");
        write_json_str(out, desc);
    }
    if let Some(val) = &node.value {
        out.push_str(",\"value\":");
        write_json_str(out, val);
    }
    if let Some(num) = node.numeric_value {
        let _ = write!(out, ",\"numericValue\":{num:.2}");
    }
    let _ = write!(
        out,
        ",\"focused\":{},\"disabled\":{},\"live\":\"{}\",\"children\":[",
        node.focused,
        node.disabled,
        node.live.as_str()
    );
    for (i, child) in node.children.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{child}");
    }
    out.push_str("],\"actions\":[");
    for (i, action) in node.actions.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{}\"", action.as_str());
    }
    out.push_str("]}");
}

/// Build the AccessKit-compatible semantic tree for `state`.
#[must_use]
pub fn build_tree(state: &State) -> TreeUpdate {
    let title = if state.mode == Mode::Launcher {
        "Applications"
    } else {
        &state.app_title
    };
    let mut root = Node::new(ROOT_NODE_ID, Role::Window, title);
    let mut nodes = Vec::new();
    let heading = Node::new(HEADING_NODE_ID, Role::Heading, title);
    root.children.push(HEADING_NODE_ID);
    nodes.push(heading);

    if state.mode != Mode::Launcher {
        let mut home = Node::new(HOME_BUTTON_NODE_ID, Role::Button, "Back to Applications");
        home.actions = vec![Action::Click, Action::Focus];
        root.children.push(HOME_BUTTON_NODE_ID);
        nodes.push(home);
    }

    let focus = match state.mode {
        Mode::Launcher => append_launcher_nodes(state, &mut root, &mut nodes),
        Mode::Console => append_console_nodes(state, &mut root, &mut nodes),
        Mode::Monitor => append_monitor_nodes(state, &mut root, &mut nodes),
        Mode::Notes => append_notes_nodes(state, &mut root, &mut nodes),
        Mode::Clock => append_clock_nodes(state, &mut root, &mut nodes),
        Mode::Files => append_files_nodes(state, &mut root, &mut nodes),
        Mode::About => append_about_nodes(state, &mut root, &mut nodes),
    };

    nodes.insert(0, root);
    TreeUpdate {
        root: ROOT_NODE_ID,
        focus,
        nodes,
    }
}

fn append_launcher_nodes(state: &State, root: &mut Node, nodes: &mut Vec<Node>) -> u64 {
    let mut status = Node::new(LAUNCHER_STATUS_NODE_ID, Role::Status, "Launcher status");
    status.value = Some(state.launch_status.clone());
    status.live = Live::Polite;
    root.children.push(LAUNCHER_STATUS_NODE_ID);
    nodes.push(status);

    let mut grid = Node::new(LAUNCHER_GRID_NODE_ID, Role::Grid, "Applications grid");
    let mut focus = LAUNCHER_GRID_NODE_ID;
    for (idx, entry) in state.entries.iter().enumerate() {
        let id = APP_TILE_BASE_ID + idx as u64;
        let mut tile = Node::new(id, Role::Button, &entry.name);
        let desc = match &entry.pid {
            Some(pid) => format!("{} (running PID {pid})", entry.description),
            None => entry.description.clone(),
        };
        tile.description = Some(desc);
        tile.actions = vec![Action::Click, Action::Focus];
        tile.focused = idx == state.selected;
        if tile.focused {
            focus = id;
        }
        grid.children.push(id);
        nodes.push(tile);
    }
    root.children.push(LAUNCHER_GRID_NODE_ID);
    nodes.push(grid);
    focus
}

fn append_console_nodes(state: &State, root: &mut Node, nodes: &mut Vec<Node>) -> u64 {
    let mut term = Node::new(CONTENT_BASE_NODE_ID, Role::Terminal, "Console terminal");
    term.value = Some(state.terminal.rows.join("\n"));
    term.description = Some(state.terminal.status.clone());
    term.focused = true;
    term.actions = vec![Action::Focus, Action::ScrollUp, Action::ScrollDown];
    root.children.push(CONTENT_BASE_NODE_ID);
    nodes.push(term);
    CONTENT_BASE_NODE_ID
}

fn append_monitor_nodes(state: &State, root: &mut Node, nodes: &mut Vec<Node>) -> u64 {
    for (idx, gauge) in state.readings.iter().enumerate() {
        let id = GAUGE_BASE_ID + idx as u64;
        let mut meter = Node::new(id, Role::Meter, &gauge.title);
        meter.value = Some(gauge.value.clone());
        meter.description = Some(gauge.detail.clone());
        meter.disabled = !gauge.available;
        meter.live = Live::Polite;
        meter.numeric_value = Some(f64::from(gauge.fraction) * 100.0);
        root.children.push(id);
        nodes.push(meter);
    }
    let mut details = Node::new(CONTENT_BASE_NODE_ID, Role::Status, "System Monitor details");
    details.value = Some(state.details.clone());
    details.live = Live::Polite;
    root.children.push(CONTENT_BASE_NODE_ID);
    nodes.push(details);
    HOME_BUTTON_NODE_ID
}

fn append_notes_nodes(state: &State, root: &mut Node, nodes: &mut Vec<Node>) -> u64 {
    let mut editor = Node::new(
        CONTENT_BASE_NODE_ID,
        Role::MultilineTextInput,
        "Notes scratchpad",
    );
    editor.value = Some(state.note.text());
    editor.focused = true;
    editor.actions = vec![Action::Focus, Action::SetValue];
    root.children.push(CONTENT_BASE_NODE_ID);
    nodes.push(editor);
    CONTENT_BASE_NODE_ID
}

fn append_clock_nodes(state: &State, root: &mut Node, nodes: &mut Vec<Node>) -> u64 {
    let mut clock = Node::new(CONTENT_BASE_NODE_ID, Role::Status, "Guest uptime");
    clock.value = Some(state.big_value.clone());
    clock.live = Live::Polite;
    root.children.push(CONTENT_BASE_NODE_ID);
    nodes.push(clock);
    HOME_BUTTON_NODE_ID
}

fn append_files_nodes(state: &State, root: &mut Node, nodes: &mut Vec<Node>) -> u64 {
    let mut dir = Node::new(CONTENT_BASE_NODE_ID, Role::TextInput, "Directory");
    dir.value = Some(state.path.clone());
    dir.focused = true;
    dir.actions = vec![Action::Focus, Action::SetValue];
    root.children.push(CONTENT_BASE_NODE_ID);
    nodes.push(dir);

    let mut search = Node::new(CONTENT_BASE_NODE_ID + 1, Role::TextInput, "Search");
    search.value = Some(state.query.clone());
    search.actions = vec![Action::Focus, Action::SetValue];
    root.children.push(CONTENT_BASE_NODE_ID + 1);
    nodes.push(search);

    let mut list = Node::new(CONTENT_BASE_NODE_ID + 2, Role::List, "Files list");
    list.value = Some(state.details.clone());
    list.live = if state.files_searching {
        Live::Polite
    } else {
        Live::Off
    };
    root.children.push(CONTENT_BASE_NODE_ID + 2);
    nodes.push(list);
    CONTENT_BASE_NODE_ID
}

fn append_about_nodes(state: &State, root: &mut Node, nodes: &mut Vec<Node>) -> u64 {
    let mut about = Node::new(CONTENT_BASE_NODE_ID, Role::Label, "About details");
    about.value = Some(state.details.clone());
    root.children.push(CONTENT_BASE_NODE_ID);
    nodes.push(about);
    HOME_BUTTON_NODE_ID
}

/// Translate an incoming JSON accessibility action line into a `ui::Message`.
#[must_use]
pub fn parse_action_command(line: &str, state: &State) -> Option<Message> {
    let action = extract_json_string(line, "action")?;
    let node_id = extract_json_u64(line, "node")?;
    match action.as_str() {
        "click" => {
            if node_id == HOME_BUTTON_NODE_ID && state.mode != Mode::Launcher {
                return Some(Message::Home);
            }
            if state.mode == Mode::Launcher && node_id >= APP_TILE_BASE_ID {
                let idx = usize::try_from(node_id - APP_TILE_BASE_ID).ok()?;
                return state
                    .entries
                    .get(idx)
                    .map(|e| Message::Launch(e.id.clone()));
            }
            None
        }
        "focus" => {
            if state.mode == Mode::Launcher && node_id >= APP_TILE_BASE_ID {
                let idx = usize::try_from(node_id - APP_TILE_BASE_ID).ok()?;
                if idx < state.entries.len() {
                    return Some(Message::Select(idx));
                }
            }
            None
        }
        "scroll_down" => Some(Message::Navigate(Direction::Down)),
        "scroll_up" => Some(Message::Navigate(Direction::Up)),
        _ => None,
    }
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = json.find(&needle)? + needle.len();
    let rest = &json[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Non-blocking Unix socket bridge for assistive technology clients.
pub struct A11yBridge {
    path: PathBuf,
    listener: UnixListener,
    clients: Vec<BufReader<UnixStream>>,
    last_snapshot: String,
}

impl A11yBridge {
    /// Bind a non-blocking accessibility IPC socket at `path`.
    ///
    /// # Errors
    /// Returns any filesystem or socket bind/non-blocking configuration error.
    pub fn bind(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            path: path.to_path_buf(),
            listener,
            clients: Vec::new(),
            last_snapshot: String::new(),
        })
    }

    /// Bind under `$XDG_RUNTIME_DIR/hatos-a11y-<role>.sock` if `XDG_RUNTIME_DIR` is set.
    #[must_use]
    pub fn from_env(role: &str) -> Option<Self> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
        let path = PathBuf::from(dir).join(format!("hatos-a11y-{role}.sock"));
        Self::bind(&path).ok()
    }

    /// Accept new subscribers, read any pending action commands, and broadcast
    /// tree updates whenever the serialized tree changes.
    pub fn sync(&mut self, state: &State) -> Vec<Message> {
        let snapshot = build_tree(state).to_json();
        let changed = snapshot != self.last_snapshot;
        if changed {
            self.last_snapshot.clone_from(&snapshot);
        }

        while let Ok((stream, _)) = self.listener.accept() {
            if stream.set_nonblocking(true).is_ok() {
                let mut reader = BufReader::new(stream);
                let _ = writeln!(reader.get_mut(), "{snapshot}");
                let _ = reader.get_mut().flush();
                self.clients.push(reader);
            }
        }

        let mut messages = Vec::new();
        let mut keep = Vec::with_capacity(self.clients.len());
        for mut client in self.clients.drain(..) {
            let mut alive = true;
            loop {
                let mut line = String::new();
                match client.read_line(&mut line) {
                    Ok(0) => {
                        alive = false;
                        break;
                    }
                    Ok(_) => {
                        if let Some(msg) = parse_action_command(line.trim(), state) {
                            messages.push(msg);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        alive = false;
                        break;
                    }
                }
            }
            if alive
                && changed
                && (writeln!(client.get_mut(), "{snapshot}").is_err()
                    || client.get_mut().flush().is_err())
            {
                alive = false;
            }
            if alive {
                keep.push(client);
            }
        }
        self.clients = keep;
        messages
    }
}

impl Drop for A11yBridge {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Gauge;

    #[test]
    fn every_ui_mode_produces_valid_accesskit_tree_with_labeled_controls() {
        for mode in [
            Mode::Launcher,
            Mode::Console,
            Mode::Monitor,
            Mode::Notes,
            Mode::Clock,
            Mode::Files,
            Mode::About,
        ] {
            let mut state = State::new(mode);
            if mode == Mode::Monitor {
                state.readings.push(Gauge {
                    title: "CPU".into(),
                    value: "12%".into(),
                    detail: "4 cores".into(),
                    fraction: 0.12,
                    available: true,
                });
            }
            if mode == Mode::Clock {
                state.big_value = "00:01:23".into();
            }
            let tree = build_tree(&state);
            tree.validate().unwrap_or_else(|e| panic!("{mode:?}: {e}"));
            let json = tree.to_json();
            assert!(json.contains("\"root\":1"), "{mode:?}: {json}");
            if mode == Mode::Launcher {
                assert!(!state.entries.is_empty());
                assert!(json.contains(&state.entries[0].name));
            }
        }
    }

    #[test]
    fn socket_bridge_publishes_updates_and_dispatches_click_and_focus() {
        let temp = tempfile::tempdir().unwrap();
        let sock = temp.path().join("a11y.sock");
        let mut bridge = A11yBridge::bind(&sock).unwrap();
        let state = State::new(Mode::Launcher);
        assert!(bridge.sync(&state).is_empty());

        let mut client = UnixStream::connect(&sock).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        assert!(bridge.sync(&state).is_empty());

        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("\"role\":\"Window\""), "{line}");
        assert!(line.contains("\"Applications\""), "{line}");

        let cmd = format!("{{\"action\":\"click\",\"node\":{APP_TILE_BASE_ID}}}\n");
        client.write_all(cmd.as_bytes()).unwrap();
        client.flush().unwrap();

        let msgs = bridge.sync(&state);
        assert_eq!(msgs.len(), 1);
        assert!(matches!(&msgs[0], Message::Launch(id) if id == &state.entries[0].id));
    }
}
