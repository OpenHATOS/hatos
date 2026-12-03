//! Local authenticated syslog receiver with SQLite search and compressed archives.
mod store;

use hatos_syslog::{
    read_frame,
    rustls::{ServerConfig, ServerConnection, StreamOwned},
};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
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
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.input.read(buf)?;
        self.consumed += count;
        Ok(count)
    }
}

/// An outer error indicates a store failure; the connection is dropped without `close_notify`.
fn receive_frames(
    input: &mut impl Read,
    mut insert: impl FnMut(&[Vec<u8>]) -> Result<()>,
) -> Result<Received> {
    let mut input = CountingReader { input, consumed: 0 };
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
                    partial: input.consumed != 0,
                });
            }
        }
    }
}

fn acknowledges(received: &Received) -> bool {
    let _ = received.partial;
    received.read.is_ok()
        || received.read.as_ref().is_err_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        })
}

fn receive(socket: TcpStream, tls: Arc<ServerConfig>, store: &Mutex<Store>) -> Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let mut stream = StreamOwned::new(ServerConnection::new(tls)?, socket);
    let received = receive_frames(&mut stream, |batch| {
        store.lock().expect("store available").insert(batch)
    })?;
    if acknowledges(&received) {
        stream.conn.send_close_notify();
        stream.flush()?;
    }
    received.read.map_err(Into::into)
}

fn parse_args(args: &[OsString]) -> Result<(PathBuf, PathBuf, u16)> {
    let [tls, state, ..] = args else {
        return Err("usage: hatos-logd TLS_DIRECTORY STATE_DIRECTORY [PORT]".into());
    };
    if args.len() > 3 {
        return Err("usage: hatos-logd TLS_DIRECTORY STATE_DIRECTORY [PORT]".into());
    }
    let port = args
        .get(2)
        .map(|port| port.to_string_lossy().parse::<u16>())
        .transpose()?
        .unwrap_or(6514);
    Ok((tls.into(), state.into(), port))
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (tls, state, port) = parse_args(&args)?;
    let tls = Arc::new(hatos_syslog::server_config(&tls)?);
    let mut database = Store::open(&state)?;
    database.maintain()?;
    let store = Arc::new(Mutex::new(database));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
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
                clients.push(thread::Builder::new().spawn(move || {
                    if let Err(error) = receive(socket, tls, &store) {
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
