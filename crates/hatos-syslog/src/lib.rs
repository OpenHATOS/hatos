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

/// Format the per-boot identifier used as the syslog hostname.
#[must_use]
pub fn boot_hostname(id: [u8; 16]) -> String {
    format!("hatos-{:032x}", u128::from_be_bytes(id))
}

/// Recognize the hostname format generated for a HATOS boot.
#[must_use]
pub fn is_boot_hostname(host: &str) -> bool {
    host.strip_prefix("hatos-").is_some_and(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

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
    use proptest::prelude::*;
    use std::fs;
    use tempfile::TempDir;

    fn placeholders() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in ["client.pem", "server.pem", "ca.pem"] {
            fs::write(
                dir.path().join(name),
                "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----\n",
            )
            .unwrap();
        }
        for name in ["client.key", "server.key"] {
            fs::write(
                dir.path().join(name),
                "-----BEGIN PRIVATE KEY-----\nYWJj\n-----END PRIVATE KEY-----\n",
            )
            .unwrap();
        }
        dir
    }

    mod positive {
        use super::*;

        #[test]
        fn is_boot_hostname_accepts_the_generated_form() {
            assert!(is_boot_hostname("hatos-00112233445566778899aabbccddeeff"));
        }

        #[test]
        fn boot_hostname_is_hatos_and_32_lowercase_hex_digits() {
            assert_eq!(
                boot_hostname([
                    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc,
                    0xdd, 0xee, 0xff
                ]),
                "hatos-00112233445566778899aabbccddeeff"
            );
            assert_eq!(
                boot_hostname([0; 16]),
                "hatos-00000000000000000000000000000000"
            );
        }

        #[test]
        fn frames_round_trip_in_order() -> io::Result<()> {
            let mut wire = Vec::new();
            write_frame(&mut wire, "é\nlog")?;
            write_frame(&mut wire, "next")?;
            assert_eq!(wire, b"6 \xc3\xa9\nlog4 next");
            let mut input = wire.as_slice();
            assert_eq!(
                read_frame(&mut input)?.as_deref(),
                Some("é\nlog".as_bytes())
            );
            assert_eq!(read_frame(&mut input)?.as_deref(), Some(b"next".as_slice()));
            assert_eq!(read_frame(&mut input)?, None);
            Ok(())
        }

        #[test]
        fn a_frame_of_exactly_8192_bytes_is_accepted_both_ways() -> io::Result<()> {
            let message = "a".repeat(8192);
            let mut wire = Vec::new();
            write_frame(&mut wire, &message)?;
            assert!(wire.starts_with(b"8192 "));
            assert_eq!(
                read_frame(&mut wire.as_slice())?,
                Some(message.into_bytes())
            );
            Ok(())
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn is_boot_hostname_rejects_other_forms() {
            assert!(!is_boot_hostname("hatos-00112233445566778899aabbccddeef"));
            assert!(!is_boot_hostname("hatos-00112233445566778899aabbccddeeff0"));
            assert!(!is_boot_hostname("hatos-00112233445566778899aabbccddeefF"));
            assert!(!is_boot_hostname("hatos-00112233445566778899aabbccddeef-"));
            assert!(!is_boot_hostname("00112233445566778899aabbccddeeff"));
            assert!(!is_boot_hostname("hatos-"));
        }

        #[test]
        fn write_frame_rejects_empty_and_oversize_messages() {
            for message in [String::new(), "a".repeat(8193)] {
                let mut wire = Vec::new();
                let error = write_frame(&mut wire, &message).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert_eq!(error.to_string(), "invalid syslog frame length");
                assert_eq!(wire, []);
            }
        }

        #[test]
        fn read_frame_rejects_bad_length_prefixes() {
            for (mut bytes, expected) in [
                (b"0 ".as_slice(), "invalid syslog frame length"),
                (b"01 a", "invalid syslog frame length"),
                (b"8193 ", "syslog frame too large"),
                (b"99999999999999999999 ", "syslog frame too large"),
                (b"x ", "invalid syslog frame length"),
                (b" 1 a", "invalid syslog frame length"),
                (b"12", "invalid syslog frame length"),
                (b"1", "invalid syslog frame length"),
            ] {
                let error = read_frame(&mut bytes).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{bytes:?}");
                assert_eq!(error.to_string(), expected, "{bytes:?}");
            }
            assert_eq!(
                read_frame(&mut b"3 ab".as_slice()).unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
        }

        #[test]
        fn configs_fail_when_the_role_certificate_is_missing() {
            let client = placeholders();
            fs::remove_file(client.path().join("client.pem")).unwrap();
            assert_eq!(
                client_config(client.path()).unwrap_err().to_string(),
                "I/O error: No such file or directory (os error 2)"
            );
            let server = placeholders();
            fs::remove_file(server.path().join("server.pem")).unwrap();
            assert_eq!(
                server_config(server.path()).unwrap_err().to_string(),
                "I/O error: No such file or directory (os error 2)"
            );
        }

        #[test]
        fn configs_fail_when_the_role_key_is_missing() {
            let client = placeholders();
            fs::remove_file(client.path().join("client.key")).unwrap();
            assert_eq!(
                client_config(client.path()).unwrap_err().to_string(),
                "I/O error: No such file or directory (os error 2)"
            );
            let server = placeholders();
            fs::remove_file(server.path().join("server.key")).unwrap();
            assert_eq!(
                server_config(server.path()).unwrap_err().to_string(),
                "I/O error: No such file or directory (os error 2)"
            );
        }

        #[test]
        fn roots_rejects_an_empty_trust_store() {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("ca.pem"), "").unwrap();
            assert_eq!(
                roots(dir.path()).unwrap_err().to_string(),
                "empty syslog trust store"
            );
        }

        #[test]
        fn roots_rejects_a_certificate_that_is_not_der() {
            let dir = placeholders();
            assert_eq!(
                roots(dir.path()).unwrap_err().to_string(),
                "invalid peer certificate: BadEncoding"
            );
        }

        #[test]
        fn configs_check_the_trust_store_before_the_identity() {
            let dir = placeholders();
            fs::write(dir.path().join("ca.pem"), "").unwrap();
            assert_eq!(
                client_config(dir.path()).unwrap_err().to_string(),
                "empty syslog trust store"
            );
            assert_eq!(
                server_config(dir.path()).unwrap_err().to_string(),
                "empty syslog trust store"
            );
        }
    }

    mod robustness {
        use super::*;

        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn any_nonempty_message_up_to_8192_bytes_round_trips(
                length in prop_oneof![Just(1usize), Just(2), Just(8191), Just(8192), 1usize..=8192],
                chars in prop::collection::vec(prop_oneof![Just('a'), Just('é'), Just('界'), Just('😀')], 0..256),
            ) {
                let mut message = String::new();
                for ch in chars {
                    if message.len() + ch.len_utf8() <= length { message.push(ch); }
                }
                message.push_str(&"a".repeat(length - message.len()));
                prop_assert_eq!(message.len(), length);
                let mut wire = Vec::new();
                write_frame(&mut wire, &message).unwrap();
                prop_assert_eq!(read_frame(&mut wire.as_slice()).unwrap(), Some(message.into_bytes()));
            }

            #[test]
            fn complete_and_truncated_bodies_follow_the_declared_length(
                (body, truncated) in prop_oneof![Just(1usize), Just(2), Just(8191), Just(8192), 1usize..=8192]
                    .prop_flat_map(|length| (prop::collection::vec(any::<u8>(), length), any::<bool>())),
            ) {
                let mut wire = format!("{} ", body.len()).into_bytes();
                let available = if truncated { body.len() - 1 } else { body.len() };
                wire.extend_from_slice(&body[..available]);
                let result = read_frame(&mut wire.as_slice());
                if truncated {
                    prop_assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
                } else {
                    prop_assert_eq!(result.unwrap(), Some(body));
                }
            }

            #[test]
            fn read_frame_on_arbitrary_bytes_returns_a_frame_none_or_a_named_error(
                input in prop::collection::vec(any::<u8>(), 0..=8300),
            ) {
                match read_frame(&mut input.as_slice()) {
                    Ok(Some(frame)) => prop_assert!(frame.len() <= 8192),
                    Ok(None) => prop_assert!(input.is_empty()),
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                        prop_assert!(error.to_string() == "invalid syslog frame length" || error.to_string() == "syslog frame too large");
                    }
                    Err(error) => prop_assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof),
                }
            }
        }
    }
}
