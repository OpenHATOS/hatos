//! Static launcher for the Firefox Hat Rack package (specs/001-firefox-on-hatos, task T057).
//!
//! Hat Rack starts `bin/firefox` from the package payload. This program links no library and
//! uses only the standard library, so it runs as a static x86-64 musl executable. It finds the
//! payload root from its own path, checks the run-time files that `scripts/firefox_payload_check.py`
//! listed, sets the library, schema, font and data paths, and `exec`s the Firefox binary itself.
//! The binary's `PT_INTERP` is `/lib/ld-musl-x86_64.so.1`, which the guest does not have. The kernel
//! finds the package's copy beside the binary (ADR 0008), so `/proc/self/exe` is the binary, and
//! Firefox's content processes, which start by executing `/proc/self/exe`, run the same way.
//! Arguments pass through unchanged.
//!
//! Built and unit-tested by `scripts/build-firefox-package.sh`. Run the tests with
//! `rustc --edition 2024 --test config/firefox/launcher.rs -o /tmp/t && /tmp/t`.
#![forbid(unsafe_code)]

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, ErrorKind},
    os::unix::process::CommandExt,
    path::{Component, Path, PathBuf},
    process::{Command, ExitCode},
};

/// The Firefox binary, unmodified from the pinned Alpine archive (FR-025).
const BINARY: &str = "firefox-esr/firefox-esr";
/// Written by the payload gate: one payload-relative path per line.
const REQUIRED_FILES: &str = "share/hatos/required-files.txt";
/// How many missing files the message names. The rest are counted.
const NAMED_MISSING: usize = 5;

/// The payload root for a launcher at `<root>/bin/firefox`, or `None` for any other path.
fn payload_root(executable: &Path) -> Option<PathBuf> {
    let bin = executable.parent()?;
    if executable.file_name()? != "firefox" || bin.file_name()? != "bin" {
        return None;
    }
    Some(bin.parent()?.to_path_buf())
}

/// Payload-relative paths from the required list that are not regular files under `root`.
fn missing_files(root: &Path, list: &str) -> Vec<String> {
    list.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter(|line| {
            let relative = Path::new(line);
            let safe = relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)));
            !(safe && root.join(relative).is_file())
        })
        .map(str::to_owned)
        .collect()
}

/// The variables HATOS sets for every start. Each path is inside the payload, so the package
/// never reads a base file (FR-024a). `XDG_DATA_DIRS` keeps the caller's directories after
/// the payload's own.
fn environment(root: &Path, inherited_data_dirs: Option<&OsStr>) -> Vec<(OsString, OsString)> {
    let share = root.join("share");
    let mut data_dirs = share.as_os_str().to_owned();
    data_dirs.push(":");
    match inherited_data_dirs {
        Some(value) if !value.is_empty() => data_dirs.push(value),
        _ => data_dirs.push("/usr/local/share:/usr/share"),
    }
    vec![
        // Fontconfig cannot find its default file on the guest; the payload carries one (R14, item 6).
        (
            "FONTCONFIG_FILE".into(),
            root.join("etc/fonts/fonts.conf").into_os_string(),
        ),
        // ICU reads its data file from /usr/share/icu/<version> unless ICU_DATA says otherwise. The
        // guest has no /usr/share/icu, so Firefox's date and locale data fails to load. The payload
        // carries the file under share/icu/78.3 (icu-data-en 78.3-r0 in packages.lock). HATOS: issue #487.
        ("ICU_DATA".into(), share.join("icu/78.3").into_os_string()),
        // Settings schemas and other data from the payload (R14, item 8: not measured separately).
        ("XDG_DATA_DIRS".into(), data_dirs),
        (
            "GSETTINGS_SCHEMA_DIR".into(),
            share.join("glib-2.0/schemas").into_os_string(),
        ),
        // No crash report is sent from the package (research R7).
        ("MOZ_CRASHREPORTER_DISABLE".into(), "1".into()),
        // The loader's library search path: the binary's directory, then the payload's lib. It is
        // set, not inherited, so no library from the base image or the caller's environment is
        // searched (FR-024a). The loader reads this variable in place of `--library-path` (ADR 0008).
        (
            "LD_LIBRARY_PATH".into(),
            format!(
                "{}:{}",
                root.join("firefox-esr").display(),
                root.join("lib").display()
            )
            .into(),
        ),
    ]
}

