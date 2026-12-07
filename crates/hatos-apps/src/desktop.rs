//! XDG Desktop Entry Specification and Icon Theme Specification discovery.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Errors produced when parsing a `.desktop` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopError {
    MissingSection,
    UnsupportedType(String),
    MissingName,
    MissingExec,
    Hidden,
}

/// Parsed freedesktop.org `[Desktop Entry]` metadata for one application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntry {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub exec: String,
    pub icon: Option<String>,
    pub categories: Vec<String>,
    pub terminal: bool,
    pub no_display: bool,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    pub source_path: Option<PathBuf>,
}

impl DesktopEntry {
    /// Return `true` when this entry should be displayed in `desktop` (e.g. `"HATOS"`).
    #[must_use]
    pub fn is_visible_in(&self, desktop: &str) -> bool {
        if self.no_display {
            return false;
        }
        if !self.only_show_in.is_empty() && !self.only_show_in.iter().any(|item| item == desktop) {
            return false;
        }
        if self.not_show_in.iter().any(|item| item == desktop) {
            return false;
        }
        true
    }
}

fn parse_bool(value: &str) -> bool {
    matches!(value.trim(), "true" | "1" | "True")
}

fn parse_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Parse `[Desktop Entry]` fields from `content` for application identifier `id`.
///
/// # Errors
/// Returns [`DesktopError`] when the `[Desktop Entry]` section is missing, `Type` is
/// not `Application`, `Hidden=true`, or required `Name`/`Exec` keys are absent.
pub fn parse_desktop_entry(id: &str, content: &str) -> Result<DesktopEntry, DesktopError> {
    let mut in_desktop_entry = false;
    let mut found_section = false;
    let mut entry_type: Option<String> = None;
    let mut name: Option<String> = None;
    let mut comment = String::new();
    let mut exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut categories = Vec::new();
    let mut terminal = false;
    let mut no_display = false;
    let mut hidden = false;
    let mut only_show_in = Vec::new();
    let mut not_show_in = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_desktop_entry = true;
                found_section = true;
            } else if found_section {
                break;
            } else {
                in_desktop_entry = false;
            }
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = Some(val.to_owned()),
            "Name" if !val.is_empty() => name = Some(val.to_owned()),
            "Comment" => val.clone_into(&mut comment),
            "Exec" if !val.is_empty() => exec = Some(val.to_owned()),
            "Icon" if !val.is_empty() => icon = Some(val.to_owned()),
            "Categories" => categories = parse_list(val),
            "Terminal" => terminal = parse_bool(val),
            "NoDisplay" => no_display = parse_bool(val),
            "Hidden" => hidden = parse_bool(val),
            "OnlyShowIn" => only_show_in = parse_list(val),
            "NotShowIn" => not_show_in = parse_list(val),
            _ => {}
        }
    }

    if !found_section {
        return Err(DesktopError::MissingSection);
    }
    if hidden {
        return Err(DesktopError::Hidden);
    }
    match entry_type.as_deref() {
        Some("Application") => {}
        Some(other) => return Err(DesktopError::UnsupportedType(other.to_owned())),
        None => return Err(DesktopError::UnsupportedType(String::new())),
    }

    Ok(DesktopEntry {
        id: id.to_owned(),
        name: name.ok_or(DesktopError::MissingName)?,
        comment,
        exec: exec.ok_or(DesktopError::MissingExec)?,
        icon,
        categories,
        terminal,
        no_display,
        only_show_in,
        not_show_in,
        source_path: None,
    })
}

