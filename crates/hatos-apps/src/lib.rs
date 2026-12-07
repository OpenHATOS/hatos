//! Built-in application catalog and XDG Desktop Entry / Icon Theme discovery.
pub mod desktop;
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
    mod positive {
        #[test]
        fn catalog_ids_are_unique_and_notes_is_launchable() {
            let ids: std::collections::HashSet<_> =
                super::super::APPS.iter().map(|app| app.id).collect();
            assert_eq!(ids.len(), super::super::APPS.len());
            assert!(super::super::find("notes").is_some());
        }

        use super::super::{APPS, find};

        #[test]
        fn every_app_resolves_to_itself() {
            for app in &APPS {
                let found = find(app.id).expect("catalog entry must resolve");
                assert_eq!(
                    (found.id, found.name, found.description),
                    (app.id, app.name, app.description)
                );
            }
        }

        #[test]
        fn ids_are_launch_safe() {
            for app in &APPS {
                assert_ne!(app.id, "");
                assert!(app.id.len() <= 32);
                assert!(app.id.bytes().all(|byte| byte.is_ascii_lowercase()));
            }
        }

        #[test]
        fn name_and_description_are_present_and_trimmed() {
            for app in &APPS {
                for text in [app.name, app.description] {
                    assert_ne!(text, "");
                    assert_eq!(text, text.trim());
                }
            }
        }
    }

    mod negative {
        use super::super::find;

        #[test]
        fn lookups_reject_variants() {
            let long_id = "a".repeat(10 * 1024);
            for id in [
                "",
                "Console",
                "console ",
                "console\0",
                "launcher",
                "../console",
                "/bin/hatos-shell",
                "console --command reboot",
                &long_id,
            ] {
                assert!(find(id).is_none(), "unexpected match for {id:?}");
            }
        }
    }
}
