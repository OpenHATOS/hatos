use iced_widget::svg::Handle;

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
