//! Host Git oracle helpers with isolated configuration.
use std::{
    path::Path,
    process::{Command, Output},
};

pub fn run(dir: &Path, program: &str, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    if program == "git" {
        command.args([
            "-c",
            "core.abbrev=7",
            "-c",
            "diff.renames=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "-c",
            "init.defaultObjectFormat=sha1",
            "-c",
            "init.defaultBranch=main",
        ]);
    }
    command.args(args).current_dir(dir);
    for (name, _) in std::env::vars_os() {
        let name_str = name.to_string_lossy();
        if name_str.starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Author")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "Committer")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("LC_ALL", "C")
        .env("TZ", "UTC");
    command.output().expect("run command")
}

pub fn ok(dir: &Path, program: &str, args: &[&str]) -> Output {
    let output = run(dir, program, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}
