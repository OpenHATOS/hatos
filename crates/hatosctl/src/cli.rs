use crate::{logs::LogOptions, timespec::parse_time_arg};
pub const USAGE: &str = "usage: hatosctl status [UNIT] | start/stop/restart UNIT | isolate TARGET | logs [UNIT] [-f|--follow] [-n N|--lines N] [--grep PATTERN [-i|--ignore-case]] [--stream LIST] [--since TIME] [--until TIME] | play --video <src> [--audio <src>] [--fps N] [--seconds N] | update status|check|fetch|trust FILE|stage [FILE|-]|trial|confirm|rollback|bench|release | poweroff | reboot";
#[derive(Debug)]
pub enum Command {
    Logs(LogOptions),
    Play(Vec<String>),
    Update(Vec<String>),
    Other {
        command: String,
        unit: Option<String>,
    },
}
pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let command = args.next().unwrap_or_else(|| "status".into());
    if command == "play" {
        return Ok(Command::Play(args.collect()));
    }
    if command == "update" {
        return Ok(Command::Update(args.collect()));
    }
    let mut opts = LogOptions::default();
    let mut end = false;
    while let Some(arg) = args.next() {
        if !end && arg == "--" {
            end = true;
            continue;
        }
        if !end && arg.starts_with('-') {
            if command != "logs" {
                return Err(USAGE.into());
            }
            let (name, inline) = if let Some((n, v)) = arg.split_once('=') {
                (n, Some(v))
            } else if arg.starts_with("-n") && arg.len() > 2 {
                ("-n", Some(&arg[2..]))
            } else {
                (arg.as_str(), None)
            };
            match name {
                "-f" | "--follow" if inline.is_none() && !opts.follow => opts.follow = true,
                "-i" | "--ignore-case" if inline.is_none() && !opts.ignore_case => {
                    opts.ignore_case = true;
                }
                "-n" | "--lines" | "--grep" | "--stream" | "--since" | "--until" => {
                    let value = inline
                        .map(str::to_owned)
                        .or_else(|| args.next())
                        .ok_or_else(|| format!("{name} requires a value"))?;
                    match name {
                        "-n" | "--lines" if opts.lines.is_none() => {
                            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                                return Err("lines must be a non-negative decimal integer".into());
                            }
                            opts.lines = Some(value.parse().map_err(|_| "invalid lines count")?);
                        }
                        "--grep" if opts.grep.is_none() => opts.grep = Some(value),
                        "--stream" if opts.streams.is_none() => {
                            let streams: Vec<_> = value.split(',').map(str::to_owned).collect();
                            if streams
                                .iter()
                                .any(|s| !["stdout", "stderr", "manager"].contains(&s.as_str()))
                            {
                                return Err(
                                    "invalid stream; valid values: stdout, stderr, manager".into(),
                                );
                            }
                            opts.streams = Some(streams);
                        }
                        "--since" if opts.since.is_none() => {
                            opts.since = Some(parse_time_arg(&value)?);
                        }
                        "--until" if opts.until.is_none() => {
                            opts.until = Some(parse_time_arg(&value)?);
                        }
                        _ => return Err(format!("repeated option: {name}")),
                    }
                }
                _ => return Err(USAGE.into()),
            }
        } else if opts.unit.is_none() {
            opts.unit = Some(arg);
        } else {
            return Err(USAGE.into());
        }
    }
    if command == "logs" {
        if opts.ignore_case && opts.grep.is_none() {
            return Err("--ignore-case requires --grep".into());
        }
        Ok(Command::Logs(opts))
    } else if command == "status"
        || ((command == "poweroff" || command == "reboot") && opts.unit.is_none())
        || (["start", "stop", "restart", "isolate"].contains(&command.as_str())
            && opts.unit.is_some())
    {
        Ok(Command::Other {
            command,
            unit: opts.unit,
        })
    } else {
        Err(USAGE.into())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn p(s: &[&str]) -> Result<Command, String> {
        parse(s.iter().map(ToString::to_string))
    }
    #[test]
    fn parse_accepts_every_documented_form() {
        for (input, expected_command, expected_unit) in [
            (&[][..], "status", None),
            (&["status"][..], "status", None),
            (
                &["status", "sshd.service"][..],
                "status",
                Some("sshd.service"),
            ),
            (&["start", "a"][..], "start", Some("a")),
            (&["stop", "a"][..], "stop", Some("a")),
            (&["restart", "a"][..], "restart", Some("a")),
            (
                &["isolate", "graphical.target"][..],
                "isolate",
                Some("graphical.target"),
            ),
            (&["poweroff"][..], "poweroff", None),
            (&["reboot"][..], "reboot", None),
            (&["logs"][..], "logs", None),
            (&["logs", "sshd.service"][..], "logs", Some("sshd.service")),
        ] {
            match p(input).unwrap() {
                Command::Other { command, unit } => {
                    assert_eq!(
                        (command.as_str(), unit.as_deref()),
                        (expected_command, expected_unit),
                        "{input:?}"
                    );
                }
                Command::Logs(options) => {
                    assert_eq!(expected_command, "logs", "{input:?}");
                    assert_eq!(options.unit.as_deref(), expected_unit, "{input:?}");
                    assert!(!options.follow, "{input:?}");
                }
                Command::Play(_) | Command::Update(_) => panic!("unexpected variant for {input:?}"),
            }
        }
        let Command::Update(update_args) = p(&["update", "stage", "-"]).unwrap() else {
            panic!("expected update command");
        };
        assert_eq!(update_args, vec!["stage", "-"]);
        let Command::Play(play_args) = p(&["play", "--video", "/data/clip.h264"]).unwrap() else {
            panic!("expected play command");
        };
        assert_eq!(play_args, vec!["--video", "/data/clip.h264"]);
    }
    #[test]
    fn parse_accepts_follow_only_for_logs_in_either_position() {
        for (input, expected_unit) in [
            (&["logs", "--follow"][..], None),
            (&["logs", "-f"][..], None),
            (&["logs", "sshd.service", "-f"][..], Some("sshd.service")),
            (&["logs", "-f", "sshd.service"][..], Some("sshd.service")),
            (
                &["logs", "sshd.service", "--follow"][..],
                Some("sshd.service"),
            ),
            (
                &["logs", "--follow", "sshd.service"][..],
                Some("sshd.service"),
            ),
        ] {
            let Command::Logs(options) = p(input).unwrap() else {
                panic!("expected logs: {input:?}");
            };
            assert!(options.follow, "{input:?}");
            assert_eq!(options.unit.as_deref(), expected_unit, "{input:?}");
        }
    }
    #[test]
    fn forms() {
        let Command::Logs(o) =
            p(&["logs", "--grep=-x", "--since", "-5m", "-n5", "--", "-unit"]).unwrap()
        else {
            panic!()
        };
        assert_eq!(o.grep.as_deref(), Some("-x"));
        assert_eq!(o.lines, Some(5));
        assert_eq!(o.unit.as_deref(), Some("-unit"));
        assert!(
            matches!(p(&[]).unwrap(), Command::Other { command, unit: None } if command == "status")
        );
        for args in [
            &["logs", "-i"][..],
            &["logs", "-n", "-1"],
            &["logs", "--grep"],
            &["logs", "--grep", "x", "--grep", "y"],
            &["logs", "--stream", ""],
            &["status", "--grep", "x"],
            &["start"],
            &["poweroff", "x"],
            &["logs", "--bogus"],
        ] {
            assert!(p(args).is_err(), "{args:?}");
        }
    }
    #[test]
    fn value_and_duplicate_forms() {
        for args in [
            vec![
                "logs",
                "--lines=8",
                "--stream=stdout,stderr,stdout",
                "--until=1.25",
            ],
            vec!["logs", "--lines", "8", "--grep", "-x", "--ignore-case"],
            vec!["logs", "-f", "-n", "0"],
            vec!["status", "unit"],
            vec!["start", "unit"],
            vec!["poweroff"],
        ] {
            assert!(p(&args).is_ok(), "{args:?}");
        }
        for args in [
            vec!["logs", "-f", "--follow"],
            vec!["logs", "-n1", "--lines=2"],
            vec!["logs", "--stream", "stdout,nope"],
            vec!["logs", "--since"],
            vec!["logs", "--since=2", "--since=3"],
            vec!["logs", "--until=2", "--until=3"],
            vec!["logs", "--grep=x", "-i", "--ignore-case"],
            vec!["logs", "a", "b"],
            vec!["stop"],
            vec!["unknown"],
        ] {
            assert!(p(&args).is_err(), "{args:?}");
        }
    }
    #[test]
    fn usage_errors_for_every_documented_command() {
        for input in [
            &["a", "b", "c"][..],
            &["start"][..],
            &["status", "a", "b"][..],
            &["unknown"][..],
            &[""][..],
            &["poweroff", "a"][..],
            &["reboot", "a"][..],
            &["status", "--follow"][..],
            &["logs", "a", "b"][..],
            &["logs", "-f", "-f"][..],
        ] {
            assert!(p(input).unwrap_err().starts_with("usage:"), "{input:?}");
        }
    }
}