/// Tokenize an XDG `Exec` string and expand `%c`, `%i`, `%k`, and `%%` field codes.
///
/// File/URL placeholder codes (`%f`, `%F`, `%u`, `%U`) and deprecated codes (`%d`, `%D`,
/// `%n`, `%N`, `%v`, `%m`) are stripped when launching without arguments.
#[must_use]
pub fn expand_exec(
    exec: &str,
    name: &str,
    icon: Option<&str>,
    desktop_file: Option<&str>,
) -> Vec<String> {
    let raw_tokens = tokenize_exec(exec);
    let mut out = Vec::new();
    for token in raw_tokens {
        match token.as_str() {
            "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            "%i" => {
                if let Some(icon_name) = icon.filter(|s| !s.is_empty()) {
                    out.push("--icon".to_owned());
                    out.push(icon_name.to_owned());
                }
            }
            "%c" => out.push(name.to_owned()),
            "%k" => {
                if let Some(path) = desktop_file.filter(|s| !s.is_empty()) {
                    out.push(path.to_owned());
                }
            }
            _ => out.push(expand_inline_codes(&token, name)),
        }
    }
    out
}

fn expand_inline_codes(token: &str, name: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some('%') | None => out.push('%'),
                Some('c') => out.push_str(name),
                Some('f' | 'F' | 'u' | 'U' | 'i' | 'k' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn tokenize_exec(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    let mut chars = exec.chars();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            } else if ch == '"' {
                in_quotes = false;
            } else {
                current.push(ch);
            }
            has_token = true;
        } else if ch == '"' {
            in_quotes = true;
            has_token = true;
        } else if ch.is_ascii_whitespace() {
            if has_token {
                tokens.push(core::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(ch);
            has_token = true;
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

/// Build the ordered XDG Base Directory data search paths (`XDG_DATA_HOME`, then `XDG_DATA_DIRS`).
#[must_use]
pub fn xdg_data_dirs(
    home: Option<&Path>,
    xdg_data_home: Option<&str>,
    xdg_data_dirs_var: Option<&str>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data_home) = xdg_data_home.filter(|s| s.starts_with('/')) {
        dirs.push(PathBuf::from(data_home));
    } else if let Some(home_dir) = home {
        dirs.push(home_dir.join(".local/share"));
    }

    let raw_dirs = xdg_data_dirs_var
        .filter(|s| !s.is_empty())
        .unwrap_or("/usr/local/share:/usr/share");
    for part in raw_dirs.split(':').filter(|s| s.starts_with('/')) {
        let candidate = PathBuf::from(part);
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    dirs
}

/// Read `HOME`, `XDG_DATA_HOME`, and `XDG_DATA_DIRS` from the process environment.
#[must_use]
pub fn xdg_data_dirs_from_env() -> Vec<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let data_home = env::var("XDG_DATA_HOME").ok();
    let data_dirs = env::var("XDG_DATA_DIRS").ok();
    xdg_data_dirs(home.as_deref(), data_home.as_deref(), data_dirs.as_deref())
}

/// Discover visible `.desktop` application entries across `data_dirs/applications`.
///
/// Higher-precedence directories override lower-precedence files with the same ID.
/// Built-in HATOS apps appear first in canonical [`super::APPS`] order, followed by
/// discovered third-party entries sorted by `(name, id)`.
#[must_use]
pub fn discover_applications(data_dirs: &[PathBuf], desktop: &str) -> Vec<DesktopEntry> {
    let mut seen_ids = HashSet::new();
    let mut entries = Vec::new();

    for dir in data_dirs {
        let app_dir = dir.join("applications");
        let Ok(read_dir) = fs::read_dir(app_dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = read_dir
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("desktop"))
            .collect();
        paths.sort();

        for path in paths {
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !seen_ids.insert(id.to_owned()) {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(mut parsed) = parse_desktop_entry(id, &content) else {
                continue;
            };
            if !parsed.is_visible_in(desktop) {
                continue;
            }
            parsed.source_path = Some(path);
            entries.push(parsed);
        }
    }

    sort_entries(&mut entries);
    entries
}

fn sort_entries(entries: &mut [DesktopEntry]) {
    entries.sort_by(|a, b| {
        let pos_a = super::APPS.iter().position(|app| app.id == a.id);
        let pos_b = super::APPS.iter().position(|app| app.id == b.id);
        match (pos_a, pos_b) {
            (Some(ia), Some(ib)) => ia.cmp(&ib),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)),
        }
    });
}

/// Parse the embedded built-in HATOS `.desktop` files through the standard parser.
#[must_use]
pub fn builtin_desktop_entries() -> Vec<DesktopEntry> {
    const BUILTINS: [(&str, &str); 6] = [
        (
            "console",
            include_str!("../../../config/applications/console.desktop"),
        ),
        (
            "monitor",
            include_str!("../../../config/applications/monitor.desktop"),
        ),
        (
            "notes",
            include_str!("../../../config/applications/notes.desktop"),
        ),
        (
            "clock",
            include_str!("../../../config/applications/clock.desktop"),
        ),
        (
            "files",
            include_str!("../../../config/applications/files.desktop"),
        ),
        (
            "about",
            include_str!("../../../config/applications/about.desktop"),
        ),
    ];
    BUILTINS
        .iter()
        .filter_map(|(id, raw)| parse_desktop_entry(id, raw).ok())
        .collect()
}

/// Resolve an icon name or absolute path using the XDG Icon Theme lookup rules
/// (`<theme>` first, then `hicolor` fallback, then `pixmaps`).
#[must_use]
pub fn resolve_icon(icon_name: &str, data_dirs: &[PathBuf], theme: &str) -> Option<PathBuf> {
    if icon_name.is_empty() {
        return None;
    }
    let direct = Path::new(icon_name);
    if direct.is_absolute() {
        return direct.is_file().then(|| direct.to_path_buf());
    }

    let mut themes = Vec::with_capacity(2);
    if !theme.is_empty() {
        themes.push(theme);
    }
    if theme != "hicolor" {
        themes.push("hicolor");
    }

    for current_theme in themes {
        for dir in data_dirs {
            let base = dir.join("icons").join(current_theme);
            let scalable = base.join("scalable/apps").join(format!("{icon_name}.svg"));
            if scalable.is_file() {
                return Some(scalable);
            }
            for size in ["48x48", "64x64", "128x128", "32x32"] {
                for ext in ["svg", "png"] {
                    let candidate = base
                        .join(size)
                        .join("apps")
                        .join(format!("{icon_name}.{ext}"));
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }

    for dir in data_dirs {
        for ext in ["svg", "png"] {
            let candidate = dir.join("pixmaps").join(format!("{icon_name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = env::temp_dir().join(format!(
            "hatos-desktop-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn parses_valid_desktop_entry_and_visibility_rules() {
        let raw = "\
# Leading comment
[Desktop Entry]
Type=Application
Name=Terminal
Comment=Run shell commands
Exec=hatos-ui console
Icon=hatos-console
Categories=System;TerminalEmulator;
Terminal=false
NoDisplay=false
OnlyShowIn=HATOS;GNOME;
";
        let entry = parse_desktop_entry("console", raw).expect("parse valid entry");
        assert_eq!(entry.id, "console");
        assert_eq!(entry.name, "Terminal");
        assert_eq!(entry.comment, "Run shell commands");
        assert_eq!(entry.exec, "hatos-ui console");
        assert_eq!(entry.icon.as_deref(), Some("hatos-console"));
        assert_eq!(entry.categories, vec!["System", "TerminalEmulator"]);
        assert!(!entry.terminal);
        assert!(entry.is_visible_in("HATOS"));
        assert!(!entry.is_visible_in("KDE"));
    }

    #[test]
    fn rejects_invalid_and_hidden_entries() {
        assert_eq!(
            parse_desktop_entry("bad", "Name=NoSection\nExec=foo"),
            Err(DesktopError::MissingSection)
        );
        assert_eq!(
            parse_desktop_entry(
                "link",
                "[Desktop Entry]\nType=Link\nName=Web\nURL=https://x"
            ),
            Err(DesktopError::UnsupportedType("Link".to_owned()))
        );
        assert_eq!(
            parse_desktop_entry("noname", "[Desktop Entry]\nType=Application\nExec=foo"),
            Err(DesktopError::MissingName)
        );
        assert_eq!(
            parse_desktop_entry("noexec", "[Desktop Entry]\nType=Application\nName=Foo"),
            Err(DesktopError::MissingExec)
        );
        assert_eq!(
            parse_desktop_entry(
                "hid",
                "[Desktop Entry]\nType=Application\nName=Foo\nExec=foo\nHidden=true"
            ),
            Err(DesktopError::Hidden)
        );
    }

    #[test]
    fn expands_exec_field_codes_and_quotes() {
        let args = expand_exec(
            "\"my app\" --title %c %i --from %k %U %%",
            "Notes",
            Some("hatos-notes"),
            Some("/usr/share/applications/notes.desktop"),
        );
        assert_eq!(
            args,
            vec![
                "my app",
                "--title",
                "Notes",
                "--icon",
                "hatos-notes",
                "--from",
                "/usr/share/applications/notes.desktop",
                "%",
            ]
        );
    }

    #[test]
    fn discovers_entries_with_xdg_precedence_and_hicolor_fallback() {
        let root = temp_dir("discover");
        let home_data = root.join("home_data");
        let sys_data = root.join("sys_data");
        fs::create_dir_all(home_data.join("applications")).unwrap();
        fs::create_dir_all(sys_data.join("applications")).unwrap();
        fs::create_dir_all(sys_data.join("icons/hicolor/scalable/apps")).unwrap();
        fs::create_dir_all(sys_data.join("icons/custom/48x48/apps")).unwrap();

        fs::write(
            sys_data.join("applications/notes.desktop"),
            "[Desktop Entry]\nType=Application\nName=System Notes\nExec=hatos-ui notes\nIcon=hatos-notes\n",
        )
        .unwrap();
        fs::write(
            home_data.join("applications/notes.desktop"),
            "[Desktop Entry]\nType=Application\nName=User Notes\nExec=hatos-ui notes\nIcon=hatos-notes\n",
        )
        .unwrap();
        fs::write(
            sys_data.join("applications/hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=hidden\nNoDisplay=true\n",
        )
        .unwrap();
        fs::write(
            sys_data.join("applications/extra.desktop"),
            "[Desktop Entry]\nType=Application\nName=Calculator\nExec=calc %f\nIcon=calc-icon\n",
        )
        .unwrap();

        let hicolor_svg = sys_data.join("icons/hicolor/scalable/apps/hatos-notes.svg");
        fs::write(&hicolor_svg, "<svg/>").unwrap();
        let custom_png = sys_data.join("icons/custom/48x48/apps/calc-icon.png");
        fs::write(&custom_png, b"png").unwrap();

        let dirs = vec![home_data, sys_data];
        let found = discover_applications(&dirs, "HATOS");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].id, "notes");
        assert_eq!(found[0].name, "User Notes");
        assert_eq!(found[1].id, "extra");
        assert_eq!(found[1].name, "Calculator");

        assert_eq!(
            resolve_icon("hatos-notes", &dirs, "custom"),
            Some(hicolor_svg)
        );
        assert_eq!(resolve_icon("calc-icon", &dirs, "custom"), Some(custom_png));
        assert_eq!(resolve_icon("missing", &dirs, "custom"), None);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn builtin_desktop_entries_parse_all_catalog_apps() {
        let builtins = builtin_desktop_entries();
        assert_eq!(builtins.len(), crate::APPS.len());
        for (parsed, spec) in builtins.iter().zip(crate::APPS.iter()) {
            assert_eq!(parsed.id, spec.id);
            assert_eq!(parsed.name, spec.name);
            assert_eq!(parsed.comment, spec.description);
            assert!(parsed.is_visible_in("HATOS"));
        }
    }
}