/// The Firefox binary and the caller's arguments, unchanged.
fn command_line(root: &Path, arguments: Vec<OsString>) -> (PathBuf, Vec<OsString>) {
    (root.join(BINARY), arguments)
}

/// The message for a start that cannot proceed. It names the missing files and says the
/// profile is kept, so the user knows reinstalling is safe.
fn start_message(missing: &[String]) -> String {
    let named = missing
        .iter()
        .take(NAMED_MISSING)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let more = missing.len().saturating_sub(NAMED_MISSING);
    let tail = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!(
        "Firefox cannot start: {} file(s) of the Firefox package are missing: {named}{tail}. \
         Reinstall it with `rack remove firefox` and `rack install firefox`. \
         Your browser profile is kept.",
        missing.len()
    )
}

/// Checks that the payload under `root` holds every file on its required list (T064). The error
/// is the one-line message for a start that cannot proceed; it names the missing files, or says the
/// list itself is missing.
fn check_payload(root: &Path) -> Result<(), String> {
    let list = fs::read_to_string(root.join(REQUIRED_FILES)).map_err(|error| {
        let reason = match error.kind() {
            ErrorKind::NotFound => "the package list is missing".to_owned(),
            _ => error.to_string(),
        };
        format!("Firefox cannot start: {reason}. Reinstall Firefox with rack.")
    })?;
    let missing = missing_files(root, &list);
    if missing.is_empty() {
        Ok(())
    } else {
        Err(start_message(&missing))
    }
}

