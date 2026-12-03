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

#[derive(Debug)]
pub(crate) enum TransportError {
    Status(u16),
    Unauthorized,
    Redirect(u16),
    Tls(String),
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
        ureq::Error::Rustls(e) => TransportError::Tls(e.to_string()),
        ureq::Error::Timeout(_) => TransportError::Timeout,
        ureq::Error::HostNotFound => TransportError::Dns,
        ureq::Error::Io(e) => TransportError::Connect(e.kind()),
        ureq::Error::ConnectProxyFailed(_) | ureq::Error::InvalidProxyUrl => TransportError::Proxy,
        _ => TransportError::Other,
    }
}
#[derive(Clone)]
pub(crate) struct Client {
    agent: ureq::Agent,
}
impl Client {
    pub(crate) fn new() -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .user_agent(concat!("hgit/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .proxy(ureq::Proxy::try_from_env())
            .build();
        Self {
            agent: config.into(),
        }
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
        let url = url.to_owned();
        std::thread::spawn(move || {
            let mut data = Vec::new();
            if post && pr.read_to_end(&mut data).is_err() {
                return;
            }
            let mut request = ureq::http::Request::builder()
                .method(if post { "POST" } else { "GET" })
                .uri(&url);
            for h in headers {
                if let Some((name, value)) = h.split_once(':') {
                    request = request.header(name.trim(), value.trim());
                }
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
                Ok(mut response) => {
                    let mut hw = hw;
                    for (name, value) in response.headers() {
                        if writeln!(hw, "{}: {}", name, value.to_str().unwrap_or("")).is_err() {
                            return;
                        }
                    }
                    drop(hw);
                    let mut bw = bw;
                    if let Err(e) = io::copy(&mut response.body_mut().as_reader(), &mut bw) {
                        let _ = bw.channel.send(Err(e));
                    }
                }
                Err(e) => {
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

    #[test]
    fn redirect_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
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
}
