//! XDG Base Directory Specification path resolution and runtime directory helpers.
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

/// Default system-wide configuration search directories.
pub const DEFAULT_CONFIG_DIRS: &str = "/etc/xdg";
/// Default system-wide data search directories, ordered by precedence.
pub const DEFAULT_DATA_DIRS: &str = "/usr/local/share:/usr/share";
/// Default Wayland display socket name inside `XDG_RUNTIME_DIR`.
pub const DEFAULT_WAYLAND_DISPLAY: &str = "wayland-0";

/// Resolved XDG Base Directory paths for a session or process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseDirs {
    pub home: PathBuf,
    pub config_home: PathBuf,
    pub data_home: PathBuf,
    pub state_home: PathBuf,
    pub cache_home: PathBuf,
    pub runtime_dir: Option<PathBuf>,
    pub config_dirs: Vec<PathBuf>,
    pub data_dirs: Vec<PathBuf>,
}

impl BaseDirs {
    /// Resolve XDG Base Directory paths from the current process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var_os(key))
    }

    /// Resolve XDG Base Directory paths using a custom environment lookup function.
    ///
    /// Relative or empty paths are ignored per the XDG Base Directory Specification,
    /// falling back to spec-compliant defaults relative to `HOME` (or `/`).
    #[must_use]
    pub fn from_lookup<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        let home =
            absolute_env_path(lookup("HOME").as_deref()).unwrap_or_else(|| PathBuf::from("/"));
        Self::resolve_with_runtime(&home, None, lookup)
    }

    /// Build spec-compliant guest defaults for `home` and `uid`.
    #[must_use]
    pub fn guest_defaults(home: &Path, uid: u32) -> Self {
        let home = if home.is_absolute() {
            home.to_path_buf()
        } else {
            PathBuf::from("/")
        };
        Self {
            config_home: home.join(".config"),
            data_home: home.join(".local/share"),
            state_home: home.join(".local/state"),
            cache_home: home.join(".cache"),
            runtime_dir: Some(default_runtime_dir(uid)),
            config_dirs: parse_path_list(OsStr::new(DEFAULT_CONFIG_DIRS)),
            data_dirs: parse_path_list(OsStr::new(DEFAULT_DATA_DIRS)),
            home,
        }
    }

    /// Resolve XDG paths for a guest session, honoring valid absolute `XDG_*` values
    /// from `lookup` and falling back to [`Self::guest_defaults`] (guaranteeing
    /// `runtime_dir` is `Some`).
    #[must_use]
    pub fn resolve_guest<F>(home: &Path, uid: u32, lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        let effective_home = if home.is_absolute() {
            home
        } else {
            Path::new("/")
        };
        Self::resolve_with_runtime(effective_home, Some(default_runtime_dir(uid)), lookup)
    }

    fn resolve_with_runtime<F>(home: &Path, default_runtime: Option<PathBuf>, mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<OsString>,
    {
        let config_home = absolute_env_path(lookup("XDG_CONFIG_HOME").as_deref())
            .unwrap_or_else(|| home.join(".config"));
        let data_home = absolute_env_path(lookup("XDG_DATA_HOME").as_deref())
            .unwrap_or_else(|| home.join(".local/share"));
        let state_home = absolute_env_path(lookup("XDG_STATE_HOME").as_deref())
            .unwrap_or_else(|| home.join(".local/state"));
        let cache_home = absolute_env_path(lookup("XDG_CACHE_HOME").as_deref())
            .unwrap_or_else(|| home.join(".cache"));
        let runtime_dir =
            absolute_env_path(lookup("XDG_RUNTIME_DIR").as_deref()).or(default_runtime);

        let config_dirs = lookup("XDG_CONFIG_DIRS")
            .map(|val| parse_path_list(&val))
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| parse_path_list(OsStr::new(DEFAULT_CONFIG_DIRS)));
        let data_dirs = lookup("XDG_DATA_DIRS")
            .map(|val| parse_path_list(&val))
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| parse_path_list(OsStr::new(DEFAULT_DATA_DIRS)));

        Self {
            home: home.to_path_buf(),
            config_home,
            data_home,
            state_home,
            cache_home,
            runtime_dir,
            config_dirs,
            data_dirs,
        }
    }

    /// Return the configured `XDG_RUNTIME_DIR` or `/run/user/<uid>`.
    #[must_use]
    pub fn runtime_dir_or_default(&self, uid: u32) -> PathBuf {
        self.runtime_dir
            .clone()
            .unwrap_or_else(|| default_runtime_dir(uid))
    }

    /// Configuration search paths ordered from highest to lowest precedence.
    #[must_use]
    pub fn config_search_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::with_capacity(1 + self.config_dirs.len());
        paths.push(self.config_home.clone());
        paths.extend(self.config_dirs.iter().cloned());
        paths
    }

    /// Data search paths ordered from highest to lowest precedence.
    #[must_use]
    pub fn data_search_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::with_capacity(1 + self.data_dirs.len());
        paths.push(self.data_home.clone());
        paths.extend(self.data_dirs.iter().cloned());
        paths
    }

    /// Environment variable pairs representing these resolved XDG directories.
    #[must_use]
    pub fn env_pairs(&self) -> Vec<(&'static str, OsString)> {
        let mut pairs = vec![
            ("HOME", self.home.as_os_str().to_os_string()),
            (
                "XDG_CONFIG_HOME",
                self.config_home.as_os_str().to_os_string(),
            ),
            ("XDG_DATA_HOME", self.data_home.as_os_str().to_os_string()),
            ("XDG_STATE_HOME", self.state_home.as_os_str().to_os_string()),
            ("XDG_CACHE_HOME", self.cache_home.as_os_str().to_os_string()),
            ("XDG_CONFIG_DIRS", join_path_list(&self.config_dirs)),
            ("XDG_DATA_DIRS", join_path_list(&self.data_dirs)),
        ];
        if let Some(runtime) = &self.runtime_dir {
            pairs.push(("XDG_RUNTIME_DIR", runtime.as_os_str().to_os_string()));
        }
        pairs
    }

    /// Export all resolved XDG variables onto `command`.
    pub fn apply_to_command(&self, command: &mut Command) {
        for (key, value) in self.env_pairs() {
            command.env(key, value);
        }
    }
}

