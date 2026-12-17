//! Mutual-TLS front end that forwards HATOS guest OTLP/HTTP telemetry to `OpenObserve`.
//!
//! Guests authenticate with a client certificate signed by the HATOS development
//! CA; the gateway adds `OpenObserve` credentials so none ship in a guest image.
//! It also receives kernel panic datagrams on UDP port [`panic_rx::PANIC_PORT`]
//! of the same address and stores them in the `hatos_events` stream.
mod http;
mod panic_rx;

use hatos_syslog::rustls::{ServerConfig, ServerConnection, StreamOwned};
use http::{MAX_BODY, Reject, read_head, rewrite_head};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 32;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(10);

/// Where and as whom requests are forwarded.
struct Settings {
    upstream: SocketAddr,
    org: String,
    basic_auth: String,
}

/// Bounds the number of concurrent connection threads.
struct ConnectionCounter {
    active: Arc<AtomicUsize>,
    limit: usize,
}

struct Permit(Arc<AtomicUsize>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ConnectionCounter {
    fn new(limit: usize) -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            limit,
        }
    }

    fn try_acquire(&self) -> Option<Permit> {
        let previous = self.active.fetch_add(1, Ordering::AcqRel);
        if previous >= self.limit {
            self.active.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Permit(Arc::clone(&self.active)))
    }
}

fn basic_auth(user: &str, password: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let input = format!("{user}:{password}");
    let mut out = String::new();
    for chunk in input.as_bytes().chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn read_credentials(path: &Path) -> io::Result<(String, String)> {
    let text = std::fs::read_to_string(path)?;
    let find = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim().trim_matches('"').to_owned())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{key} missing in {}", path.display()),
                )
            })
    };
    Ok((find("ZO_ROOT_USER_EMAIL")?, find("ZO_ROOT_USER_PASSWORD")?))
}

fn status_line(code: u16) -> &'static str {
    match code {
        200 => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
        204 => "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n",
        400..=499 => "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        _ => "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    }
}

/// Send one request upstream and return its status code. The response body is dropped.
fn forward(settings: &Settings, head: &[u8], body: &[u8]) -> io::Result<u16> {
    let mut upstream = TcpStream::connect_timeout(&settings.upstream, Duration::from_secs(2))?;
    upstream.set_read_timeout(Some(UPSTREAM_TIMEOUT))?;
    upstream.set_write_timeout(Some(UPSTREAM_TIMEOUT))?;
    upstream.write_all(head)?;
    upstream.write_all(body)?;
    let mut buf = [0u8; 64];
    let mut got = 0;
    while got < 12 {
        let n = upstream.read(&mut buf[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    std::str::from_utf8(
        buf.get(9..12)
            .ok_or_else(|| io::Error::other("short upstream response"))?,
    )
    .ok()
    .and_then(|s| s.parse().ok())
    .ok_or_else(|| io::Error::other("bad upstream status"))
}

fn handle(stream: TcpStream, config: Arc<ServerConfig>, settings: &Settings) -> Result<(), Reject> {
    stream
        .set_write_timeout(Some(HEAD_TIMEOUT))
        .map_err(|_| Reject::Closed)?;
    let socket = stream.try_clone().map_err(|_| Reject::Closed)?;
    let connection = ServerConnection::new(config).map_err(|_| Reject::Closed)?;
    let mut tls = StreamOwned::new(connection, stream);
    loop {
        let deadline = Instant::now() + HEAD_TIMEOUT;
        let (head, mut body) = {
            let socket = &socket;
            // Reading through `tls` drives the handshake; the TCP timeout bounds each read.
            let mut reader = |t: Duration| {
                let _ = socket.set_read_timeout(Some(t));
            };
            read_head(&mut tls, deadline, &mut reader)?
        };
        let result = rewrite_head(&head, &settings.org, &settings.basic_auth).and_then(
            |(upstream_head, length)| {
                if body.len() > length {
                    return Err(Reject::BadRequest);
                }
                let body_deadline = Instant::now() + BODY_TIMEOUT;
                let mut chunk = [0u8; 8192];
                while body.len() < length {
                    let remaining = body_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(Reject::Closed);
                    }
                    let _ = socket.set_read_timeout(Some(remaining));
                    let want = (length - body.len()).min(chunk.len());
                    match tls.read(&mut chunk[..want]) {
                        Ok(0) | Err(_) => return Err(Reject::Closed),
                        Ok(n) => body.extend_from_slice(&chunk[..n]),
                    }
                }
                debug_assert!(length <= MAX_BODY);
                forward(settings, &upstream_head, &body).map_err(|_| Reject::Unavailable)
            },
        );
        match result {
            Ok(code) => {
                let keep = code < 300;
                tls.write_all(status_line(code).as_bytes())
                    .map_err(|_| Reject::Closed)?;
                tls.flush().map_err(|_| Reject::Closed)?;
                if !keep {
                    return Ok(());
                }
            }
            Err(reject) => {
                if let Some(response) = reject.response() {
                    let _ = tls.write_all(response);
                    let _ = tls.flush();
                }
                tls.conn.send_close_notify();
                let _ = tls.flush();
                return Err(reject);
            }
        }
    }
}

/// Accept connections forever, one thread each, at most [`MAX_CONNECTIONS`] at a time.
fn serve(listener: &TcpListener, config: &Arc<ServerConfig>, settings: &Arc<Settings>) {
    let counter = ConnectionCounter::new(MAX_CONNECTIONS);
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let Some(permit) = counter.try_acquire() else {
            drop(stream);
            continue;
        };
        let (config, settings) = (Arc::clone(config), Arc::clone(settings));
        std::thread::spawn(move || {
            let _permit = permit;
            let _ = handle(stream, config, &settings);
        });
    }
}

/// Store one panic record in the `hatos_events` stream; true when `OpenObserve` accepted it.
fn export_event(settings: &Settings, record: &panic_rx::LogRecord) -> bool {
    let body = format!("[{}]", record.to_json());
    let head = format!(
        "POST /api/{}/{}/_json HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        settings.org,
        panic_rx::STREAM,
        settings.upstream,
        settings.basic_auth,
        body.len()
    );
    matches!(forward(settings, head.as_bytes(), body.as_bytes()), Ok(code) if code < 300)
}

/// The panic receiver's address: the IP of `bind` with [`panic_rx::PANIC_PORT`].
fn panic_bind(bind: &str) -> io::Result<SocketAddr> {
    let ip = bind
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "HATOS_OTEL_BIND has no address",
            )
        })?
        .ip();
    Ok(SocketAddr::new(ip, panic_rx::PANIC_PORT))
}

