//! Built-in application catalog. IDs are the compositor's launch allowlist.
/// Metadata for one single-instance guest application.
pub struct AppSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}
/// Visible launcher applications; the launcher itself is a separate shell process.
pub const APPS: [AppSpec; 6] = [
    AppSpec {
        id: "console",
        name: "Console",
        description: "Run guest shell commands",
    },
    AppSpec {
        id: "monitor",
        name: "System Monitor",
        description: "Live guest sensors and resources",
    },
    AppSpec {
        id: "notes",
        name: "Notes",
        description: "A scratchpad that stays open",
    },
    AppSpec {
        id: "clock",
        name: "Uptime Clock",
        description: "Time since this VM booted",
    },
    AppSpec {
        id: "files",
        name: "Files",
        description: "Explore the guest filesystem",
    },
    AppSpec {
        id: "about",
        name: "About HATOS",
        description: "System and session information",
    },
];
/// Resolve an allowed application ID. Arbitrary paths are never executable requests.
#[must_use]
pub fn find(id: &str) -> Option<&'static AppSpec> {
    APPS.iter().find(|app| app.id == id)
}
#[cfg(test)]
mod tests {
    #[test]
    fn catalog_ids_are_unique_and_paths_are_not_launchable() {
        let ids: std::collections::HashSet<_> = super::APPS.iter().map(|app| app.id).collect();
        assert_eq!(ids.len(), super::APPS.len());
        assert!(super::find("/bin/hatos-shell").is_none());
        assert!(super::find("console --command reboot").is_none());
        assert!(super::find("notes").is_some());
    }
}
