use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Mutex;
use std::thread;

use crate::objects::ServerState;
use crate::protocol::{
    Request, Response, decode_request, decode_response, encode_request, encode_response,
    read_frame, write_frame,
};

/// Serve requests over a bound [`UnixListener`] until the listener fails or stops.
///
/// Each accepted connection is handled on a dedicated thread sharing `state`.
///
/// # Errors
/// Returns an `io::Error` if binding or accepting fails.
pub fn serve_unix(socket_path: &Path, state: &ServerState) -> io::Result<()> {
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    let listener = UnixListener::bind(socket_path)?;
    serve_listener(&listener, state)
}

/// Accept loop on an already-bound [`UnixListener`].
///
/// # Errors
/// Returns an `io::Error` if `accept()` fails.
pub fn serve_listener(listener: &UnixListener, state: &ServerState) -> io::Result<()> {
    for conn in listener.incoming() {
        let mut stream = conn?;
        let st = state.clone();
        thread::spawn(move || {
            let _ = handle_connection(&mut stream, &st);
        });
    }
    Ok(())
}

fn handle_connection(stream: &mut UnixStream, state: &ServerState) -> io::Result<()> {
    loop {
        let req_bytes = match read_frame(stream) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let req = decode_request(&req_bytes)?;
        let resp = state.handle_request(req);
        let resp_bytes = encode_response(&resp);
        write_frame(stream, &resp_bytes)?;
    }
}

/// Client handle that talks either to an in-process [`ServerState`] or a remote `hatos-winsrv` daemon.
#[derive(Debug)]
pub enum WinSrvClient {
    InProcess(ServerState),
    Unix(Mutex<UnixStream>),
}

impl WinSrvClient {
    /// Connect to a running `hatos-winsrv` daemon at `socket_path`.
    ///
    /// # Errors
    /// Returns an `io::Error` if connecting fails.
    pub fn connect(socket_path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path)?;
        Ok(Self::Unix(Mutex::new(stream)))
    }

    /// Create an in-process client backed by a local [`ServerState`].
    #[must_use]
    pub fn in_process() -> Self {
        Self::InProcess(ServerState::new())
    }

    /// Send a [`Request`] and await its [`Response`].
    ///
    /// # Errors
    /// Returns an `io::Error` if IPC framing or socket I/O fails.
    pub fn call(&self, req: Request) -> io::Result<Response> {
        match self {
            Self::InProcess(state) => Ok(state.handle_request(req)),
            Self::Unix(stream_lock) => {
                let mut stream = stream_lock
                    .lock()
                    .map_err(|_| io::Error::other("winsrv client lock poisoned"))?;
                let payload = encode_request(&req);
                write_frame(&mut *stream, &payload)?;
                let resp_bytes = read_frame(&mut *stream)?;
                decode_response(&resp_bytes)
            }
        }
    }
}