/// Bind the panic receiver to `addr` and serve it on its own thread; returns the bound address.
fn start_panic_receiver(addr: SocketAddr, settings: Arc<Settings>) -> io::Result<SocketAddr> {
    let udp = UdpSocket::bind(addr)?;
    let bound = udp.local_addr()?;
    std::thread::spawn(move || {
        panic_rx::serve(&udp, &panic_rx::Stats::default(), |record| {
            export_event(&settings, record)
        });
    });
    Ok(bound)
}

fn env_path(name: &str, default_tail: &str) -> PathBuf {
    if let Some(value) = std::env::var_os(name) {
        return PathBuf::from(value);
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
        PathBuf::from,
    );
    config.join(default_tail)
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let bind = env_or("HATOS_OTEL_BIND", "127.0.0.1:4318");
    let upstream: SocketAddr = env_or("HATOS_OTEL_UPSTREAM", "127.0.0.1:5080").parse()?;
    let org = env_or("HATOS_OTEL_ORG", "default");
    if org.is_empty()
        || !org
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("HATOS_OTEL_ORG must be 1+ of A-Za-z0-9_-".into());
    }
    let tls_dir = env_path("HATOS_OTEL_TLS_DIR", "hatos-logd/tls");
    let credentials = env_path(
        "HATOS_OTEL_CREDENTIALS",
        "hatos-openobserve/credentials.env",
    );
    let (user, password) = read_credentials(&credentials)?;
    let config = Arc::new(hatos_syslog::server_config(&tls_dir)?);
    let listener = TcpListener::bind(&bind)?;
    eprintln!("hatos-otel-gateway: listening on {bind}, forwarding to {upstream}");
    let settings = Arc::new(Settings {
        upstream,
        org,
        basic_auth: basic_auth(&user, &password),
    });
    // The OTLP gateway keeps running without the panic receiver if UDP cannot bind.
    match panic_bind(&bind).and_then(|addr| start_panic_receiver(addr, Arc::clone(&settings))) {
        Ok(addr) => eprintln!("hatos-otel-gateway: panic receiver on udp {addr}"),
        Err(error) => eprintln!("hatos-otel-gateway: panic receiver disabled: {error}"),
    }
    serve(&listener, &config, &settings);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("hatos-otel-gateway: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_syslog::rustls::pki_types::pem::PemObject as _;
    use hatos_syslog::rustls::{
        ClientConfig, ClientConnection, StreamOwned, pki_types::ServerName,
    };
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::Path;
    use std::process::Command;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    fn openssl(dir: &Path, args: &[&str]) {
        let out = Command::new("openssl")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("openssl CLI");
        assert!(
            out.status.success(),
            "openssl {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write_tls_dir(dir: &Path) {
        openssl(
            dir,
            &[
                "req",
                "-new",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-noenc",
                "-days",
                "3",
                "-subj",
                "/CN=test CA",
                "-addext",
                "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout",
                "ca.key",
                "-out",
                "ca.pem",
            ],
        );
        for role in ["server", "client"] {
            openssl(
                dir,
                &[
                    "req",
                    "-new",
                    "-newkey",
                    "ec",
                    "-pkeyopt",
                    "ec_paramgen_curve:P-256",
                    "-noenc",
                    "-subj",
                    &format!("/CN=hatos-{role}"),
                    "-keyout",
                    &format!("{role}.key"),
                    "-out",
                    &format!("{role}.csr"),
                ],
            );
            let ext = if role == "server" {
                "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1\n"
            } else {
                "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n"
            };
            std::fs::write(dir.join(format!("{role}.ext")), ext).unwrap();
            openssl(
                dir,
                &[
                    "x509",
                    "-req",
                    "-in",
                    &format!("{role}.csr"),
                    "-CA",
                    "ca.pem",
                    "-CAkey",
                    "ca.key",
                    "-days",
                    "3",
                    "-extfile",
                    &format!("{role}.ext"),
                    "-out",
                    &format!("{role}.pem"),
                ],
            );
        }
    }

    /// Fake `OpenObserve`: records each request (head + body) and answers 200.
    fn fake_upstream() -> (SocketAddr, mpsc::Receiver<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut got = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&chunk[..n]);
                    if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&got[..i]).to_lowercase();
                        let want = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: ")?.parse::<usize>().ok())
                            .unwrap_or(0);
                        if got.len() >= i + 4 + want {
                            break;
                        }
                    }
                }
                tx.send(got).unwrap();
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            }
        });
        (addr, rx)
    }

    fn start_gateway(dir: &Path, upstream: SocketAddr) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let settings = Settings {
            upstream,
            org: "default".into(),
            basic_auth: "dTpw".into(),
        };
        let config = Arc::new(hatos_syslog::server_config(dir).unwrap());
        std::thread::spawn(move || serve(&listener, &config, &Arc::new(settings)));
        addr
    }

    fn client(
        dir: &Path,
        with_cert: bool,
        addr: SocketAddr,
    ) -> StreamOwned<ClientConnection, TcpStream> {
        let config: ClientConfig = if with_cert {
            hatos_syslog::client_config(dir).unwrap()
        } else {
            let mut roots = hatos_syslog::rustls::RootCertStore::empty();
            let pem = std::fs::read(dir.join("ca.pem")).unwrap();
            for c in hatos_syslog::rustls::pki_types::CertificateDer::pem_slice_iter(&pem) {
                roots.add(c.unwrap()).unwrap();
            }
            ClientConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth()
        };
        let conn = ClientConnection::new(
            Arc::new(config),
            ServerName::IpAddress("127.0.0.1".parse::<std::net::IpAddr>().unwrap().into()),
        )
        .unwrap();
        let tcp = TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        StreamOwned::new(conn, tcp)
    }

    #[test]
    fn forwards_rewritten_head_and_identical_body() {
        let dir = tempfile::tempdir().unwrap();
        write_tls_dir(dir.path());
        let (upstream, seen) = fake_upstream();
        let gateway = start_gateway(dir.path(), upstream);
        let mut tls = client(dir.path(), true, gateway);
        let body: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();
        let mut request = format!("POST /v1/traces HTTP/1.1\r\nHost: x\r\nAuthorization: Basic evil\r\nContent-Type: application/x-protobuf\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        request.extend_from_slice(&body);
        tls.write_all(&request).unwrap();
        let mut response = [0u8; 12];
        tls.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"HTTP/1.1 200");
        let got = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        let split = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8_lossy(&got[..split]);
        assert!(
            head.starts_with("POST /api/default/v1/traces HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(head.contains("Authorization: Basic dTpw\r\n") && !head.contains("evil"));
        assert_eq!(&got[split..], &body[..]);
    }

    #[test]
    fn rejects_client_without_certificate() {
        let dir = tempfile::tempdir().unwrap();
        write_tls_dir(dir.path());
        let (upstream, seen) = fake_upstream();
        let gateway = start_gateway(dir.path(), upstream);
        let mut tls = client(dir.path(), false, gateway);
        let _ = tls.write_all(b"POST /v1/traces HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        let mut out = [0u8; 16];
        assert!(
            !matches!(tls.read(&mut out), Ok(n) if n > 0),
            "gateway answered an unauthenticated client"
        );
        assert!(
            seen.recv_timeout(Duration::from_millis(500)).is_err(),
            "request reached upstream"
        );
    }

    #[test]
    fn answers_404_for_unknown_path_without_forwarding() {
        let dir = tempfile::tempdir().unwrap();
        write_tls_dir(dir.path());
        let (upstream, seen) = fake_upstream();
        let gateway = start_gateway(dir.path(), upstream);
        let mut tls = client(dir.path(), true, gateway);
        tls.write_all(b"POST /api/default/v1/traces HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        let mut out = [0u8; 12];
        tls.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"HTTP/1.1 404");
        assert!(seen.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn refuses_connections_beyond_the_limit() {
        let counter = ConnectionCounter::new(2);
        let a = counter.try_acquire();
        let b = counter.try_acquire();
        assert!(a.is_some() && b.is_some());
        assert!(counter.try_acquire().is_none());
        drop(a);
        assert!(counter.try_acquire().is_some());
    }

    #[test]
    fn exports_panic_event_to_hatos_events_stream() {
        let (upstream, seen) = fake_upstream();
        let settings = Settings {
            upstream,
            org: "default".into(),
            basic_auth: "dTpw".into(),
        };
        let record = panic_rx::handle_datagram(
            b"HATOS1 kind=panic sev=fatal cpu=0 pid=1 tid=1 t=5 comm=init\nmsg=boom\n",
            "192.0.2.9:1".parse().unwrap(),
        )
        .unwrap();
        assert!(export_event(&settings, &record));
        let got = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        let split = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8_lossy(&got[..split]);
        assert!(
            head.starts_with("POST /api/default/hatos_events/_json HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(head.contains("Authorization: Basic dTpw\r\n"));
        let body: serde_json::Value = serde_json::from_slice(&got[split..]).unwrap();
        assert_eq!(body[0]["host_name"], "192.0.2.9");
        assert_eq!(body[0]["body"], "msg=boom\n");
        // Nothing listening: the export fails instead of hanging.
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let down = Settings {
            upstream: closed,
            ..settings
        };
        assert!(!export_event(&down, &record));
    }

    #[test]
    fn panic_receiver_bind_failure_is_reported_not_fatal() {
        let (upstream, seen) = fake_upstream();
        let settings = Arc::new(Settings {
            upstream,
            org: "default".into(),
            basic_auth: "dTpw".into(),
        });
        let taken = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let busy = taken.local_addr().unwrap();
        assert!(start_panic_receiver(busy, Arc::clone(&settings)).is_err());
        let addr = start_panic_receiver("127.0.0.1:0".parse().unwrap(), settings).unwrap();
        taken
            .send_to(
                b"HATOS1 kind=panic sev=fatal cpu=0 pid=1 tid=1 t=5 comm=init\nmsg=boom\n",
                addr,
            )
            .unwrap();
        let got = seen.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(got.starts_with(b"POST /api/default/hatos_events/_json "));
    }

    #[test]
    fn panic_receiver_shares_the_gateway_address() {
        assert_eq!(
            panic_bind("127.0.0.1:4318").unwrap(),
            "127.0.0.1:6600".parse().unwrap()
        );
        assert_eq!(
            panic_bind("0.0.0.0:4318").unwrap(),
            "0.0.0.0:6600".parse().unwrap()
        );
        assert!(panic_bind("not an address").is_err());
    }

    #[test]
    fn basic_auth_encodes_credentials() {
        assert_eq!(
            basic_auth("admin@hatos.local", "pw"),
            "YWRtaW5AaGF0b3MubG9jYWw6cHc="
        );
    }

    #[test]
    fn reads_credentials_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.env");
        std::fs::write(
            &path,
            "ZO_ROOT_USER_EMAIL=a@b\nZO_ROOT_USER_PASSWORD=secret\n",
        )
        .unwrap();
        assert_eq!(
            read_credentials(&path).unwrap(),
            ("a@b".to_owned(), "secret".to_owned())
        );
        std::fs::write(&path, "ZO_ROOT_USER_EMAIL=a@b\n").unwrap();
        assert!(read_credentials(&path).is_err());
    }
}