fn absolute_env_path(value: Option<&OsStr>) -> Option<PathBuf> {
    let value = value?;
    if value.is_empty() {
        return None;
    }
    let path = Path::new(value);
    path.is_absolute().then(|| path.to_path_buf())
}

fn parse_path_list(value: &OsStr) -> Vec<PathBuf> {
    value
        .to_string_lossy()
        .split(':')
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect()
}

fn join_path_list(paths: &[PathBuf]) -> OsString {
    let mut joined = OsString::new();
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            joined.push(":");
        }
        joined.push(path.as_os_str());
    }
    joined
}

/// Return the default home directory for the guest (`/root` if it exists, else `/`).
#[must_use]
pub fn default_guest_home() -> PathBuf {
    default_guest_home_in(Path::new("/"))
}

/// Testable helper for [`default_guest_home`] relative to `root_dir`.
#[must_use]
pub fn default_guest_home_in(root_dir: &Path) -> PathBuf {
    let root_home = root_dir.join("root");
    if root_home.is_dir() {
        root_home
    } else {
        root_dir.to_path_buf()
    }
}

/// Return the current process UID without unsafe FFI, falling back to `0`.
#[must_use]
pub fn current_uid() -> u32 {
    fs::metadata("/proc/self").map_or(0, |meta| meta.uid())
}

/// Return the standard XDG runtime directory path `/run/user/<uid>`.
#[must_use]
pub fn default_runtime_dir(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}"))
}

