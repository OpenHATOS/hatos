//! Local authenticated syslog receiver with SQLite search and compressed archives.
mod forward;
mod store;

use hatos_syslog::{
    read_frame,
    rustls::{ServerConfig, ServerConnection, StreamOwned},
};
use std::{
    cell::Cell,
    ffi::OsString,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use store::{Result, Store};

const CONNECTIONS: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(5);

struct Received {
    read: io::Result<()>,
    partial: bool,
}

struct CountingReader<'a, R> {
    input: &'a mut R,
    consumed: usize,
    /// Transport bytes read since the current plaintext read began.
    raw: &'a Cell<usize>,
}

/// Counts bytes read below TLS so a partly received record is visible when no plaintext emerged.
struct RawCounter<'a, R> {
    input: R,
    raw: &'a Cell<usize>,
}

impl<R: Read> Read for RawCounter<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.input.read(buf)?;
        self.raw.set(self.raw.get() + count);
        Ok(count)
    }
}

impl<R: Write> Write for RawCounter<'_, R> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.input.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.input.flush()
    }
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.raw.set(0);
        let count = self.input.read(buf)?;
        self.consumed += count;
        Ok(count)
    }
}

/// An outer error indicates a store failure; the connection is dropped without `close_notify`.
#[cfg(test)]
fn receive_frames(
    input: &mut impl Read,
    insert: impl FnMut(&[Vec<u8>]) -> Result<()>,
) -> Result<Received> {
    receive_frames_raw(input, &Cell::new(0), insert)
}

/// `raw` counts transport bytes read by the final plaintext read; a timeout after TLS consumed
/// part of a record yields no plaintext but still leaves a partial frame in flight.
fn receive_frames_raw(
    input: &mut impl Read,
    raw: &Cell<usize>,
    mut insert: impl FnMut(&[Vec<u8>]) -> Result<()>,
) -> Result<Received> {
    let mut input = CountingReader {
        input,
        consumed: 0,
        raw,
    };
    let mut batch = Vec::with_capacity(64);
    loop {
        match read_frame(&mut input) {
            Ok(Some(frame)) => {
                input.consumed = 0;
                batch.push(frame);
                if batch.len() == batch.capacity() {
                    insert(&batch)?;
                    batch.clear();
                }
            }
            result => {
                if !batch.is_empty() {
                    insert(&batch)?;
                }
                return Ok(Received {
                    read: result.map(|_| ()),
                    partial: input.consumed != 0 || raw.get() != 0,
                });
            }
        }
    }
}

fn acknowledges(received: &Received) -> bool {
    received.read.is_ok()
        || (!received.partial
            && received.read.as_ref().is_err_and(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                )
            }))
}

fn receive(
    socket: TcpStream,
    tls: Arc<ServerConfig>,
    store: &Mutex<Store>,
    forwarder: Option<&forward::Forwarder>,
) -> Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let raw = Cell::new(0);
    let transport = RawCounter {
        input: socket,
        raw: &raw,
    };
    let mut stream = StreamOwned::new(ServerConnection::new(tls)?, transport);
    let received = receive_frames_raw(&mut stream, &raw, |batch| {
        store.lock().expect("store available").insert(batch)?;
        if let Some(forwarder) = forwarder {
            forwarder.send(store::now(), batch);
        }
        Ok(())
    })?;
    if acknowledges(&received) {
        stream.conn.send_close_notify();
        stream.flush()?;
    }
    received.read.map_err(Into::into)
}

const USAGE: &str = "usage: hatos-logd TLS_DIRECTORY STATE_DIRECTORY [PORT|ADDR:PORT]";

fn parse_listen_addr(spec: &str) -> Result<SocketAddr> {
    if let Ok(port) = spec.parse::<u16>() {
        return Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    }
    spec.parse::<SocketAddr>()
        .map_err(|error| format!("invalid listen address or port {spec:?}: {error}").into())
}

