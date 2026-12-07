//! Anonymous HTTP transport for gitoxide. POST negotiation bodies are buffered.
use gix::protocol::transport::client::blocking_io::http::{
    GetResponse, Http, PostBodyDataKind, PostResponse,
};
use gix::utils::io::pipe::{self, Reader, Writer};
use std::{
    io::{self, Read, Write},
    sync::Arc,
    time::Duration,
};

#[derive(Debug, Clone)]
pub(crate) enum TransportError {
    Status(u16),
    Unauthorized,
    Redirect(u16),
    Tls(&'static str),
    Timeout,
    Connect(io::ErrorKind),
    Dns,
    Proxy,
    Other,
}
impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status(n) => write!(f, "HTTP {n}"),
            Self::Unauthorized => {
                f.write_str("authentication required; hgit supports anonymous access only")
            }
            Self::Redirect(n) => write!(
                f,
                "server answered with a redirect (HTTP {n}); redirects are not supported, use the final URL"
            ),
            Self::Tls(e) => write!(f, "{e}"),
            Self::Timeout => f.write_str("HTTP transport timed out"),
            Self::Connect(k) => write!(f, "connection failed: {k}"),
            Self::Dns => f.write_str("host lookup failed"),
            Self::Proxy => f.write_str("proxy connection failed"),
            Self::Other => f.write_str("HTTP transport error"),
        }
    }
}
impl std::error::Error for TransportError {}
fn convert(error: ureq::Error) -> TransportError {
    match error {
        ureq::Error::Rustls(e) => tls_error(&e),
        ureq::Error::Timeout(_) => TransportError::Timeout,
        ureq::Error::HostNotFound => TransportError::Dns,
        ureq::Error::Io(e) => e
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<rustls::Error>())
            .map_or_else(|| TransportError::Connect(e.kind()), tls_error),
        ureq::Error::ConnectProxyFailed(_) | ureq::Error::InvalidProxyUrl => TransportError::Proxy,
        _ => TransportError::Other,
    }
}
fn tls_error(error: &rustls::Error) -> TransportError {
    use rustls::CertificateError as C;
    let message = match error {
        rustls::Error::InvalidCertificate(
            C::NotValidForName | C::NotValidForNameContext { .. },
        ) => "certificate hostname mismatch",
        rustls::Error::InvalidCertificate(C::Expired | C::ExpiredContext { .. }) => {
            "certificate expired"
        }
        rustls::Error::InvalidCertificate(C::UnknownIssuer) => "certificate issuer is unknown",
        _ => "TLS verification or handshake failed",
    };
    TransportError::Tls(message)
}
#[derive(Clone)]
pub(crate) struct Client {
    agent: ureq::Agent,
    last_error: Arc<std::sync::Mutex<Option<TransportError>>>,
    protocol: Option<gix::protocol::transport::Protocol>,
    body_idle_timeout: Duration,
}
impl Client {
    const DEFAULT_BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

