use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(5);

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "fixture deadline expired"))
}

fn accept(listener: &TcpListener, deadline: Instant) -> io::Result<TcpStream> {
    listener.set_nonblocking(true)?;
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Ok(stream),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::park_timeout(remaining(deadline)?.min(POLL));
            }
            Err(error) => return Err(error),
        }
    }
}

fn server(f: impl FnOnce() -> io::Result<()> + Send + 'static) -> mpsc::Receiver<io::Result<()>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx
}

struct Cleanup(Child);
impl Drop for Cleanup {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None) | Err(_)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn probe(args: &[&str], deadline: Instant) -> Output {
    let mut child = Cleanup(
        Command::new(env!("CARGO_BIN_EXE_hatos-net"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let stderr = child.0.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    for (index, mut pipe) in [
        (0, Box::new(stdout) as Box<dyn Read + Send>),
        (1, Box::new(stderr) as Box<dyn Read + Send>),
    ] {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut data = Vec::new();
            let result = pipe.read_to_end(&mut data).map(|_| (index, data));
            let _ = tx.send(result);
        });
    }
    drop(tx);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        let left =
            remaining(deadline).unwrap_or_else(|_| panic!("probe child exceeded fixture deadline"));
        thread::park_timeout(left.min(POLL));
    };
    let mut output = Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    for _ in 0..2 {
        let (index, data) = rx
            .recv_timeout(remaining(deadline).expect("probe output exceeded fixture deadline"))
            .expect("probe output reader exceeded fixture deadline")
            .expect("failed to read probe output");
        if index == 0 {
            output.stdout = data;
        } else {
            output.stderr = data;
        }
    }
    output
}

fn finish_server(rx: &mpsc::Receiver<io::Result<()>>, deadline: Instant) {
    rx.recv_timeout(remaining(deadline).expect("server exceeded fixture deadline"))
        .expect("server exceeded fixture deadline")
        .expect("server fixture failed");
}

fn request(stream: &mut TcpStream, deadline: Instant) -> io::Result<()> {
    stream.set_read_timeout(Some(remaining(deadline)?))?;
    let mut request = [0; 20];
    stream.read_exact(&mut request)
}

mod wireless {
    use super::*;

    fn callback(action: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hatos-net"));
        cmd.arg(action)
            .env("interface", "wlan0")
            .env("ip", "192.0.2.23")
            .env("subnet", "255.255.255.0")
            .env("router", "192.0.2.1 192.0.2.2")
            .env("dns", "192.0.2.53");
        cmd
    }

    #[test]
    fn wrong_device_does_not_clear_the_wireless_lease() {
        let output = callback("deconfig")
            .env("interface", "eth0")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("expected a wlan0 DHCP event"));
    }

    #[test]
    fn rejects_partial_leases_before_changing_the_interface() {
        for (event, field, value, message) in [
            ("bound", "ip", "", "invalid IPv4 DHCP option"),
            ("bound", "ip", "0.0.0.0", "expected unicast"),
            ("bound", "ip", "127.0.0.1", "expected unicast"),
            ("renew", "router", "224.0.0.1", "expected unicast"),
            ("renew", "router", "255.255.255.255", "expected unicast"),
            ("bound", "subnet", "255.0.255.0", "invalid DHCP subnet mask"),
            ("renew", "router", "", "invalid IPv4 DHCP option"),
            (
                "renew",
                "dns",
                "invalid 192.0.2.53",
                "invalid IPv4 DHCP option",
            ),
        ] {
            let output = callback(event).env(field, value).output().unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains(message));
        }
    }
}

mod positive {
    use super::*;

    #[test]
    fn tcp_probe_prints_the_server_reply() {
        let deadline = Instant::now() + TIMEOUT;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap().to_string();
        let rx = server(move || {
            let mut stream = accept(&listener, deadline)?;
            request(&mut stream, deadline)?;
            stream.set_write_timeout(Some(remaining(deadline)?))?;
            stream.write_all(b"pong")
        });
        let output = probe(&["--probe", &destination], deadline);
        finish_server(&rx, deadline);
        assert!(output.status.success());
        assert_eq!(output.stdout, b"pong");
    }

    #[test]
    fn udp_probe_prints_the_server_reply() {
        let deadline = Instant::now() + TIMEOUT;
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let destination = socket.local_addr().unwrap().to_string();
        let rx = server(move || {
            socket.set_read_timeout(Some(remaining(deadline)?))?;
            let mut request = [0; 64];
            let (_, peer) = socket.recv_from(&mut request)?;
            socket.set_write_timeout(Some(remaining(deadline)?))?;
            socket.send_to(b"pong", peer)?;
            Ok(())
        });
        let output = probe(&["--udp-probe", &destination], deadline);
        finish_server(&rx, deadline);
        assert!(output.status.success());
        assert_eq!(output.stdout, b"pong\n");
    }
}

mod negative {
    use super::*;

    #[test]
    fn probe_without_argument_reports_usage() {
        let output = probe(&["--probe"], Instant::now() + TIMEOUT);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage"));
    }

    #[test]
    fn probe_refused_connection_exits_nonzero() {
        let deadline = Instant::now() + TIMEOUT;
        // Safe std cannot bind a TCP socket without listening. Keep a separate
        // listener reserved while probing a freshly released ephemeral port;
        // the diagnostic ensures a timeout or another error cannot pass.
        let _reserved = TcpListener::bind("127.0.0.1:0").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap().to_string();
        drop(listener);
        let output = probe(&["--probe", &destination], deadline);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Connection refused"));
    }
}

mod robustness {
    use super::*;

    #[test]
    fn tcp_probe_truncates_oversized_replies_at_65536_bytes() {
        let deadline = Instant::now() + TIMEOUT;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap().to_string();
        let rx = server(move || {
            let mut stream = accept(&listener, deadline)?;
            request(&mut stream, deadline)?;
            stream.set_write_timeout(Some(remaining(deadline)?))?;
            stream.write_all(&vec![b'x'; 65_536])?;
            stream.set_write_timeout(Some(remaining(deadline)?))?;
            match stream.write_all(&vec![b'x'; 200_000 - 65_536]) {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        });
        let output = probe(&["--probe", &destination], deadline);
        finish_server(&rx, deadline);
        assert!(output.status.success());
        assert_eq!(output.stdout, vec![b'x'; 65_536]);
    }
}
