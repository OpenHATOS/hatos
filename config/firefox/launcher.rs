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
/// The fontconfig template the package carries (T079). The launcher writes a copy for this install.
const FONTCONFIG_TEMPLATE: &str = "etc/fonts/hatos-fonts.conf";
/// The placeholder in the template for the package root.
const PAYLOAD_PLACEHOLDER: &str = "@PAYLOAD@";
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

/// The directory for the fontconfig copy: `$XDG_CACHE_HOME`, or `$HOME/.cache`, when either is an
/// absolute path (the XDG base directory rule). `None` when neither is.
fn cache_home(xdg_cache: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    match (xdg_cache, home) {
        (Some(xdg), _) if Path::new(xdg).is_absolute() => Some(PathBuf::from(xdg)),
        (_, Some(home)) if Path::new(home).is_absolute() => Some(Path::new(home).join(".cache")),
        _ => None,
    }
}

/// The template with the package root in place of its placeholder. The root is XML-escaped, so a
/// path with an ampersand or a quote still gives a well-formed file.
fn fontconfig_text(template: &str, root: &Path) -> Result<String, String> {
    let root = root.to_str().ok_or_else(|| {
        format!(
            "Firefox cannot start: the package path {} is not text, so its font configuration cannot be written",
            root.display()
        )
    })?;
    let escaped: String = root
        .chars()
        .map(|character| match character {
            '&' => "&amp;".to_owned(),
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            '"' => "&quot;".to_owned(),
            '\'' => "&apos;".to_owned(),
            other => other.to_string(),
        })
        .collect();
    Ok(template.replace(PAYLOAD_PLACEHOLDER, &escaped))
}

/// Writes the fontconfig copy for the package under `root` into `cache` and returns its path (T079).
/// The copy is written under a temporary name and renamed into place, so Firefox never reads a
/// partly written file. Fontconfig then reads the package's fonts and its own cache, and nothing else.
fn write_fontconfig(root: &Path, cache: &Path) -> Result<PathBuf, String> {
    let template = fs::read_to_string(root.join(FONTCONFIG_TEMPLATE)).map_err(|error| {
        format!("Firefox cannot start: the font configuration of the package cannot be read ({error}). Reinstall Firefox with rack.")
    })?;
    let text = fontconfig_text(&template, root)?;
    let directory = cache.join("hatos-firefox");
    let fail = |step: &str, error: io::Error| {
        format!("Firefox cannot start: the font configuration cannot be {step} in {} ({error})", directory.display())
    };
    fs::create_dir_all(&directory).map_err(|error| fail("prepared", error))?;
    let target = directory.join("fonts.conf");
    let partial = directory.join(format!("fonts.conf.{}", std::process::id()));
    fs::write(&partial, text).map_err(|error| fail("written", error))?;
    fs::rename(&partial, &target).map_err(|error| fail("installed", error))?;
    Ok(target)
}

