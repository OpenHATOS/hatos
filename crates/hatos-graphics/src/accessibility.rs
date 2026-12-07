//! Bounded visual accessibility settings and active focus-target persistence.
use crate::Rect;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

/// Minimum supported UI text scale percentage.
pub const MIN_TEXT_SCALE: u16 = 100;
/// Maximum supported UI text scale percentage.
pub const MAX_TEXT_SCALE: u16 = 200;
/// Discrete UI text scale steps selectable from the Accessibility panel.
pub const TEXT_SCALE_STEPS: [u16; 5] = [100, 125, 150, 175, 200];

const MAX_SETTINGS_BYTES: u64 = 512;
const MAX_FOCUS_BYTES: u64 = 128;

/// Built-in visual theme presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContrastTheme {
    #[default]
    Dark,
    Light,
    HighContrastDark,
    HighContrastLight,
}

impl ContrastTheme {
    /// All supported themes in cycle order.
    pub const ALL: [Self; 4] = [
        Self::Dark,
        Self::Light,
        Self::HighContrastDark,
        Self::HighContrastLight,
    ];

    /// Stable serialized identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrastDark => "hc-dark",
            Self::HighContrastLight => "hc-light",
        }
    }

    /// Human-readable label for UI controls.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::HighContrastDark => "High Contrast Dark",
            Self::HighContrastLight => "High Contrast Light",
        }
    }

    /// Parse a theme identifier, returning `None` on unknown values.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "hc-dark" => Some(Self::HighContrastDark),
            "hc-light" => Some(Self::HighContrastLight),
            _ => None,
        }
    }

    /// Return the next theme in cycle order.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::HighContrastDark,
            Self::HighContrastDark => Self::HighContrastLight,
            Self::HighContrastLight => Self::Dark,
        }
    }
}

/// Clamp a text scale percentage to `[MIN_TEXT_SCALE, MAX_TEXT_SCALE]`.
#[must_use]
pub const fn clamp_text_scale(percent: u16) -> u16 {
    if percent < MIN_TEXT_SCALE {
        MIN_TEXT_SCALE
    } else if percent > MAX_TEXT_SCALE {
        MAX_TEXT_SCALE
    } else {
        percent
    }
}

/// Step to the next larger discrete text scale percentage.
#[must_use]
pub fn step_text_scale_up(current: u16) -> u16 {
    let clamped = clamp_text_scale(current);
    TEXT_SCALE_STEPS
        .iter()
        .copied()
        .find(|&step| step > clamped)
        .unwrap_or(MAX_TEXT_SCALE)
}

/// Step to the next smaller discrete text scale percentage.
#[must_use]
pub fn step_text_scale_down(current: u16) -> u16 {
    let clamped = clamp_text_scale(current);
    TEXT_SCALE_STEPS
        .iter()
        .rev()
        .copied()
        .find(|&step| step < clamped)
        .unwrap_or(MIN_TEXT_SCALE)
}

/// Convert a text scale percentage into a floating-point multiplier.
#[must_use]
pub fn scale_factor(percent: u16) -> f32 {
    f32::from(clamp_text_scale(percent)) / 100.0
}

/// Visual accessibility preferences shared across `hatos-ui` and `hatos-compositor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessibilitySettings {
    pub theme: ContrastTheme,
    pub text_scale_percent: u16,
    pub reduced_motion: bool,
}

impl Default for AccessibilitySettings {
    fn default() -> Self {
        Self {
            theme: ContrastTheme::Dark,
            text_scale_percent: MIN_TEXT_SCALE,
            reduced_motion: false,
        }
    }
}

impl AccessibilitySettings {
    /// Encode as a small bounded `key=value` text block.
    #[must_use]
    pub fn encode(&self) -> String {
        format!(
            "theme={}\ntext_scale={}\nreduced_motion={}\n",
            self.theme.as_str(),
            clamp_text_scale(self.text_scale_percent),
            self.reduced_motion
        )
    }

    /// Parse `key=value` settings, falling back to defaults for missing or invalid fields.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let mut settings = Self::default();
        for line in input.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "theme" => {
                    if let Some(theme) = ContrastTheme::parse(value) {
                        settings.theme = theme;
                    }
                }
                "text_scale" => {
                    if let Ok(scale) = value.trim().parse::<u16>() {
                        settings.text_scale_percent = clamp_text_scale(scale);
                    }
                }
                "reduced_motion" => match value.trim() {
                    "true" | "1" => settings.reduced_motion = true,
                    "false" | "0" => settings.reduced_motion = false,
                    _ => {}
                },
                _ => {}
            }
        }
        settings
    }

    /// Load settings from `run_dir/accessibility`, falling back to `persistent_dir/accessibility`.
    #[must_use]
    pub fn load_from_dir(run_dir: &Path, persistent_dir: Option<&Path>) -> Self {
        if let Some(text) = read_bounded(&run_dir.join("accessibility"), MAX_SETTINGS_BYTES) {
            return Self::parse(&text);
        }
        if let Some(dir) = persistent_dir
            && let Some(text) = read_bounded(&dir.join("accessibility"), MAX_SETTINGS_BYTES)
        {
            return Self::parse(&text);
        }
        Self::default()
    }

    /// Atomically write settings to `run_dir/accessibility` and best-effort to `persistent_dir/accessibility`.
    ///
    /// # Errors
    /// Returns an error if writing or renaming the runtime file in `run_dir` fails.
    pub fn save_to_dir(&self, run_dir: &Path, persistent_dir: Option<&Path>) -> io::Result<()> {
        let encoded = self.encode();
        atomic_write(&run_dir.join("accessibility"), encoded.as_bytes())?;
        if let Some(dir) = persistent_dir
            && fs::create_dir_all(dir).is_ok()
        {
            let _ = atomic_write(&dir.join("accessibility"), encoded.as_bytes());
        }
        Ok(())
    }
}

