use std::{
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

struct Output {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn contents(mut file: File) -> String {
    use std::io::Read;
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut result = String::new();
    file.read_to_string(&mut result).unwrap();
    result
}

fn run(args: &[&str], input: &[u8], cwd: &Path, deadline: Instant) -> Output {
    assert!(Instant::now() < deadline, "shell test exceeded deadline");
    let mut stdin = tempfile::tempfile().unwrap();
    stdin.write_all(input).unwrap();
    stdin.seek(SeekFrom::Start(0)).unwrap();
    let stdout = tempfile::tempfile().unwrap();
    let stderr = tempfile::tempfile().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hatos-shell"))
        .args(args)
        .current_dir(cwd)
        .env(
            "PATH",
            if args == ["--command", "false"] {
                Path::new("/bin")
            } else {
                cwd
            },
        )
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout.try_clone().unwrap()))
        .stderr(Stdio::from(stderr.try_clone().unwrap()))
        .spawn()
        .unwrap();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("shell exceeded deadline");
        }
        std::thread::yield_now();
    };
    Output {
        status,
        stdout: contents(stdout),
        stderr: contents(stderr),
    }
}

mod positive {
    use super::*;

    #[test]
    fn ls_prints_sorted_entries() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("z"), "").unwrap();
        fs::write(dir.path().join("a"), "").unwrap();
        let out = run(&["--command", "ls"], b"", dir.path(), deadline);
        assert!(out.status.success());
        assert_eq!(out.stdout, "./a\n./z\n");
    }

    #[test]
    fn cat_prints_file_contents() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file"), "first\nsecond\n").unwrap();
        let out = run(&["--command", "cat file"], b"", dir.path(), deadline);
        assert!(out.status.success());
        assert_eq!(out.stdout, "first\nsecond\n");
    }

    #[test]
    fn cd_then_pwd_in_one_session() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("child")).unwrap();
        let out = run(&[], b"cd child\npwd\nexit\n", dir.path(), deadline);
        assert!(out.status.success());
        assert!(
            out.stdout
                .contains(&format!("hatos> {}\n", dir.path().join("child").display()))
        );
    }

    #[test]
    fn pid_and_uname_succeed() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let pid = run(&["--command", "pid"], b"", dir.path(), deadline);
        assert!(pid.status.success());
        assert!(
            pid.stdout
                .trim()
                .strip_prefix("PID ")
                .unwrap()
                .parse::<u32>()
                .unwrap()
                > 0
        );
        let uname = run(&["--command", "uname"], b"", dir.path(), deadline);
        assert!(uname.status.success());
        assert!(uname.stdout.starts_with("Linux version "));
    }

    #[test]
    fn every_command_in_help_is_handled_internally() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let help = run(&["--command", "help"], b"", dir.path(), deadline);
        assert!(help.status.success());
        assert!(help.stdout.contains("cpuinfo"));
        let cat = run(&["--command", "cat"], b"", dir.path(), deadline);
        assert_eq!(cat.stderr, "usage: cat PATH\n");
        assert!(!cat.status.success());
        let reboot = run(&["--command", "reboot"], b"", dir.path(), deadline);
        assert!(reboot.status.success());
        assert_eq!(
            reboot.stderr,
            "Only available when running as guest PID 1\n"
        );
        let names = help
            .stdout
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>();
        assert_ne!(names, [] as [&str; 0]);
        for name in names {
            let out = run(&["--command", name], b"", dir.path(), deadline);
            assert!(
                !out.stderr.contains("No such file"),
                "{name}: {}",
                out.stderr
            );
        }
    }
}

mod negative {
    use super::*;

    #[test]
    fn command_mode_exit_codes() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let missing = run(
            &["--command", "hatos-nonexistent-command"],
            b"",
            dir.path(),
            deadline,
        );
        assert!(!missing.status.success());
        assert!(missing.stderr.contains("No such file or directory"));
        let failed = run(&["--command", "false"], b"", dir.path(), deadline);
        assert_eq!(failed.status.code(), Some(1));
        assert_eq!(failed.stderr, "false: exit status: 1\n");
        for command in ["cat missing", "ls missing", "cd missing"] {
            let out = run(&["--command", command], b"", dir.path(), deadline);
            assert!(!out.status.success(), "{command}");
            assert!(!out.stderr.is_empty(), "{command}");
        }
    }

    #[test]
    fn nul_byte_in_a_command_is_an_error_not_a_panic() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let out = run(&[], b"bad\0command\nexit\n", dir.path(), deadline);
        assert!(out.status.success());
        assert_ne!(out.stderr, "");
        assert!(!out.stderr.contains("panicked"));
    }
    #[test]
    fn interactive_session_survives_errors_and_continues() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let out = run(
            &[],
            b"cat missing\necho still-here\nexit\n",
            dir.path(),
            deadline,
        );
        assert!(out.status.success());
        assert_ne!(out.stderr, "");
        assert!(out.stdout.contains("hatos> still-here\n"));
    }
}

mod robustness {
    use super::*;

    #[test]
    fn command_flag_without_a_value_falls_through_to_interactive_mode() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let out = run(&["--command"], b"", dir.path(), deadline);
        assert!(out.status.success());
        assert!(out.stdout.contains("hatos> "));
    }

    #[test]
    fn quoting_and_pipes_are_not_interpreted() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        for (command, expected) in [
            ("echo \"a  b\"", "\"a b\"\n"),
            ("echo a | cat", "a | cat\n"),
        ] {
            let out = run(&["--command", command], b"", dir.path(), deadline);
            assert!(out.status.success());
            assert_eq!(out.stdout, expected);
        }
    }

    #[test]
    fn very_long_line_is_handled() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let payload = "x".repeat(1_000_000);
        let input = format!("echo {payload}\nexit\n");
        let out = run(&[], input.as_bytes(), dir.path(), deadline);
        assert!(out.status.success());
        assert!(out.stdout.contains(&format!("hatos> {payload}\n")));
    }

    #[test]
    fn eof_without_newline_still_runs_the_last_command() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let dir = tempfile::tempdir().unwrap();
        let out = run(&[], b"echo last-command", dir.path(), deadline);
        assert!(out.status.success());
        assert!(out.stdout.contains("hatos> last-command\n"));
    }
}