/// The variables HATOS sets for every start. Each path is inside the payload, or is the fontconfig
/// copy written for this start, so the package never reads a base file (FR-024a). `XDG_DATA_DIRS`
/// keeps the caller's directories after the payload's own.
fn environment(
    root: &Path,
    inherited_data_dirs: Option<&OsStr>,
    fontconfig: &Path,
) -> Vec<(OsString, OsString)> {
    let share = root.join("share");
    let mut data_dirs = share.as_os_str().to_owned();
    data_dirs.push(":");
    match inherited_data_dirs {
        Some(value) if !value.is_empty() => data_dirs.push(value),
        _ => data_dirs.push("/usr/local/share:/usr/share"),
    }
    vec![
        // Fontconfig cannot find its default file on the guest, and Alpine's would read the base's
        // /usr/share/fonts. HATOS: the copy written for this start from the package's template, which
        // maps the generic families to DejaVu (R14, item 6; T079, FR-024a). Not FONTCONFIG_SYSROOT: it
        // moved the cache into the package and Firefox crashed (docs/firefox.md).
        ("FONTCONFIG_FILE".into(), fontconfig.as_os_str().to_owned()),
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
        // HATOS: Firefox's Wayland proxy exits at once in the COSMIC session (#601). The browser
        // then fails with "we don't have any display". This switch runs the browser without the
        // proxy; it is the documented workaround from docs/firefox.md.
        ("MOZ_DISABLE_WAYLAND_PROXY".into(), "1".into()),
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
    let cache = cache_home(
        env::var_os("XDG_CACHE_HOME").as_deref(),
        env::var_os("HOME").as_deref(),
    )
    .ok_or_else(|| {
        "Firefox cannot start: neither XDG_CACHE_HOME nor HOME is an absolute path, so the font configuration has no directory".to_owned()
    })?;
    let fontconfig = write_fontconfig(&root, &cache)?;

    let (program, arguments) = command_line(&root, env::args_os().skip(1).collect());
    let inherited = env::var_os("XDG_DATA_DIRS");
    let mut command = Command::new(&program);
    command.args(&arguments);
    for (name, value) in environment(&root, inherited.as_deref(), &fontconfig) {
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
        let fontconfig = Path::new("/home/u/.cache/hatos-firefox/fonts.conf");
        let env = environment(root, Some(OsStr::new("/home/u/.local/share")), fontconfig);
        let get = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        // The copy written for this start, not the template and not a sysroot (see environment).
        assert_eq!(
            get("FONTCONFIG_FILE"),
            OsString::from("/home/u/.cache/hatos-firefox/fonts.conf")
        );
        assert!(env.iter().all(|(key, _)| key != "FONTCONFIG_SYSROOT"));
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
        assert_eq!(get("MOZ_DISABLE_WAYLAND_PROXY"), OsString::from("1"));
        // The loader reads its library path from the environment when the kernel runs it as the
        // binary's interpreter (ADR 0008). Children inherit it.
        assert_eq!(
            get("LD_LIBRARY_PATH"),
            OsString::from("/p/firefox-esr:/p/lib")
        );
    }

    #[test]
    fn data_dirs_fall_back_to_the_system_directories_when_unset() {
        let env = environment(Path::new("/p"), None, Path::new("/c/fonts.conf"));
        let data = env
            .iter()
            .find(|(key, _)| key == "XDG_DATA_DIRS")
            .map(|(_, value)| value.clone())
            .unwrap();
        assert_eq!(data, OsString::from("/p/share:/usr/local/share:/usr/share"));
    }

    #[test]
    fn the_cache_is_xdg_cache_home_then_home_when_they_are_absolute() {
        assert_eq!(
            cache_home(Some(OsStr::new("/c")), Some(OsStr::new("/h"))),
            Some(PathBuf::from("/c"))
        );
        assert_eq!(
            cache_home(Some(OsStr::new("relative")), Some(OsStr::new("/h"))),
            Some(PathBuf::from("/h/.cache"))
        );
        assert_eq!(
            cache_home(None, Some(OsStr::new("/h"))),
            Some(PathBuf::from("/h/.cache"))
        );
        assert_eq!(cache_home(None, Some(OsStr::new("h"))), None);
        assert_eq!(cache_home(None, None), None);
    }

    #[test]
    fn the_template_gets_the_package_root_and_the_root_is_escaped() {
        let template = "<dir>@PAYLOAD@/share/fonts</dir><include>@PAYLOAD@/etc/fonts/conf.d</include>";
        let text = fontconfig_text(template, Path::new("/var/a&b/<root>")).unwrap();
        assert_eq!(
            text,
            "<dir>/var/a&amp;b/&lt;root&gt;/share/fonts</dir>\
             <include>/var/a&amp;b/&lt;root&gt;/etc/fonts/conf.d</include>"
        );
        assert_eq!(fontconfig_text("<fontconfig/>", Path::new("/p")).unwrap(), "<fontconfig/>");
    }

    #[test]
    fn the_copy_is_written_into_the_cache_and_replaces_any_earlier_copy() {
        let root = scratch("fontconfig-root");
        let cache = scratch("fontconfig-cache");
        fs::create_dir_all(root.join("etc/fonts")).unwrap();
        fs::write(
            root.join(FONTCONFIG_TEMPLATE),
            "<fontconfig><dir>@PAYLOAD@/share/fonts</dir></fontconfig>",
        )
        .unwrap();
        let first = write_fontconfig(&root, &cache).unwrap();
        assert_eq!(first, cache.join("hatos-firefox/fonts.conf"));
        assert_eq!(
            fs::read_to_string(&first).unwrap(),
            format!("<fontconfig><dir>{}/share/fonts</dir></fontconfig>", root.display())
        );
        let second = write_fontconfig(&root, &cache).unwrap();
        assert_eq!(second, first);
        let leftovers = fs::read_dir(cache.join("hatos-firefox"))
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_name() != "fonts.conf")
            .count();
        assert_eq!(leftovers, 0, "no temporary copy is left behind");
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn a_missing_template_is_a_clear_start_failure() {
        let root = scratch("fontconfig-missing");
        let error = write_fontconfig(&root, &root).unwrap_err();
        assert!(error.starts_with("Firefox cannot start: the font configuration of the package"), "{error}");
        fs::remove_dir_all(root).unwrap();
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
            "etc/fonts/hatos-fonts.conf",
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
