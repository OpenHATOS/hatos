//! Blocking TLS HTTP client for the OTLP exporters.

use async_trait::async_trait;
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use ureq::http::{HeaderMap, HeaderName, HeaderValue, Uri};
use ureq::tls::{Certificate, ClientCert, PemItem, PrivateKey, RootCerts, TlsConfig, parse_pem};

const MAX_RESPONSE: u64 = 1024 * 1024;

/// `ureq`-backed TLS client. The gateway constructor uses the HATOS development CA
/// and presents the guest client certificate.
///
/// Requests block the calling thread; the SDK runs exporters on their own threads.
#[derive(Clone, Debug)]
pub struct MtlsClient {
    agent: ureq::Agent,
    receiver: Option<Uri>,
    headers: HeaderMap,
}

fn invalid(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

impl MtlsClient {
    /// Load `ca.pem`, `client.pem` and `client.key` from `tls_dir`.
    ///
    /// # Errors
    /// Returns an error when `tls_dir` contains `..`, or a file is missing or is not valid PEM.
    pub fn new(tls_dir: &Path) -> io::Result<Self> {
        if tls_dir
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "TLS directory must not contain `..`",
            ));
        }
        let ca = std::fs::read(tls_dir.join("ca.pem"))?;
        let chain = std::fs::read(tls_dir.join("client.pem"))?;
        let key = std::fs::read(tls_dir.join("client.key"))?;
        let ca = Certificate::from_pem(&ca).map_err(invalid)?;
        let leaf = Certificate::from_pem(&chain).map_err(invalid)?;
        let key = PrivateKey::from_pem(&key).map_err(invalid)?;
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&[ca]))
            .client_cert(Some(ClientCert::new_with_certs(&[leaf], key)))
            .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
            .build();
        Ok(Self::with_tls(tls, None, HeaderMap::new()))
    }

    /// Builds a TLS client for one receiver using `ca.pem` and optional `headers`.
    ///
    /// # Errors
    /// Returns an error for missing trust roots or invalid credential files.
    pub fn for_receiver(receiver: Uri, directory: &Path) -> io::Result<Self> {
        if receiver.scheme_str() != Some("https") || receiver.host().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "OTLP receiver must use HTTPS",
            ));
        }
        // Production passes a fixed directory. The receiver URI only selects the destination.
        // Tracking: OpenHATOS/hatos#378
        // nosec
        let bundle = std::fs::read(directory.join("ca.pem"))?;
        let mut roots = Vec::new();
        for item in parse_pem(&bundle) {
            if let PemItem::Certificate(cert) = item.map_err(invalid)? {
                roots.push(cert);
            }
        }
        if roots.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty OTLP CA bundle",
            ));
        }
        // The headers file uses the fixed production directory and a literal name.
        // Tracking: OpenHATOS/hatos#379
        // nosec
        let headers = match std::fs::read_to_string(directory.join("headers")) {
            Ok(contents) => parse_headers(&contents)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => HeaderMap::new(),
            Err(error) => return Err(error),
        };
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&roots))
            .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
            .build();
        Ok(Self::with_tls(tls, Some(receiver), headers))
    }

    fn with_tls(tls: TlsConfig, receiver: Option<Uri>, headers: HeaderMap) -> Self {
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .new_agent();
        Self {
            agent,
            receiver,
            headers,
        }
    }
}

fn parse_headers(contents: &str) -> io::Result<HeaderMap> {
    let invalid_header =
        || io::Error::new(io::ErrorKind::InvalidData, "invalid OTLP request headers");
    let mut headers = HeaderMap::new();
    for line in contents.lines().filter(|line| !line.trim().is_empty()) {
        let (name, value) = line.split_once(':').ok_or_else(invalid_header)?;
        let name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| invalid_header())?;
        if matches!(
            name.as_str(),
            "host" | "content-length" | "transfer-encoding" | "content-type" | "content-encoding"
        ) {
            return Err(invalid_header());
        }
        let mut value = HeaderValue::from_str(value.trim()).map_err(|_| invalid_header())?;
        value.set_sensitive(true);
        if headers.insert(name, value).is_some() {
            return Err(invalid_header());
        }
    }
    Ok(headers)
}

#[async_trait]
impl HttpClient for MtlsClient {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let (mut parts, body) = request.into_parts();
        if let Some(receiver) = &self.receiver {
            if parts.uri.scheme() != receiver.scheme()
                || parts.uri.authority() != receiver.authority()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "OTLP request changed receiver origin",
                )
                .into());
            }
            for (name, value) in &self.headers {
                parts.headers.insert(name, value.clone());
            }
        }
        let request = Request::from_parts(parts, body.to_vec());
        let response = self.agent.run(request)?;
        let (parts, mut body) = response.into_parts();
        let mut data = Vec::new();
        body.as_reader().take(MAX_RESPONSE).read_to_end(&mut data)?;
        Ok(Response::from_parts(parts, Bytes::from(data)))
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::process::Command;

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

    /// Writes `ca.pem`, `server.pem/.key` (IP 127.0.0.1) and `client.pem/.key` into `dir`.
    pub(crate) fn write_tls_dir(dir: &Path, cn: &str) {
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
                &format!("/CN={cn}"),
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
}