/// Active keyboard focus rectangle reported by a `hatos-ui` process for compositor panning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusTarget {
    pub pid: u32,
    pub rect: Rect,
}

impl FocusTarget {
    /// Encode as a single-line bounded record.
    #[must_use]
    pub fn encode(&self) -> String {
        format!(
            "{} {} {} {} {}\n",
            self.pid, self.rect.x, self.rect.y, self.rect.width, self.rect.height
        )
    }

    /// Parse a single-line focus record, clipping geometry to the 1024x768 display.
    #[must_use]
    pub fn parse(input: &str) -> Option<Self> {
        let mut parts = input.split_whitespace();
        let pid = parts.next()?.parse::<u32>().ok()?;
        let x = parts.next()?.parse::<i32>().ok()?;
        let y = parts.next()?.parse::<i32>().ok()?;
        let width = parts.next()?.parse::<i32>().ok()?;
        let height = parts.next()?.parse::<i32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let rect = Rect::clip(x, y, width, height)?;
        Some(Self { pid, rect })
    }
}

/// Atomically publish the active focus target to `run_dir/focus`.
///
/// # Errors
/// Returns an error if writing or renaming `run_dir/focus` fails.
pub fn write_focus_file(run_dir: &Path, target: FocusTarget) -> io::Result<()> {
    atomic_write(&run_dir.join("focus"), target.encode().as_bytes())
}

/// Read the active focus target from `run_dir/focus`, if present and valid.
#[must_use]
pub fn read_focus_file(run_dir: &Path) -> Option<FocusTarget> {
    let text = read_bounded(&run_dir.join("focus"), MAX_FOCUS_BYTES)?;
    FocusTarget::parse(&text)
}

fn read_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = String::new();
    let mut limited = file.take(max_bytes + 1);
    limited.read_to_string(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    Some(buf)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("hatos-graphics-a11y-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    mod positive {
        use super::*;

        #[test]
        fn settings_round_trip_through_directory() {
            let dir = TempDir::new();
            let run = dir.path().join("run");
            let persist = dir.path().join("persist");
            fs::create_dir_all(&run).unwrap();
            let settings = AccessibilitySettings {
                theme: ContrastTheme::HighContrastDark,
                text_scale_percent: 175,
                reduced_motion: true,
            };
            settings.save_to_dir(&run, Some(&persist)).unwrap();
            assert_eq!(AccessibilitySettings::load_from_dir(&run, None), settings);
            // Deleting runtime falls back to persistent copy.
            fs::remove_file(run.join("accessibility")).unwrap();
            assert_eq!(
                AccessibilitySettings::load_from_dir(&run, Some(&persist)),
                settings
            );
        }

        #[test]
        fn scale_steps_advance_and_clamp() {
            assert_eq!(step_text_scale_up(100), 125);
            assert_eq!(step_text_scale_up(175), 200);
            assert_eq!(step_text_scale_up(200), 200);
            assert_eq!(step_text_scale_down(200), 175);
            assert_eq!(step_text_scale_down(125), 100);
            assert_eq!(step_text_scale_down(100), 100);
            assert_eq!(clamp_text_scale(50), 100);
            assert_eq!(clamp_text_scale(300), 200);
        }

        #[test]
        fn focus_target_round_trips() {
            let dir = TempDir::new();
            let target = FocusTarget {
                pid: 42,
                rect: Rect {
                    x: 32,
                    y: 131,
                    width: 467,
                    height: 214,
                },
            };
            write_focus_file(dir.path(), target).unwrap();
            assert_eq!(read_focus_file(dir.path()), Some(target));
        }

        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

            #[test]
            fn arbitrary_settings_round_trip(
                theme_idx in 0usize..4,
                scale in 100u16..=200,
                reduced_motion in any::<bool>(),
            ) {
                let settings = AccessibilitySettings {
                    theme: ContrastTheme::ALL[theme_idx],
                    text_scale_percent: scale,
                    reduced_motion,
                };
                prop_assert_eq!(AccessibilitySettings::parse(&settings.encode()), settings);
            }
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn invalid_settings_fall_back_to_defaults() {
            let parsed =
                AccessibilitySettings::parse("theme=neon\ntext_scale=bogus\nreduced_motion=yes\n");
            assert_eq!(parsed, AccessibilitySettings::default());
        }

        #[test]
        fn oversized_files_are_rejected() {
            let dir = TempDir::new();
            fs::write(dir.path().join("accessibility"), "a".repeat(1024)).unwrap();
            assert_eq!(
                AccessibilitySettings::load_from_dir(dir.path(), None),
                AccessibilitySettings::default()
            );
            fs::write(dir.path().join("focus"), "1 0 0 10 10 ".repeat(30)).unwrap();
            assert_eq!(read_focus_file(dir.path()), None);
        }

        #[test]
        fn malformed_focus_records_return_none() {
            for bad in ["", "abc 0 0 10 10", "1 0 0 0 10", "1 0 0 10 10 extra"] {
                assert_eq!(FocusTarget::parse(bad), None);
            }
        }
    }
}