/// Create `path` as an `XDG_RUNTIME_DIR` with mode `0700`.
///
/// Rejects relative paths, symlinks, and non-directory targets. Ensures parent
/// directories exist and verifies that the final directory has exact mode `0700`.
///
/// # Errors
/// Returns an error if `path` is relative, points to a symlink or non-directory,
/// cannot be created, or cannot be set to mode `0700`.
pub fn ensure_runtime_dir(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "XDG_RUNTIME_DIR must be an absolute path",
        ));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "XDG_RUNTIME_DIR exists and is not a directory",
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path)?;
        }
        Err(error) => return Err(error),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    let verified = fs::symlink_metadata(path)?;
    if verified.file_type().is_symlink() || !verified.is_dir() {
        return Err(io::Error::other(
            "XDG_RUNTIME_DIR changed into a non-directory",
        ));
    }
    if (verified.mode() & 0o777) != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "XDG_RUNTIME_DIR permissions could not be locked to 0700",
        ));
    }
    Ok(())
}

/// Read `WAYLAND_DISPLAY` from the environment, falling back to `wayland-0` if missing or invalid.
#[must_use]
pub fn wayland_display_from_env() -> String {
    wayland_display_from_lookup(|key| std::env::var_os(key))
}

/// Read `WAYLAND_DISPLAY` using a custom lookup, falling back to `wayland-0` if missing or invalid.
#[must_use]
pub fn wayland_display_from_lookup<F>(mut lookup: F) -> String
where
    F: FnMut(&str) -> Option<OsString>,
{
    lookup("WAYLAND_DISPLAY")
        .and_then(|val| val.into_string().ok())
        .filter(|name| is_valid_wayland_display(name))
        .unwrap_or_else(|| DEFAULT_WAYLAND_DISPLAY.to_owned())
}

