use std::{
    io::{Read, Write},
    net::{TcpListener, UdpSocket},
    process::Command,
    thread,
    time::Duration,
};

fn probe(option: &str, destination: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hatos-net"))
        .args([option, destination])
        .output()
        .unwrap()
}

mod positive {
    use super::*;

    #[test]
    fn tcp_probe_prints_the_server_reply() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap().to_string();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 20];
            stream.read_exact(&mut request).unwrap();
            stream.write_all(b"pong").unwrap();
        });
        let output = probe("--probe", &destination);
        server.join().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"pong");
    }

    #[test]
    fn udp_probe_prints_the_server_reply() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let destination = socket.local_addr().unwrap().to_string();
        let server = thread::spawn(move || {
            let mut request = [0; 64];
            let (_, peer) = socket.recv_from(&mut request).unwrap();
            socket.send_to(b"pong", peer).unwrap();
        });
        let output = probe("--udp-probe", &destination);
        server.join().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"pong\n");
    }
}

mod negative {
    use super::*;

    #[test]
    fn probe_without_argument_reports_usage() {
        let output = Command::new(env!("CARGO_BIN_EXE_hatos-net"))
            .arg("--probe")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage"));
    }

    #[test]
    fn probe_refused_connection_exits_nonzero() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap().to_string();
        drop(listener);
        assert!(!probe("--probe", &destination).status.success());
    }
}

mod robustness {
    use super::*;

    #[test]
    fn tcp_probe_truncates_oversized_replies_at_65536_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap().to_string();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 20];
            stream.read_exact(&mut request).unwrap();
            // The client may close as soon as it has read its limit.
            let _ = stream.write_all(&vec![b'x'; 200_000]);
        });
        let output = probe("--probe", &destination);
        server.join().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, vec![b'x'; 65_536]);
    }
}
