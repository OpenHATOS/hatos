use iced_widget::svg::Handle;
use std::path::Path;

pub fn icon(id: &str) -> Handle {
    let bytes: &'static [u8] = match id {
        "console" => include_bytes!("../../assets/icons/console.svg"),
        "monitor" => include_bytes!("../../assets/icons/monitor.svg"),
        "notes" => include_bytes!("../../assets/icons/notes.svg"),
        "clock" => include_bytes!("../../assets/icons/clock.svg"),
        "files" => include_bytes!("../../assets/icons/files.svg"),
        _ => include_bytes!("../../assets/icons/about.svg"),
    };
    Handle::from_memory(bytes)
}

/// Load a discovered SVG icon from `path` when available, falling back to the
/// embedded SVG icon for `id`.
#[must_use]
pub fn icon_for(id: &str, path: Option<&Path>) -> Handle {
    if let Some(icon_path) = path
        && icon_path.extension().and_then(|e| e.to_str()) == Some("svg")
        && let Ok(bytes) = std::fs::read(icon_path)
    {
        return Handle::from_memory(bytes);
    }
    icon(id)
}
