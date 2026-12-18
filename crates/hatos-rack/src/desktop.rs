//! Freedesktop desktop entries that Hat Rack publishes for installed packages.
//!
//! A package may ship `share/applications/<name>.desktop` and an icon under `share/icons/`
//! in its payload. Rack reads only the `[Desktop Entry]` group, keeps a fixed set of keys,
//! and writes the entry again with its own launch line: `Exec` is `rack launch <id>`, so
//! package content never chooses the command that the launcher runs. The icon is published
//! as an absolute path inside the installed payload.
//!
//! Refused: `Exec`, `TryExec` and `Path` (a package may not name a command or a working
//! directory), an `Icon` that is absolute, contains `..`, is outside `share/icons/`, or has
//! an extension other than `.png`, `.svg` or `.xpm`, control characters, and files over 64 KiB.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
};

use crate::{package::valid_path, ustar::invalid};

/// The Rack launcher that published entries call. The guest installs it at this path.
pub(crate) const RACK_LAUNCHER: &str = "/bin/rack";
/// The largest package desktop file that is read.
pub(crate) const ENTRY_LIMIT: u64 = 64 * 1024;
const ICON_ROOT: &str = "share/icons/";
const ICON_EXTENSIONS: [&str; 3] = [".png", ".svg", ".xpm"];
/// Keys a package may set, in the order the published entry writes them.
const KEYS: [&str; 8] = [
    "Name",
    "GenericName",
    "Comment",
    "Keywords",
    "Categories",
    "NoDisplay",
    "Hidden",
    "Icon",
];
/// Keys whose presence refuses the package, because they name a command or a directory.
const REFUSED: [&str; 3] = ["Exec", "TryExec", "Path"];

/// The entry Rack publishes, and the installed icon file it names, if any.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Rendered {
    pub(crate) contents: String,
    pub(crate) icon: Option<PathBuf>,
}

/// Render the published entry for `app_id` from a package's desktop file.
///
/// `payload` is the installed payload directory that the icon path is made absolute under.
///
/// # Errors
/// Returns `InvalidData` for any file that breaks the rules in the module documentation.
pub(crate) fn render(app_id: &str, source: &[u8], payload: &Path) -> io::Result<Rendered> {
    if u64::try_from(source.len()).is_ok_and(|length| length > ENTRY_LIMIT) {
        return Err(invalid("desktop entry exceeds 64 KiB"));
    }
    let text = std::str::from_utf8(source).map_err(|_| invalid("desktop entry is not UTF-8"))?;
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(invalid("desktop entry has a control character"));
    }
    let values = entry_values(text)?;
    let name = values.get("Name").copied().unwrap_or_default();
    if name.is_empty() || name.len() > 128 {
        return Err(invalid("desktop entry needs a Name of 1 to 128 bytes"));
    }
    if values.get("Type").copied() != Some("Application") {
        return Err(invalid("desktop entry must have Type=Application"));
    }
    for key in ["NoDisplay", "Hidden"] {
        if values
            .get(key)
            .is_some_and(|value| !matches!(*value, "true" | "false"))
        {
            return Err(invalid("desktop entry boolean keys take true or false"));
        }
    }
    for key in ["GenericName", "Comment", "Keywords", "Categories"] {
        if values.get(key).is_some_and(|value| value.len() > 512) {
            return Err(invalid("desktop entry text exceeds 512 bytes"));
        }
    }
    let icon = values
        .get("Icon")
        .map(|value| checked_icon(value).map(|relative| payload.join(relative)))
        .transpose()?;

    let mut contents = String::from("[Desktop Entry]\nType=Application\n");
    for key in KEYS {
        if key == "Icon" {
            if let Some(path) = &icon {
                let _ = writeln!(contents, "Icon={}", path.display());
            }
        } else if let Some(value) = values.get(key) {
            let _ = writeln!(contents, "{key}={value}");
        }
    }
    let _ = write!(
        contents,
        "Exec={RACK_LAUNCHER} launch {app_id}\nTerminal=false\n"
    );
    Ok(Rendered { contents, icon })
}