    pub(crate) fn new() -> Self {
        Self::with_protocol(None)
    }
    pub(crate) fn with_protocol(protocol: Option<gix::protocol::transport::Protocol>) -> Self {
        Self::with_tls(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
                .build(),
            protocol,
            Self::DEFAULT_BODY_IDLE_TIMEOUT,
        )
    }
    #[cfg(test)]
    fn with_test_root(ca: &[u8]) -> Self {
        let certificate = ureq::tls::Certificate::from_der(ca).to_owned();
        Self::with_tls(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::new_with_certs(&[certificate]))
                .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
                .build(),
            None,
            Self::DEFAULT_BODY_IDLE_TIMEOUT,
        )
    }
    #[cfg(test)]
    fn with_body_idle_timeout(timeout: Duration) -> Self {
        Self::with_tls(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
                .build(),
            None,
            timeout,
        )
    }
    fn with_tls(
        tls: ureq::tls::TlsConfig,
        protocol: Option<gix::protocol::transport::Protocol>,
        body_idle_timeout: Duration,
    ) -> Self {
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .user_agent(concat!("hgit/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .proxy(if cfg!(test) {
                None
            } else {
                ureq::Proxy::try_from_env()
            })
            .build();
        Self {
            agent: config.into(),
            last_error: Arc::new(std::sync::Mutex::new(None)),
            protocol,
            body_idle_timeout,
        }
    }
    pub(crate) fn last_error(&self) -> Option<TransportError> {
        self.last_error.lock().ok().and_then(|error| error.clone())
    }
    fn start(
        &self,
        url: &str,
        headers: Vec<String>,
        post: bool,
    ) -> (Option<Writer>, Reader, Reader) {
        let (hw, hr) = pipe::unidirectional(0);
        let (bw, br) = pipe::unidirectional(0);
        let (pw, mut pr) = pipe::unidirectional(0);
        let agent = self.agent.clone();
        let last_error = Arc::clone(&self.last_error);
        let protocol = self.protocol;
        let body_idle_timeout = self.body_idle_timeout;
        let url = url.to_owned();
        std::thread::spawn(move || {
            let mut data = Vec::new();
            if post && pr.read_to_end(&mut data).is_err() {
                return;
            }
            let mut request = ureq::http::Request::builder()
                .method(if post { "POST" } else { "GET" })
                .uri(&url);
            let mut saw_git_protocol = false;
            for h in normalize_protocol_headers(headers, protocol) {
                if let Some((name, value)) = h.split_once(':') {
                    if name.trim().eq_ignore_ascii_case("git-protocol") {
                        saw_git_protocol = true;
                    }
                    request = request.header(name.trim(), value.trim());
                }
            }
            if !post
                && !saw_git_protocol
                && protocol == Some(gix::protocol::transport::Protocol::V1)
            {
                request = request.header("Git-Protocol", "version=1");
            }
            let result = match request.body(data) {
                Ok(request) => agent.run(request),
                Err(_) => return,
            };
            let result = result.map_err(convert).and_then(|response| {
                let code = response.status().as_u16();
                match code {
                    200..=299 => Ok(response),
                    300..=399 => Err(TransportError::Redirect(code)),
                    401 => Err(TransportError::Unauthorized),
                    _ => Err(TransportError::Status(code)),
                }
            });
            match result {
                Ok(response) => {
                    let mut hw = hw;
                    for (name, value) in response.headers() {
                        if writeln!(hw, "{}: {}", name, value.to_str().unwrap_or("")).is_err() {
                            return;
                        }
                    }
                    drop(hw);
                    let bw = bw;
                    let reader = response.into_body().into_reader();
                    if let Err(err) = pump_body_with_timeout(reader, bw, body_idle_timeout)
                        && let Ok(mut last) = last_error.lock()
                    {
                        *last = Some(err);
                    }
                }
                Err(e) => {
                    if let Ok(mut last) = last_error.lock() {
                        *last = Some(e.clone());
                    }
                    let kind = if matches!(e, TransportError::Unauthorized) {
                        io::ErrorKind::PermissionDenied
                    } else {
                        io::ErrorKind::Other
                    };
                    let _ = hw.channel.send(Err(io::Error::new(kind, e)));
                    drop(hw);
                    drop(bw);
                }
            }
        });
        (if post { Some(pw) } else { None }, hr, br)
    }
}

fn normalize_protocol_headers(
    headers: Vec<String>,
    protocol: Option<gix::protocol::transport::Protocol>,
) -> Vec<String> {
    use gix::protocol::transport::Protocol;
    headers
        .into_iter()
        .filter_map(|h| {
            let Some((name, value)) = h.split_once(':') else {
                return Some(h);
            };
            if !name.trim().eq_ignore_ascii_case("git-protocol") {
                return Some(h);
            }
            let trimmed = value.trim();
            if trimmed == "version=0" || protocol == Some(Protocol::V0) {
                return None;
            }
            Some(h)
        })
        .collect()
}