#[cfg(test)]
mod tests {
    use super::test_support::write_tls_dir;
    use super::*;

    #[test]
    fn a_tls_dir_with_a_parent_component_is_rejected() {
        let error = MtlsClient::new(Path::new("/etc/hatos/../shadow"))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    use opentelemetry_http::{HttpClient, Request};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    /// Serves one request; returns `(head, body, client_cert_seen)`.
    fn serve_once(
        config: hatos_syslog::rustls::ServerConfig,
    ) -> (
        std::net::SocketAddr,
        std::thread::JoinHandle<(String, Vec<u8>, bool)>,
    ) {
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let conn = hatos_syslog::rustls::ServerConnection::new(config).unwrap();
            let mut tls = hatos_syslog::rustls::StreamOwned::new(conn, tcp);
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head, mut body) = loop {
                let n = tls.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break (
                        String::from_utf8_lossy(&buf[..i]).into_owned(),
                        buf[i + 4..].to_vec(),
                    );
                }
            };
            let want: usize = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse().unwrap())
                })
                .unwrap_or(0);
            while body.len() < want {
                let n = tls.read(&mut chunk).unwrap();
                body.extend_from_slice(&chunk[..n]);
            }
            let cert = tls.conn.peer_certificates().is_some_and(|c| !c.is_empty());
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            tls.flush().unwrap();
            (head, body, cert)
        });
        (addr, handle)
    }

    fn request(addr: std::net::SocketAddr) -> Request<opentelemetry_http::Bytes> {
        Request::post(format!("https://{addr}/v1/traces"))
            .header("content-type", "application/x-protobuf")
            .body(opentelemetry_http::Bytes::from_static(b"hello"))
            .unwrap()
    }

    #[test]
    fn posts_protobuf_with_client_certificate() {
        let dir = tempfile::tempdir().unwrap();
        write_tls_dir(dir.path(), "test CA");
        let (addr, server) = serve_once(hatos_syslog::server_config(dir.path()).unwrap());
        let client = MtlsClient::new(dir.path()).unwrap();
        let response = futures_executor::block_on(client.send_bytes(request(addr))).unwrap();
        assert_eq!(response.status(), 200);
        let (head, body, cert) = server.join().unwrap();
        assert!(head.starts_with("POST /v1/traces HTTP/1.1"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: application/x-protobuf")
        );
        assert_eq!(body, b"hello");
        assert!(cert, "client certificate was not presented");
    }

    #[test]
    fn posts_to_https_receiver_with_configured_headers() {
        use hatos_syslog::rustls::{
            ServerConfig,
            pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
        };

        let dir = tempfile::tempdir().unwrap();
        write_tls_dir(dir.path(), "test CA");
        let certificate = CertificateDer::from_pem_file(dir.path().join("server.pem")).unwrap();
        let key = PrivateKeyDer::from_pem_file(dir.path().join("server.key")).unwrap();
        let server = ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap();
        let (addr, server) = serve_once(server);
        std::fs::write(
            dir.path().join("headers"),
            "Authorization: Bearer test-only\n",
        )
        .unwrap();
        let receiver = format!("https://{addr}/otlp").parse().unwrap();
        let client = MtlsClient::for_receiver(receiver, dir.path()).unwrap();

        let wrong_origin = request("127.0.0.1:1".parse().unwrap());
        let error = futures_executor::block_on(client.send_bytes(wrong_origin)).unwrap_err();
        assert!(error.to_string().contains("changed receiver origin"));

        let request = Request::post(format!("https://{addr}/otlp/v1/traces"))
            .body(Bytes::from_static(b"hello"))
            .unwrap();
        let response = futures_executor::block_on(client.send_bytes(request)).unwrap();
        assert_eq!(response.status(), 200);
        let (head, body, cert) = server.join().unwrap();
        assert!(head.starts_with("POST /otlp/v1/traces HTTP/1.1"));
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer test-only")
        );
        assert_eq!(body, b"hello");
        assert!(!cert);
    }

    #[test]
    fn rejects_invalid_or_duplicate_headers() {
        for input in [
            "no separator",
            "bad name: value",
            "auth: a\nauth: b",
            "Host: other",
        ] {
            assert!(parse_headers(input).is_err());
        }
        let headers = parse_headers("\nAuthorization: Bearer test-only\n").unwrap();
        assert!(headers["authorization"].is_sensitive());
    }

    #[test]
    fn rejects_server_from_other_ca() {
        let server_dir = tempfile::tempdir().unwrap();
        let client_dir = tempfile::tempdir().unwrap();
        write_tls_dir(server_dir.path(), "server CA");
        write_tls_dir(client_dir.path(), "other CA");
        let config = Arc::new(hatos_syslog::server_config(server_dir.path()).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((tcp, _)) = listener.accept() {
                let conn = hatos_syslog::rustls::ServerConnection::new(config).unwrap();
                let mut tls = hatos_syslog::rustls::StreamOwned::new(conn, tcp);
                let _ = tls.read(&mut [0u8; 16]);
            }
        });
        let client = MtlsClient::new(client_dir.path()).unwrap();
        assert!(futures_executor::block_on(client.send_bytes(request(addr))).is_err());
    }
}