/// The keys of the `[Desktop Entry]` group. Later groups, such as actions, are not read.
fn entry_values(text: &str) -> io::Result<BTreeMap<&str, &str>> {
    let mut values = BTreeMap::new();
    let mut entered = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(group) = line.strip_prefix('[') {
            let group = group
                .strip_suffix(']')
                .ok_or_else(|| invalid("malformed group header in desktop entry"))?;
            if entered {
                break;
            }
            if group != "Desktop Entry" {
                return Err(invalid(
                    "the first group of a desktop entry must be [Desktop Entry]",
                ));
            }
            entered = true;
            continue;
        }
        if !entered {
            return Err(invalid(
                "a desktop entry key appears before [Desktop Entry]",
            ));
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| invalid("malformed line in desktop entry"))?;
        let key = key.trim_end();
        let base = key.split('[').next().unwrap_or(key);
        if REFUSED.contains(&base) {
            return Err(invalid(
                "a package desktop entry may not name a command or directory",
            ));
        }
        if key.contains('[') || (!KEYS.contains(&key) && key != "Type") {
            continue;
        }
        if values.insert(key, value.trim()).is_some() {
            return Err(invalid("duplicate key in desktop entry"));
        }
    }
    if !entered {
        return Err(invalid("desktop entry has no [Desktop Entry] group"));
    }
    Ok(values)
}