fn pump_body_with_timeout<R: Read + Send + 'static>(
    mut reader: R,
    mut bw: Writer,
    idle_timeout: Duration,
) -> Result<(), TransportError> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    let _ = tx.send(Ok(Vec::new()));
                    break;
                }
                Ok(n) => {
                    if tx.send(Ok(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });

    loop {
        match rx.recv_timeout(idle_timeout) {
            Ok(Ok(chunk)) if chunk.is_empty() => return Ok(()),
            Ok(Ok(chunk)) => {
                if bw.write_all(&chunk).is_err() {
                    return Ok(());
                }
            }
            Ok(Err(e)) => {
                let kind = e.kind();
                let _ = bw.channel.send(Err(e));
                return Err(TransportError::Connect(kind));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = bw.channel.send(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    TransportError::Timeout,
                )));
                return Err(TransportError::Timeout);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}
impl Http for Client {
    type Headers = Reader;
    type ResponseBody = Reader;
    type PostBody = Writer;
    fn get(
        &mut self,
        url: &str,
        _: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::Result<GetResponse<Reader, Reader>> {
        let (_, headers, body) = self.start(
            url,
            headers.into_iter().map(|h| h.as_ref().to_owned()).collect(),
            false,
        );
        Ok(GetResponse { headers, body })
    }
    fn post(
        &mut self,
        url: &str,
        _: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        _: PostBodyDataKind,
    ) -> gix::Result<PostResponse<Reader, Reader, Writer>> {
        let (post_body, headers, body) = self.start(
            url,
            headers.into_iter().map(|h| h.as_ref().to_owned()).collect(),
            true,
        );
        Ok(PostResponse {
            post_body: post_body.expect("POST pipe"),
            headers,
            body,
        })
    }
    fn configure(&mut self, _: &dyn std::any::Any) -> gix::Result {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufRead, net::TcpListener, sync::mpsc};

    fn accept_bounded(listener: &TcpListener) -> std::net::TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((socket, _)) => {
                    socket
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    socket
                        .set_write_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    return socket;
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("accept failed or timed out: {e}"),
            }
        }
    }

    #[test]
    fn redirect_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let mut socket = accept_bounded(&listener);
            let mut request = [0; 1024];
            let _ = socket.read(&mut request);
            socket.write_all(b"HTTP/1.1 301 Moved Permanently\r\nLocation: http://secret.invalid/\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        let mut client = Client::new();
        let mut response = client
            .get(&format!("http://{addr}/"), "", ["Accept: */*"])
            .unwrap();
        let error = response.headers.fill_buf().unwrap_err().to_string();
        assert!(error.contains("redirect (HTTP 301)"), "{error}");
        assert!(!error.contains("secret"));
        assert!(client.redirected_base_url().is_none());
        worker.join().unwrap();
    }
    #[test]
    fn server_errors_are_reported_on_headers() {
        for (code, expected) in [(401, "authentication required"), (500, "HTTP 500")] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let worker = std::thread::spawn(move || {
                let mut socket = accept_bounded(&listener);
                let mut request = [0; 1024];
                assert!(socket.read(&mut request).unwrap() > 0);
                write!(socket, "HTTP/1.1 {code} Error\r\nContent-Length: 0\r\n\r\n").unwrap();
            });
            let mut response = Client::new()
                .get(&format!("http://{addr}/"), "", std::iter::empty::<&str>())
                .unwrap();
            let error = response.headers.fill_buf().unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
            worker.join().unwrap();
        }
    }
    #[test]
    fn connection_error_arrives_on_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut result = Client::new()
                .get(&format!("http://{addr}/"), "", std::iter::empty::<&str>())
                .unwrap();
            tx.send(result.headers.fill_buf().is_err()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap());
    }
    #[test]
    #[allow(clippy::too_many_lines)] // Keep certificate generation and its server fixture together.
    fn tls_trust_and_name_verification() {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
        use std::process::{Command, Stdio};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let openssl = |args: &[&str]| {
            let status = Command::new("timeout")
                .args(["20s", "openssl"])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", dir)
                .current_dir(dir)
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("openssl is required for TLS tests");
            assert!(status.success(), "openssl failed: {args:?}");
        };
        openssl(&[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
            "-days",
            "1",
            "-subj",
            "/CN=Test CA",
        ]);
        openssl(&[
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "server.key",
            "-out",
            "server.csr",
            "-subj",
            "/CN=localhost",
        ]);
        std::fs::write(
            dir.join("ext"),
            "subjectAltName=IP:127.0.0.1,DNS:certificate-sentinel.invalid\nextendedKeyUsage=serverAuth\n",
        )
        .unwrap();
        openssl(&[
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "server.pem",
            "-days",
            "1",
            "-extfile",
            "ext",
        ]);
        openssl(&[
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-out",
            "expired.pem",
            "-not_before",
            "20000101000000Z",
            "-not_after",
            "20000102000000Z",
            "-extfile",
            "ext",
        ]);
        let ca = CertificateDer::from_pem_file(dir.join("ca.pem")).unwrap();
        let cert = CertificateDer::from_pem_file(dir.join("server.pem")).unwrap();
        let key = PrivateKeyDer::from_pem_file(dir.join("server.key")).unwrap();
        let expired = CertificateDer::from_pem_file(dir.join("expired.pem")).unwrap();
        let expired_config =
            rustls::ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![expired], key.clone_key())
                .unwrap();
        let config =
            rustls::ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            for attempt in 0..4 {
                let socket = accept_bounded(&listener);
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let selected = if attempt == 3 {
                    &expired_config
                } else {
                    &config
                };
                let connection = rustls::ServerConnection::new(Arc::new(selected.clone())).unwrap();
                let mut stream = rustls::StreamOwned::new(connection, socket);
                let mut request = [0; 1024];
                if stream.read(&mut request).is_ok() {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                }
            }
        });
        let url = format!("https://127.0.0.1:{}/", addr.port());
        let mut response = Client::with_test_root(ca.as_ref())
            .get(&url, "", std::iter::empty::<&str>())
            .unwrap();
        let mut headers = String::new();
        response.headers.read_to_string(&mut headers).unwrap();
        let mut body = String::new();
        response.body.read_to_string(&mut body).unwrap();
        assert_eq!(body, "ok");
        let mut response = Client::new()
            .get(&url, "", std::iter::empty::<&str>())
            .unwrap();
        let err = response.headers.fill_buf().unwrap_err().to_string();
        assert!(err.contains("issuer is unknown"), "{err}");
        let wrong = format!("https://localhost:{}/url-sentinel", addr.port());
        let mut response = Client::with_test_root(ca.as_ref())
            .get(&wrong, "", std::iter::empty::<&str>())
            .unwrap();
        let err = response.headers.fill_buf().unwrap_err().to_string();
        assert!(err.contains("hostname mismatch"), "{err}");
        assert!(
            !err.contains("127.0.0.2")
                && !err.contains("127.0.0.1")
                && !err.contains("localhost")
                && !err.contains("certificate-sentinel")
                && !err.contains("url-sentinel"),
            "{err}"
        );
        let mut response = Client::with_test_root(ca.as_ref())
            .get(&url, "", std::iter::empty::<&str>())
            .unwrap();
        let err = response.headers.fill_buf().unwrap_err().to_string();
        assert!(err.contains("expired"), "{err}");
        worker.join().unwrap();
    }

    #[test]
    fn protocol_v0_omits_header_and_v1_sends_version_1() {
        use gix::protocol::transport::Protocol;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let mut captured = Vec::new();
            for _ in 0..2 {
                let mut socket = accept_bounded(&listener);
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                loop {
                    let n = socket.read(&mut buf).unwrap();
                    req.extend_from_slice(&buf[..n]);
                    if req.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                captured.push(String::from_utf8_lossy(&req).into_owned());
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
            }
            captured
        });
        let url = format!("http://127.0.0.1:{}/info/refs", addr.port());
        let mut r0 = Client::with_protocol(Some(Protocol::V0))
            .get(&url, "", ["Git-Protocol: version=0"])
            .unwrap();
        let mut hdr = String::new();
        r0.headers.read_to_string(&mut hdr).unwrap();
        let mut body = String::new();
        r0.body.read_to_string(&mut body).unwrap();
        assert_eq!(body, "ok");

        let mut r1 = Client::with_protocol(Some(Protocol::V1))
            .get(&url, "", std::iter::empty::<&str>())
            .unwrap();
        hdr.clear();
        r1.headers.read_to_string(&mut hdr).unwrap();
        body.clear();
        r1.body.read_to_string(&mut body).unwrap();
        assert_eq!(body, "ok");

        let reqs = worker.join().unwrap();
        assert!(
            !reqs[0].to_ascii_lowercase().contains("git-protocol:"),
            "v0 should omit Git-Protocol header: {}",
            reqs[0]
        );
        assert!(
            reqs[1]
                .to_ascii_lowercase()
                .contains("git-protocol: version=1"),
            "v1 should send Git-Protocol: version=1: {}",
            reqs[1]
        );
    }

    #[test]
    fn stalled_body_times_out_on_inactivity_and_drop_cancels_promptly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            // Connection 1: send headers + partial body, then stall longer than idle timeout.
            let mut s1 = accept_bounded(&listener);
            let mut req = [0u8; 512];
            let _ = s1.read(&mut req);
            let _ = s1.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhi");
            std::thread::sleep(Duration::from_millis(500));
            drop(s1);

            // Connection 2: consumer drops reader after headers/first bytes.
            let mut s2 = accept_bounded(&listener);
            let _ = s2.read(&mut req);
            let _ = s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhi");
            let _ = done_tx.send(());
            std::thread::sleep(Duration::from_millis(200));
        });

        let url = format!("http://127.0.0.1:{}/pack", addr.port());
        let mut r1 = Client::with_body_idle_timeout(Duration::from_millis(120))
            .get(&url, "", std::iter::empty::<&str>())
            .unwrap();
        let mut hdr = String::new();
        r1.headers.read_to_string(&mut hdr).unwrap();
        let mut buf = Vec::new();
        let err = r1.body.read_to_end(&mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");

        let mut r2 = Client::with_body_idle_timeout(Duration::from_secs(5))
            .get(&url, "", std::iter::empty::<&str>())
            .unwrap();
        hdr.clear();
        r2.headers.read_to_string(&mut hdr).unwrap();
        drop(r2.body);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }
}
