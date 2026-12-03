use std::{
    io::Read,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(args: &[&str]) -> (ExitStatus, String, String) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut child = Guard(
        Command::new(env!("CARGO_BIN_EXE_fff"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let stderr = child.0.stderr.take().unwrap();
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
            status = child.0.try_wait().unwrap();
        }
        while let Ok((index, output)) = receiver.try_recv() {
            outputs[index] = Some(output.unwrap());
        }
        if status.is_some() && outputs.iter().all(Option::is_some) {
            break;
        }
        assert!(Instant::now() < deadline, "fff timed out");
        std::thread::yield_now();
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
