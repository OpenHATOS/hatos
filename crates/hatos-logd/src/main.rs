//! Local authenticated syslog receiver with SQLite search and compressed archives.
mod store;

use hatos_syslog::{
    read_frame,
    rustls::{ServerConfig, ServerConnection, StreamOwned},
};
use std::{
    io::{self, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use store::{Result, Store};

const CONNECTIONS: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(5);

fn receive(socket: TcpStream, tls: Arc<ServerConfig>, store: &Mutex<Store>) -> Result<()> {
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let mut stream = StreamOwned::new(ServerConnection::new(tls)?, socket);
    let mut batch = Vec::with_capacity(64);
    loop {
        match read_frame(&mut stream) {
            Ok(Some(frame)) => {
                batch.push(frame);
                if batch.len() == batch.capacity() {
                    store.lock().expect("store available").insert(&batch)?;
                    batch.clear();
                }
            }
            result => {
                if !batch.is_empty() {
                    store.lock().expect("store available").insert(&batch)?;
                }
                if result.is_ok()
                    || result.as_ref().is_err_and(|error| {
                        matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        )
                    })
                {
                    stream.conn.send_close_notify();
                    stream.flush()?;
                }
                return result.map(|_| ()).map_err(Into::into);
            }
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [tls, state, ..] = args.as_slice() else {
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
    let tls = Arc::new(hatos_syslog::server_config(Path::new(tls))?);
    let mut database = Store::open(Path::new(state))?;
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
