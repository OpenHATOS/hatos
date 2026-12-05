//! Blocking mutual-TLS HTTP client for the OTLP exporters.

use async_trait::async_trait;
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use ureq::tls::{Certificate, ClientCert, PrivateKey, RootCerts, TlsConfig};

const MAX_RESPONSE: u64 = 1024 * 1024;

/// `ureq`-backed client that trusts only the HATOS development CA and presents
/// the guest client certificate.
///
/// Requests block the calling thread; the SDK runs exporters on their own threads.
#[derive(Clone, Debug)]
pub struct MtlsClient {
    agent: ureq::Agent,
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
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(2)))
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .new_agent();
        Ok(Self { agent })
    }
}

#[async_trait]
impl HttpClient for MtlsClient {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let (parts, body) = request.into_parts();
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
        dir: &std::path::Path,
    ) -> (
        std::net::SocketAddr,
        std::thread::JoinHandle<(String, Vec<u8>, bool)>,
    ) {
        let config = Arc::new(hatos_syslog::server_config(dir).unwrap());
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
        let (addr, server) = serve_once(dir.path());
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
