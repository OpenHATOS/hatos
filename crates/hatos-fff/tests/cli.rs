use std::{
    io::Read,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

struct Guard {
    child: Child,
    deadline: Instant,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        while Instant::now() < self.deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                break;
            }
            std::thread::yield_now();
        }
    }
}

fn run(args: &[&str]) -> (ExitStatus, String, String) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let capture_deadline = deadline.checked_sub(Duration::from_secs(2)).unwrap();
    let mut child = Guard {
        child: Command::new(env!("CARGO_BIN_EXE_fff"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
        deadline,
    };
    let stdout = child.child.stdout.take().unwrap();
    let stderr = child.child.stderr.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    for (index, mut pipe) in [
        (0, Box::new(stdout) as Box<dyn Read + Send>),
        (1, Box::new(stderr) as Box<dyn Read + Send>),
    ] {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let mut output = String::new();
            let result = pipe.read_to_string(&mut output).map(|_| output);
            let _ = sender.send((index, result));
        });
    }
    drop(sender);
    let mut status = None;
    let mut outputs = [None, None];
    loop {
        if status.is_none() {
            status = child.child.try_wait().unwrap();
        }
        let remaining = capture_deadline.saturating_duration_since(Instant::now());
        if let Ok((index, output)) = receiver.recv_timeout(remaining.min(Duration::from_millis(10)))
        {
            outputs[index] = Some(output.unwrap());
        }
        if status.is_some() && outputs.iter().all(Option::is_some) {
            break;
        }
        assert!(Instant::now() < capture_deadline, "fff timed out");
    }
    (
        status.unwrap(),
        outputs[0].take().unwrap(),
        outputs[1].take().unwrap(),
    )
}

mod negative {
    #[test]
    fn missing_query_is_a_usage_error() {
        let (status, stdout, stderr) = super::run(&[]);
        assert_eq!(status.code(), Some(2));
        assert_eq!(stdout, "");
        assert!(stderr.contains("required")); // characterize clap's diagnostic
    }

    #[test]
    fn root_directory_exits_1_with_the_message() {
        let (status, stdout, stderr) = super::run(&["x", "/"]);
        assert_eq!(status.code(), Some(1));
        assert_eq!(stdout, "");
        assert_eq!(
            stderr,
            "fff: choose a search directory below the filesystem root\n"
        );
    }
}
