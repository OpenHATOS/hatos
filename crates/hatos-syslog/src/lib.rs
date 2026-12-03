//! TLS configuration and octet-counted syslog framing for RFC 5425.
use std::{
    io::{self, Read, Write},
    path::Path,
    sync::Arc,
};

pub use rustls;
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier,
};

const MAX_FRAME: usize = 8192;

type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

fn identity(directory: &Path, role: &str) -> io::Result<Identity> {
    let certificates = CertificateDer::pem_file_iter(directory.join(format!("{role}.pem")))
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let key = PrivateKeyDer::from_pem_file(directory.join(format!("{role}.key")))
        .map_err(io::Error::other)?;
    Ok((certificates, key))
}

fn roots(directory: &Path) -> io::Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for certificate in
        CertificateDer::pem_file_iter(directory.join("ca.pem")).map_err(io::Error::other)?
    {
        roots
            .add(certificate.map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
    }
    if roots.is_empty() {
        return Err(io::Error::other("empty syslog trust store"));
    }
    Ok(roots)
}

/// Load the CA and the guest's client certificate and key.
/// # Errors
/// Returns an error for missing or invalid TLS credentials.
pub fn client_config(directory: &Path) -> io::Result<ClientConfig> {
    let (certificates, key) = identity(directory, "client")?;
    ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots(directory)?)
        .with_client_auth_cert(certificates, key)
        .map_err(io::Error::other)
}

/// Load the CA and collector identity, requiring authenticated clients.
/// # Errors
/// Returns an error for missing or invalid TLS credentials.
pub fn server_config(directory: &Path) -> io::Result<ServerConfig> {
    let (certificates, key) = identity(directory, "server")?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots(directory)?),
        Arc::clone(&provider),
    )
    .build()
    .map_err(io::Error::other)?;
    ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certificates, key)
        .map_err(io::Error::other)
}

/// Write one octet-counted syslog frame.
/// # Errors
/// Returns an error if the frame is oversized or the write fails.
pub fn write_frame(output: &mut impl Write, message: &str) -> io::Result<()> {
    if message.is_empty() || message.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid syslog frame length",
        ));
    }
    write!(output, "{} ", message.len())?;
    output.write_all(message.as_bytes())
}

/// Read one octet-counted syslog frame, or return no frame at a clean EOF.
/// # Errors
/// Returns an error on invalid framing or an incomplete read.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut length = 0;
    loop {
        let mut byte = [0];
        if input.read(&mut byte)? == 0 && length == 0 {
            return Ok(None);
        }
        match byte[0] {
            b' ' if length > 0 => break,
            b'0'..=b'9' if length > 0 || byte[0] != b'0' => {
                length = length * 10 + usize::from(byte[0] - b'0');
                if length > MAX_FRAME {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "syslog frame too large",
                    ));
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid syslog frame length",
                ));
            }
        }
    }
    let mut message = vec![0; length];
    input.read_exact(&mut message)?;
    Ok(Some(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_counts_bytes_and_rejects_bad_lengths() -> io::Result<()> {
        let mut wire = Vec::new();
        write_frame(&mut wire, "é\nlog")?;
        write_frame(&mut wire, "next")?;
        let mut input = wire.as_slice();
        assert_eq!(
            read_frame(&mut input)?.as_deref(),
            Some("é\nlog".as_bytes())
        );
        assert_eq!(read_frame(&mut input)?.as_deref(), Some(b"next".as_slice()));
        assert_eq!(read_frame(&mut input)?, None);
        for mut invalid in [b"0 ".as_slice(), b"8193 ", b"3 ab", b"1", b"x "] {
            assert!(read_frame(&mut invalid).is_err());
        }
        Ok(())
    }
}