fn parse_args_with_env(
    args: &[OsString],
    bind_env: Option<&str>,
) -> Result<(PathBuf, PathBuf, SocketAddr)> {
    let [tls, state, ..] = args else {
        return Err(USAGE.into());
    };
    if args.len() > 3 {
        return Err(USAGE.into());
    }
    let listen = if let Some(spec) = args.get(2) {
        parse_listen_addr(&spec.to_string_lossy())?
    } else if let Some(spec) = bind_env
        && !spec.is_empty()
    {
        parse_listen_addr(spec)?
    } else {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 6514))
    };
    Ok((tls.into(), state.into(), listen))
}

#[cfg(test)]
fn parse_args(args: &[OsString]) -> Result<(PathBuf, PathBuf, SocketAddr)> {
    parse_args_with_env(args, None)
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let bind_env = std::env::var("HATOS_LOGD_BIND").ok();
    let (tls, state, listen) = parse_args_with_env(&args, bind_env.as_deref())?;
    let tls = Arc::new(hatos_syslog::server_config(&tls)?);
    let mut database = Store::open(&state)?;
    database.maintain()?;
    let store = Arc::new(Mutex::new(database));
    let forwarder = forward::Target::from_env()
        .map(forward::Forwarder::start)
        .transpose()?;
    eprintln!(
        "OpenObserve log forwarding {}",
        if forwarder.is_some() { "on" } else { "off" }
    );
    let listener = TcpListener::bind(listen)?;
    listener.set_nonblocking(true)?;
    eprintln!("Listening for syslog TLS on {}", listener.local_addr()?);
    let mut clients: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut next_maintenance = Instant::now() + Duration::from_secs(60);
    loop {
        clients.retain(|client| !client.is_finished());
        if Instant::now() >= next_maintenance {
            if let Err(error) = store.lock().expect("store available").maintain() {
                eprintln!("hatos-logd retention: {error}");
            }
            next_maintenance = Instant::now() + Duration::from_secs(60);
        }
        match listener.accept() {
            Ok((socket, peer)) if clients.len() < CONNECTIONS => {
                let tls = Arc::clone(&tls);
                let store = Arc::clone(&store);
                let forwarder = forwarder.clone();
                clients.push(thread::Builder::new().spawn(move || {
                    if let Err(error) = receive(socket, tls, &store, forwarder.as_ref()) {
                        eprintln!("hatos-logd {peer}: {error}");
                    }
                })?);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("hatos-logd: {error}");
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    fn frame(sequence: u32) -> Vec<u8> {
        let body = format!(
            "<14>1 2023-11-14T22:13:20.000Z hatos-00112233445566778899aabbccddeeff sshd.service 42 stdout [meta sequenceId=\"{sequence}\"] hello"
        );
        format!("{} {body}", body.len()).into_bytes()
    }

    fn invalid_priority_frame() -> Vec<u8> {
        let valid = String::from_utf8(frame(65)).unwrap();
        let (_, body) = valid.split_once(' ').unwrap();
        let body = body.replacen("<14>1", "<192>1", 1);
        format!("{} {body}", body.len()).into_bytes()
    }

    fn frames(count: u32) -> Vec<u8> {
        (1..=count).flat_map(frame).collect()
    }

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    struct Scripted {
        bytes: std::io::Cursor<Vec<u8>>,
        error: Option<io::ErrorKind>,
        checkpoint: Option<Rc<Cell<bool>>>,
    }
    impl Read for Scripted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.bytes.read(buf)?;
            if n == 0 {
                if let Some(checkpoint) = &self.checkpoint {
                    assert!(checkpoint.get());
                }
                return self.error.map_or(Ok(0), |kind| Err(io::Error::from(kind)));
            }
            Ok(n)
        }
    }
    fn scripted(bytes: Vec<u8>, error: io::ErrorKind) -> Scripted {
        Scripted {
            bytes: std::io::Cursor::new(bytes),
            error: Some(error),
            checkpoint: None,
        }
    }

    mod positive {
        use super::*;
        #[test]
        fn parse_args_defaults_the_port_to_6514() {
            assert_eq!(
                parse_args(&args(&["t", "s"])).unwrap(),
                (
                    "t".into(),
                    "s".into(),
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 6514)),
                )
            );
            assert_eq!(
                parse_args(&args(&["t", "s", "0"])).unwrap(),
                (
                    "t".into(),
                    "s".into(),
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                )
            );
            assert_eq!(
                parse_args(&args(&["t", "s", "0.0.0.0:6514"])).unwrap(),
                (
                    "t".into(),
                    "s".into(),
                    SocketAddr::from(([0, 0, 0, 0], 6514)),
                )
            );
            assert_eq!(
                parse_args_with_env(&args(&["t", "s"]), Some("0.0.0.0:7514")).unwrap(),
                (
                    "t".into(),
                    "s".into(),
                    SocketAddr::from(([0, 0, 0, 0], 7514)),
                )
            );
            assert_eq!(
                parse_args_with_env(&args(&["t", "s"]), Some("")).unwrap(),
                (
                    "t".into(),
                    "s".into(),
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 6514)),
                )
            );
        }
        #[test]
        fn frames_until_clean_eof_are_committed_and_acknowledged() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let data = frames(3);
            let received = receive_frames(&mut data.as_slice(), |batch| {
                store.insert_at(batch, 1_700_000_000)
            })
            .unwrap();
            assert!(received.read.is_ok());
            assert!(acknowledges(&received));
            assert_eq!(
                store::tests::stored_sequences(&store),
                vec![Some(1), Some(2), Some(3)]
            );
        }
        #[test]
        fn batches_commit_every_64_frames_before_the_terminal_read() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let checkpoint = Rc::new(Cell::new(false));
            let mut input = Scripted {
                bytes: std::io::Cursor::new(frames(64)),
                error: None,
                checkpoint: Some(checkpoint.clone()),
            };
            let received = receive_frames(&mut input, |batch| {
                store.insert_at(batch, 1_700_000_000)?;
                assert_eq!(store::tests::stored_sequences(&store).len(), 64);
                checkpoint.set(true);
                Ok(())
            })
            .unwrap();
            assert!(received.read.is_ok());
            assert_eq!(
                store::tests::stored_sequences(&store),
                (1..=64).map(Some).collect::<Vec<_>>()
            );
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn parse_args_rejects_usage_errors() {
            for values in [&[][..], &["t"][..], &["t", "s", "1", "x"][..]] {
                assert_eq!(parse_args(&args(values)).unwrap_err().to_string(), USAGE);
            }
            for bad in ["65536", "abc", "not-an-addr"] {
                let error = parse_args(&args(&["t", "s", bad])).unwrap_err().to_string();
                assert!(
                    error.starts_with("invalid listen address or port"),
                    "{bad}: {error}"
                );
            }
            assert!(parse_args_with_env(&args(&["t", "s"]), Some("bad-bind")).is_err());
        }
        #[test]
        fn a_framing_error_commits_earlier_frames_and_is_not_acknowledged() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let mut data = frame(1);
            data.extend_from_slice(b"0 ");
            let received = receive_frames(&mut data.as_slice(), |batch| {
                store.insert_at(batch, 1_700_000_000)
            })
            .unwrap();
            assert!(!acknowledges(&received));
            assert_eq!(
                received.read.unwrap_err().to_string(),
                "invalid syslog frame length"
            );
            assert_eq!(store::tests::stored_sequences(&store), vec![Some(1)]);
        }
        #[test]
        fn a_store_rejection_drops_the_connection_without_acknowledgement() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let error = receive_frames(&mut invalid_priority_frame().as_slice(), |batch| {
                store.insert_at(batch, 1_700_000_000)
            })
            .err()
            .unwrap();
            let error = error.downcast_ref::<io::Error>().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "invalid RFC 5424 syslog header");
            assert_eq!(
                store::tests::stored_sequences(&store),
                Vec::<Option<u32>>::new()
            );
        }
        #[test]
        fn invalid_header_after_a_full_batch_preserves_the_first_64_rows() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let mut data = frames(64);
            data.extend_from_slice(&invalid_priority_frame());
            let error = receive_frames(&mut data.as_slice(), |batch| {
                store.insert_at(batch, 1_700_000_000)
            })
            .err()
            .unwrap();
            assert_eq!(error.to_string(), "invalid RFC 5424 syslog header");
            assert_eq!(
                store::tests::stored_sequences(&store),
                (1..=64).map(Some).collect::<Vec<_>>()
            );
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn a_reset_after_complete_frames_commits_the_tail() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let received = receive_frames(
                &mut scripted(frames(65), io::ErrorKind::ConnectionReset),
                |batch| store.insert_at(batch, 1_700_000_000),
            )
            .unwrap();
            assert!(!acknowledges(&received));
            assert_eq!(
                received.read.unwrap_err().kind(),
                io::ErrorKind::ConnectionReset
            );
            assert_eq!(
                store::tests::stored_sequences(&store),
                (1..=65).map(Some).collect::<Vec<_>>()
            );
        }
        #[test]
        fn a_timeout_between_frames_is_acknowledged() {
            for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut] {
                let dir = tempfile::tempdir().unwrap();
                let mut store = Store::open(dir.path()).unwrap();
                let received = receive_frames(&mut scripted(frame(1), kind), |batch| {
                    store.insert_at(batch, 1_700_000_000)
                })
                .unwrap();
                assert_eq!(received.read.as_ref().unwrap_err().kind(), kind);
                assert!(!received.partial);
                assert!(acknowledges(&received));
                assert_eq!(store::tests::stored_sequences(&store), vec![Some(1)]);
            }
        }
        #[test]
        fn a_stall_inside_a_frame_is_not_acknowledged() {
            let mut decisions = Vec::new();
            for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut] {
                for suffix in [b"12".as_slice(), b"30 abc".as_slice()] {
                    let dir = tempfile::tempdir().unwrap();
                    let mut store = Store::open(dir.path()).unwrap();
                    let mut data = frame(1);
                    data.extend_from_slice(suffix);
                    let received = receive_frames(&mut scripted(data, kind), |batch| {
                        store.insert_at(batch, 1_700_000_000)
                    })
                    .unwrap();
                    assert_eq!(received.read.as_ref().unwrap_err().kind(), kind);
                    assert!(received.partial);
                    assert_eq!(store::tests::stored_sequences(&store), vec![Some(1)]);
                    decisions.push(acknowledges(&received));
                }
            }
            assert_eq!(decisions, vec![false, false, false, false]);
        }
        #[test]
        fn a_timeout_after_transport_bytes_without_plaintext_is_not_acknowledged() {
            struct Tls<'a> {
                raw: &'a Cell<usize>,
                bytes: std::io::Cursor<Vec<u8>>,
            }
            impl Read for Tls<'_> {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                    let count = self.bytes.read(buf)?;
                    if count == 0 {
                        self.raw.set(self.raw.get() + 5);
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    Ok(count)
                }
            }
            let raw = Cell::new(0);
            let received = receive_frames_raw(
                &mut Tls {
                    raw: &raw,
                    bytes: std::io::Cursor::new(frame(1)),
                },
                &raw,
                |_| Ok(()),
            )
            .unwrap();
            assert!(received.partial);
            assert!(!acknowledges(&received));
        }
        #[test]
        fn other_read_errors_are_not_acknowledged() {
            for kind in [io::ErrorKind::ConnectionReset, io::ErrorKind::UnexpectedEof] {
                let received = receive_frames(&mut scripted(Vec::new(), kind), |_| Ok(())).unwrap();
                assert_eq!(received.read.as_ref().unwrap_err().kind(), kind);
                assert!(!acknowledges(&received));
            }
        }
    }
}