/// Validate that `name` is a safe single-component socket filename for `WAYLAND_DISPLAY`.
#[must_use]
pub fn is_valid_wayland_display(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

/// Join `runtime_dir` and `display` into the Wayland socket path.
#[must_use]
pub fn wayland_socket_path(runtime_dir: &Path, display: &str) -> PathBuf {
    runtime_dir.join(display)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_lookup(vars: &[(&str, &str)]) -> impl FnMut(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), OsString::from(*v)))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn from_lookup_uses_spec_defaults() {
        let dirs = BaseDirs::from_lookup(map_lookup(&[("HOME", "/home/alice")]));
        assert_eq!(dirs.home, Path::new("/home/alice"));
        assert_eq!(dirs.config_home, Path::new("/home/alice/.config"));
        assert_eq!(dirs.data_home, Path::new("/home/alice/.local/share"));
        assert_eq!(dirs.state_home, Path::new("/home/alice/.local/state"));
        assert_eq!(dirs.cache_home, Path::new("/home/alice/.cache"));
        assert_eq!(dirs.runtime_dir, None);
        assert_eq!(dirs.config_dirs, vec![PathBuf::from("/etc/xdg")]);
        assert_eq!(
            dirs.data_dirs,
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        );
    }

    #[test]
    fn from_lookup_ignores_empty_and_relative_paths() {
        let dirs = BaseDirs::from_lookup(map_lookup(&[
            ("HOME", "/home/alice"),
            ("XDG_CONFIG_HOME", "relative/config"),
            ("XDG_DATA_HOME", ""),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "/var/cache/alice"),
            ("XDG_RUNTIME_DIR", "run/user"),
            ("XDG_CONFIG_DIRS", "rel:/etc/xdg/hatos::/etc/xdg"),
            ("XDG_DATA_DIRS", "rel1:rel2"),
        ]));
        assert_eq!(dirs.config_home, Path::new("/home/alice/.config"));
        assert_eq!(dirs.data_home, Path::new("/home/alice/.local/share"));
        assert_eq!(dirs.state_home, Path::new("/home/alice/.local/state"));
        assert_eq!(dirs.cache_home, Path::new("/var/cache/alice"));
        assert_eq!(dirs.runtime_dir, None);
        assert_eq!(
            dirs.config_dirs,
            vec![PathBuf::from("/etc/xdg/hatos"), PathBuf::from("/etc/xdg")]
        );
        assert_eq!(
            dirs.data_dirs,
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        );
    }

    #[test]
    fn resolve_guest_provides_runtime_dir_and_honors_overrides() {
        let defaults = BaseDirs::resolve_guest(Path::new("/root"), 0, map_lookup(&[]));
        assert_eq!(defaults.home, Path::new("/root"));
        assert_eq!(defaults.runtime_dir, Some(PathBuf::from("/run/user/0")));
        assert_eq!(defaults.config_home, Path::new("/root/.config"));

        let custom = BaseDirs::resolve_guest(
            Path::new("/root"),
            0,
            map_lookup(&[("XDG_RUNTIME_DIR", "/run/custom")]),
        );
        assert_eq!(custom.runtime_dir, Some(PathBuf::from("/run/custom")));
    }

    #[test]
    fn search_paths_put_user_home_before_system_dirs() {
        let dirs = BaseDirs::guest_defaults(Path::new("/root"), 0);
        assert_eq!(
            dirs.config_search_paths(),
            vec![PathBuf::from("/root/.config"), PathBuf::from("/etc/xdg")]
        );
        assert_eq!(
            dirs.data_search_paths(),
            vec![
                PathBuf::from("/root/.local/share"),
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        );
    }

    #[test]
    fn env_pairs_and_apply_to_command_export_all_variables() {
        let dirs = BaseDirs::guest_defaults(Path::new("/root"), 0);
        let pairs = dirs.env_pairs();
        assert!(pairs.contains(&("HOME", OsString::from("/root"))));
        assert!(pairs.contains(&("XDG_RUNTIME_DIR", OsString::from("/run/user/0"))));
        assert!(pairs.contains(&("XDG_CONFIG_HOME", OsString::from("/root/.config"))));
        assert!(pairs.contains(&("XDG_DATA_HOME", OsString::from("/root/.local/share"))));
        assert!(pairs.contains(&("XDG_STATE_HOME", OsString::from("/root/.local/state"))));
        assert!(pairs.contains(&("XDG_CACHE_HOME", OsString::from("/root/.cache"))));
        assert!(pairs.contains(&("XDG_CONFIG_DIRS", OsString::from("/etc/xdg"))));
        assert!(pairs.contains(&(
            "XDG_DATA_DIRS",
            OsString::from("/usr/local/share:/usr/share")
        )));

        let mut cmd = Command::new("/bin/true");
        dirs.apply_to_command(&mut cmd);
        let envs: HashMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_os_string(), v?.to_os_string())))
            .collect();
        assert_eq!(
            envs.get(OsStr::new("XDG_RUNTIME_DIR")),
            Some(&OsString::from("/run/user/0"))
        );
    }

    #[test]
    fn default_guest_home_in_checks_root_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(default_guest_home_in(dir.path()), dir.path());
        fs::create_dir(dir.path().join("root")).unwrap();
        assert_eq!(default_guest_home_in(dir.path()), dir.path().join("root"));
    }

    #[test]
    fn ensure_runtime_dir_creates_0700_and_tightens_existing_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("run/user/0");
        ensure_runtime_dir(&runtime).unwrap();
        let meta = fs::symlink_metadata(&runtime).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.mode() & 0o777, 0o700);

        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_runtime_dir(&runtime).unwrap();
        let tightened = fs::symlink_metadata(&runtime).unwrap();
        assert_eq!(tightened.mode() & 0o777, 0o700);
    }

    #[test]
    fn ensure_runtime_dir_rejects_relative_file_and_symlink() {
        assert!(ensure_runtime_dir(Path::new("relative/run")).is_err());

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert!(ensure_runtime_dir(&file).is_err());

        let target = dir.path().join("real");
        fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(ensure_runtime_dir(&link).is_err());
    }

    #[test]
    fn wayland_display_validation_rejects_traversal_and_empty() {
        assert_eq!(wayland_display_from_lookup(map_lookup(&[])), "wayland-0");
        assert_eq!(
            wayland_display_from_lookup(map_lookup(&[("WAYLAND_DISPLAY", "wayland-1")])),
            "wayland-1"
        );
        for bad in ["", ".", "..", "../wayland-0", "sub/wayland-0", "a\0b"] {
            assert_eq!(
                wayland_display_from_lookup(map_lookup(&[("WAYLAND_DISPLAY", bad)])),
                "wayland-0",
                "should reject {bad:?}"
            );
        }
        assert_eq!(
            wayland_socket_path(Path::new("/run/user/0"), "wayland-0"),
            Path::new("/run/user/0/wayland-0")
        );
    }
}