/// The package's icon path, relative to the payload, if it names an image under `share/icons/`.
fn checked_icon(value: &str) -> io::Result<PathBuf> {
    let inside = value.starts_with(ICON_ROOT)
        && valid_path(value)
        && ICON_EXTENSIONS
            .iter()
            .any(|extension| value.ends_with(extension));
    if !inside {
        return Err(invalid(
            "desktop Icon must name a .png, .svg or .xpm file under share/icons/",
        ));
    }
    Ok(PathBuf::from(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAYLOAD: &str = "/var/lib/hatos/rack/objects/digest/payload";
    const ICON: &str = "share/icons/hicolor/256x256/apps/sample.png";

    fn entry(lines: &str) -> Vec<u8> {
        format!("[Desktop Entry]\nType=Application\nName=Sample\n{lines}").into_bytes()
    }

    fn render_ok(app: &str, source: &[u8]) -> Rendered {
        render(app, source, Path::new(PAYLOAD)).expect("entry is accepted")
    }

    #[test]
    fn publishes_the_allowed_keys_with_rack_launch_and_an_absolute_icon() {
        let source = entry(&format!(
            "GenericName=Web Browser\nComment=Browse\nKeywords=web;\nCategories=Network;\nIcon={ICON}\n"
        ));
        let rendered = render_ok("sample", &source);
        assert_eq!(
            rendered.contents,
            format!(
                "[Desktop Entry]\nType=Application\nName=Sample\nGenericName=Web Browser\n\
                 Comment=Browse\nKeywords=web;\nCategories=Network;\n\
                 Icon={PAYLOAD}/{ICON}\nExec=/bin/rack launch sample\nTerminal=false\n"
            )
        );
        assert_eq!(rendered.icon, Some(Path::new(PAYLOAD).join(ICON)));
    }

    #[test]
    fn drops_actions_localised_and_unknown_keys() {
        let source = format!(
            "[Desktop Entry]\nType=Application\nName=Sample\nName[fr]=Exemple\nX-Vendor=1\n\
             Icon={ICON}\n[Desktop Action new-window]\nName=New\nExec=/usr/bin/evil\n"
        )
        .into_bytes();
        let rendered = render_ok("sample", &source);
        assert!(!rendered.contents.contains("Exemple"));
        assert!(!rendered.contents.contains("X-Vendor"));
        assert!(!rendered.contents.contains("evil"));
        assert!(!rendered.contents.contains("Desktop Action"));
        assert!(rendered.contents.ends_with("Terminal=false\n"));
    }

    #[test]
    fn publishes_without_an_icon_when_the_package_has_none() {
        let rendered = render_ok("sample", &entry(""));
        assert_eq!(rendered.icon, None);
        assert!(!rendered.contents.contains("Icon="));
    }

    #[test]
    fn refuses_any_exec_key_so_a_package_cannot_name_a_command() {
        for line in ["Exec=firefox-esr %u", "Exec=/bin/sh -c id"] {
            let error = render("sample", &entry(&format!("{line}\n")), Path::new(PAYLOAD))
                .expect_err("Exec is refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{line}");
        }
    }

    #[test]
    fn refuses_path_traversal_in_exec_and_in_the_other_command_keys() {
        for line in [
            "Exec=../../../../usr/bin/sh",
            "TryExec=../../../bin/sh",
            "Path=/etc",
        ] {
            let error = render("sample", &entry(&format!("{line}\n")), Path::new(PAYLOAD))
                .expect_err("a command or directory key is refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{line}");
        }
    }

    #[test]
    fn refuses_path_traversal_and_absolute_icons() {
        for icon in [
            "share/icons/../../../../etc/passwd",
            "share/icons/hicolor/../../../../../bin/sh.png",
            "/etc/passwd",
            "/var/lib/hatos/rack/objects/x/payload/share/icons/a.png",
            "../share/icons/a.png",
        ] {
            let error = render(
                "sample",
                &entry(&format!("Icon={icon}\n")),
                Path::new(PAYLOAD),
            )
            .expect_err("traversal or absolute icon is refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{icon}");
        }
    }

    #[test]
    fn refuses_an_icon_outside_share_icons_or_with_another_extension() {
        for icon in [
            "share/applications/sample.png",
            "share/icons/hicolor/sample.exe",
            "share/icons/hicolor/sample",
            "share/icons/hicolor/sample.png.sh",
        ] {
            let error = render(
                "sample",
                &entry(&format!("Icon={icon}\n")),
                Path::new(PAYLOAD),
            )
            .expect_err("icon outside the rules is refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{icon}");
        }
    }

    #[test]
    fn requires_the_desktop_entry_group_an_application_type_and_a_name() {
        let cases = [
            "Type=Application\nName=Sample\n",
            "[Desktop Entry]\nName=Sample\n",
            "[Desktop Entry]\nType=Link\nName=Sample\n",
            "[Desktop Entry]\nType=Application\n",
            "[Desktop Entry]\nType=Application\nName=\n",
        ];
        for source in cases {
            let error = render("sample", source.as_bytes(), Path::new(PAYLOAD))
                .expect_err("incomplete entry is refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{source:?}");
        }
    }

    #[test]
    fn refuses_control_characters_malformed_lines_and_oversized_files() {
        let cases: Vec<Vec<u8>> = vec![
            entry("Comment=bad\u{7}\n"),
            entry("Comment=carriage\r\n"),
            entry("this line has no equals sign\n"),
            entry("Comment=\u{0}\n"),
            vec![b'#'; usize::try_from(ENTRY_LIMIT).expect("limit") + 1],
        ];
        for source in cases {
            let error = render("sample", &source, Path::new(PAYLOAD)).expect_err("refused");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn refuses_hidden_flags_that_are_not_booleans() {
        let error = render("sample", &entry("NoDisplay=maybe\n"), Path::new(PAYLOAD))
            .expect_err("a boolean key takes true or false");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn the_shipped_firefox_entry_is_accepted() {
        let source = include_bytes!("../../../config/firefox/hatos-firefox.desktop");
        let rendered = render("firefox", source, Path::new(PAYLOAD)).expect("shipped entry");
        assert!(
            rendered
                .contents
                .contains("Exec=/bin/rack launch firefox\n")
        );
        assert!(rendered.icon.is_some());
    }
}