fn run() -> Result<(), String> {
    let executable = env::current_exe().map_err(|error| {
        format!("Firefox cannot start: this program's path is unknown ({error})")
    })?;
    let root = payload_root(&executable).ok_or_else(|| {
        format!(
            "Firefox cannot start: {} is not bin/firefox inside a Firefox package",
            executable.display()
        )
    })?;
    check_payload(&root)?;

    let (program, arguments) = command_line(&root, env::args_os().skip(1).collect());
    let inherited = env::var_os("XDG_DATA_DIRS");
    let mut command = Command::new(&program);
    command.args(&arguments);
    for (name, value) in environment(&root, inherited.as_deref()) {
        command.env(name, value);
    }
    // `exec` replaces this process, so signals and the exit status reach Firefox directly.
    let error: io::Error = command.exec();
    Err(format!(
        "Firefox cannot start: {} did not run ({error})",
        program.display()
    ))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let path = env::temp_dir().join(format!("hatos-launcher-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch directory");
        path
    }

    #[test]
    fn root_is_the_parent_of_bin_for_the_installed_launcher() {
        let exe = Path::new("/var/lib/hatos/rack/objects/abc/payload/bin/firefox");
        assert_eq!(
            payload_root(exe),
            Some(PathBuf::from("/var/lib/hatos/rack/objects/abc/payload"))
        );
    }

    #[test]
    fn other_locations_are_not_a_package_root() {
        assert_eq!(payload_root(Path::new("/tmp/x/notbin/firefox")), None);
        assert_eq!(payload_root(Path::new("/tmp/x/bin/firefox-esr")), None);
        assert_eq!(payload_root(Path::new("firefox")), None);
    }

    #[test]
    fn missing_files_names_each_absent_file_and_skips_comments() {
        let root = scratch("missing");
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::write(root.join("lib/present.so"), b"x").unwrap();
        let list = "# comment\n\nlib/present.so\nlib/absent.so\n../escape\n";

        let missing = missing_files(&root, list);

        assert_eq!(
            missing,
            vec!["lib/absent.so".to_owned(), "../escape".to_owned()]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_directory_in_the_list_is_not_a_file() {
        let root = scratch("directory");
        fs::create_dir_all(root.join("lib")).unwrap();
        assert_eq!(missing_files(&root, "lib\n"), vec!["lib".to_owned()]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn environment_points_at_the_payload_and_keeps_inherited_data_dirs() {
        let root = Path::new("/p");
        let env = environment(root, Some(OsStr::new("/home/u/.local/share")));
        let get = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        assert_eq!(
            get("FONTCONFIG_FILE"),
            OsString::from("/p/etc/fonts/fonts.conf")
        );
        assert_eq!(
            get("XDG_DATA_DIRS"),
            OsString::from("/p/share:/home/u/.local/share")
        );
        assert_eq!(
            get("GSETTINGS_SCHEMA_DIR"),
            OsString::from("/p/share/glib-2.0/schemas")
        );
        assert_eq!(get("ICU_DATA"), OsString::from("/p/share/icu/78.3"));
        assert_eq!(get("MOZ_CRASHREPORTER_DISABLE"), OsString::from("1"));
        // The loader reads its library path from the environment when the kernel runs it as the
        // binary's interpreter (ADR 0008). Children inherit it.
        assert_eq!(
            get("LD_LIBRARY_PATH"),
            OsString::from("/p/firefox-esr:/p/lib")
        );
    }

    #[test]
    fn data_dirs_fall_back_to_the_system_directories_when_unset() {
        let env = environment(Path::new("/p"), None);
        let data = env
            .iter()
            .find(|(key, _)| key == "XDG_DATA_DIRS")
            .map(|(_, value)| value.clone())
            .unwrap();
        assert_eq!(data, OsString::from("/p/share:/usr/local/share:/usr/share"));
    }

    #[test]
    fn command_runs_the_binary_directly_and_passes_arguments() {
        let root = Path::new("/p");
        let (program, arguments) = command_line(root, vec!["--headless".into(), "x".into()]);
        // The kernel finds the loader beside the binary (ADR 0008), so /proc/self/exe is the binary.
        assert_eq!(program, PathBuf::from("/p/firefox-esr/firefox-esr"));
        assert_eq!(
            arguments,
            vec![OsString::from("--headless"), OsString::from("x")]
        );
    }

    #[test]
    fn start_message_names_missing_files_and_keeps_the_profile() {
        let missing: Vec<String> = (0..7).map(|index| format!("lib/m{index}.so")).collect();
        let message = start_message(&missing);
        assert!(
            message.starts_with("Firefox cannot start: 7 file(s)"),
            "{message}"
        );
        assert!(message.contains("lib/m0.so, lib/m1.so"), "{message}");
        assert!(message.contains("and 2 more"), "{message}");
        assert!(message.contains("profile is kept"), "{message}");
    }

    #[test]
    fn start_message_for_one_missing_file_has_no_count_tail() {
        let message = start_message(&["lib/libmissing.so.1".to_owned()]);
        assert!(message.contains(": lib/libmissing.so.1."), "{message}");
        assert!(!message.contains("more"), "{message}");
    }

    /// A payload root with the required list written, and every listed file created except
    /// `skip`. The list names the binary, one library and the fonts file.
    fn payload_with_list(name: &str, skip: Option<&str>) -> PathBuf {
        let root = scratch(name);
        let listed = [
            "firefox-esr/firefox-esr",
            "lib/libc.musl-x86_64.so.1",
            "etc/fonts/fonts.conf",
        ];
        fs::create_dir_all(root.join("share/hatos")).unwrap();
        fs::write(root.join(REQUIRED_FILES), listed.join("\n") + "\n").unwrap();
        for relative in listed {
            if Some(relative) == skip {
                continue;
            }
            fs::create_dir_all(root.join(relative).parent().unwrap()).unwrap();
            fs::write(root.join(relative), b"x").unwrap();
        }
        root
    }

    #[test]
    fn a_complete_payload_passes_the_start_check() {
        let root = payload_with_list("complete", None);
        assert_eq!(check_payload(&root), Ok(()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_library_is_named_in_one_line_and_refuses_the_start() {
        let root = payload_with_list("library", Some("lib/libc.musl-x86_64.so.1"));
        let message = check_payload(&root).expect_err("a missing library must refuse the start");
        assert!(
            message.starts_with("Firefox cannot start: 1 file(s)"),
            "{message}"
        );
        assert!(message.contains("lib/libc.musl-x86_64.so.1"), "{message}");
        assert!(
            !message.contains('\n'),
            "the message must be one line: {message:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_binary_is_named_and_refuses_the_start() {
        let root = payload_with_list("binary", Some("firefox-esr/firefox-esr"));
        let message = check_payload(&root).expect_err("a missing binary must refuse the start");
        assert!(message.contains("firefox-esr/firefox-esr"), "{message}");
        assert!(message.contains("rack install firefox"), "{message}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_package_list_says_to_reinstall() {
        let root = scratch("no-list");
        let message = check_payload(&root).expect_err("no list means no start");
        assert_eq!(
            message,
            "Firefox cannot start: the package list is missing. Reinstall Firefox with rack."
        );
        fs::remove_dir_all(root).unwrap();
    }
}
