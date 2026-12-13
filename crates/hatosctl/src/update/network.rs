//! HTTPS fetch and download verification for the signed demo channel.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use hatos_release::{
    Error, VerifyingKey,
    bundle::Platform,
    channel::{Channel, MAX_METADATA},
    update::{self, Host},
};
use sha2::{Digest, Sha256};
use ureq::{
    Agent, Body,
    http::{Response, StatusCode},
    tls::TlsConfig,
};

const ORIGIN: &str = "https://updates.openhatos.org";
const ATTEMPTS: u32 = 3;
const BODY_GRACE_SECS: u64 = 120;
const BUNDLE_BYTES_PER_SEC: u64 = 256 * 1024;

pub(super) fn run(
    fetch: bool,
    host: &mut dyn Host,
    key: &VerifyingKey,
    data: &Path,
    out: &mut impl Write,
) -> Result<(), Error> {
    let repo = Repository::public();
    let platform = host.platform();
    let Some(channel) = repo.newer(host, key, out)? else {
        return Ok(());
    };
    if fetch {
        let mut file = tempfile::tempfile_in(data)?;
        let url = format!("{}{}", repo.origin, channel.object_path(platform));
        download(&repo.agent, &url, &channel, &mut file, out)?;
        update::verify_bundle(&mut file, key, platform)?;
        writeln!(out, "downloaded and verified {} bytes", channel.bundle_len)?;
        out.flush()?;
        file.rewind()?;
        let result = update::stage_network(host, key, &mut file, &channel)?;
        writeln!(
            out,
            "staged release {} in slot {}; run hatosctl update trial",
            result.manifest.version, result.slot
        )?;
    }
    Ok(())
}

pub(super) struct Repository<'a> {
    origin: &'a str,
    agent: Agent,
}

impl Repository<'_> {
    pub(super) fn public() -> Self {
        let agent: Agent = Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(600)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_body(Some(Duration::from_secs(BODY_GRACE_SECS)))
            .tls_config(
                TlsConfig::builder()
                    .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
                    .build(),
            )
            .build()
            .into();
        Self {
            origin: ORIGIN,
            agent,
        }
    }

    #[cfg(test)]
    pub(super) fn loopback(origin: &str) -> Repository<'_> {
        Repository {
            origin,
            agent: Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(Duration::from_secs(5)))
                .build()
                .into(),
        }
    }

    fn newer(
        &self,
        host: &mut dyn Host,
        key: &VerifyingKey,
        out: &mut impl Write,
    ) -> Result<Option<Channel>, Error> {
        let channel = self.channel(key, host.platform())?;
        let (confirmed, floor) = update::generations(host)?;
        writeln!(
            out,
            "confirmed generation {confirmed}; channel release {} (generation {})",
            channel.version, channel.generation
        )?;
        if channel.generation <= floor {
            writeln!(out, "no release newer than generation {floor}")?;
            return Ok(None);
        }
        Ok(Some(channel))
    }

    pub(super) fn stage_nvme(
        &self,
        host: &mut dyn Host,
        key: &VerifyingKey,
        out: &mut impl Write,
    ) -> Result<update::Staged, Error> {
        let channel = self.newer(host, key, out)?.ok_or(Error::NotNewer)?;
        out.flush()?;
        let url = format!("{}{}", self.origin, channel.object_path(host.platform()));
        let mut response = request(&self.agent, &url, channel.bundle_len)
            .call()
            .map_err(io::Error::other)?;
        validate_response(&response, channel.bundle_len, 0, None)?;
        let body = SignedBody {
            reader: response.body_mut().as_reader(),
            remaining: channel.bundle_len,
            digest: Some(Sha256::new()),
            expected: channel
                .digest()
                .ok_or_else(|| Error::Refused("invalid channel digest".into()))?,
        };
        update::stage_network(host, key, body, &channel)
    }

    fn channel(&self, key: &VerifyingKey, platform: Platform) -> Result<Channel, Error> {
        let mut reply = self
            .agent
            .get(&format!("{}{}", self.origin, platform.channel_path()))
            .header("Cache-Control", "no-cache")
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(io::Error::other)?;
        if reply.status() != StatusCode::OK {
            return Err(Error::Refused(format!(
                "update channel returned {}",
                reply.status()
            )));
        }
        let mut signed = Vec::new();
        reply
            .body_mut()
            .as_reader()
            .take(MAX_METADATA + 1)
            .read_to_end(&mut signed)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Channel::verify(&signed, key, now.as_secs(), platform)
    }
}

// The NVMe stager holds back block zero until the decoder checks EOF.
// Check the encoded object at that boundary without a second copy on /data.
struct SignedBody<R> {
    reader: R,
    remaining: u64,
    digest: Option<Sha256>,
    expected: [u8; 32],
}

impl<R: Read> Read for SignedBody<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let Some(digest) = self.digest.as_mut() else {
            return Ok(0);
        };
        let n = self.reader.read(buf)?;
        self.remaining = self
            .remaining
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other("release exceeds signed size"))?;
        if n != 0 {
            digest.update(&buf[..n]);
        } else if self.remaining != 0
            || self
                .digest
                .take()
                .is_none_or(|hash| hash.finalize()[..] != self.expected)
        {
            return Err(io::Error::other(
                "release does not match signed size and digest",
            ));
        }
        Ok(n)
    }
}

fn download(
    agent: &Agent,
    url: &str,
    channel: &Channel,
    file: &mut File,
    out: &mut impl Write,
) -> Result<(), Error> {
    let mut etag = None;
    for attempt in 0..ATTEMPTS {
        if file.metadata()?.len() == channel.bundle_len {
            break;
        }
        if let Err(error) = download_attempt(agent, url, channel.bundle_len, file, &mut etag) {
            writeln!(
                out,
                "download attempt {} received {} of {} bytes: {error}",
                attempt + 1,
                file.metadata()?.len(),
                channel.bundle_len
            )?;
            out.flush()?;
            if attempt + 1 == ATTEMPTS {
                return Err(error);
            }
            thread::sleep(Duration::from_secs(1 << attempt));
        }
    }
    let length = file.metadata()?.len();
    file.rewind()?;
    let mut digest = Sha256::new();
    let mut reader = BufReader::new(&mut *file);
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        digest.update(bytes);
        let len = bytes.len();
        reader.consume(len);
    }
    let digest: [u8; 32] = digest.finalize().into();
    if length != channel.bundle_len || channel.digest() != Some(digest) {
        return Err(Error::Refused(
            "downloaded bundle does not match the signed size and digest".into(),
        ));
    }
    file.rewind()?;
    Ok(())
}

fn bundle_body_timeout(total: u64) -> Duration {
    // A body timeout covers the whole response, including periods of progress.
    Duration::from_secs(BODY_GRACE_SECS + total.div_ceil(BUNDLE_BYTES_PER_SEC))
}

fn request(
    agent: &Agent,
    url: &str,
    total: u64,
) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    // The origin can send the entire signed object even when resuming a range.
    let body_timeout = bundle_body_timeout(total);
    agent
        .get(url)
        .header("Accept-Encoding", "identity")
        .config()
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_recv_body(Some(body_timeout))
        .timeout_global(Some(body_timeout + Duration::from_secs(30)))
        .build()
}

fn download_attempt(
    agent: &Agent,
    url: &str,
    total: u64,
    file: &mut File,
    etag: &mut Option<String>,
) -> Result<(), Error> {
    let offset = file.metadata()?.len();
    let mut request = request(agent, url, total);
    if let Some(validator) = etag.as_deref().filter(|_| offset > 0) {
        request = request
            .header("Range", format!("bytes={offset}-"))
            .header("If-Range", validator);
    }
    let mut response = request.call().map_err(io::Error::other)?;
    let start = validate_response(&response, total, offset, etag.as_deref())?;
    if start == 0 {
        file.set_len(0)?;
        *etag = response_etag(&response).map(str::to_owned);
    }
    file.seek(io::SeekFrom::Start(start))?;
    let available = total - start;
    let mut body = response.body_mut().as_reader();
    let copied = io::copy(&mut (&mut body).take(available), file)?;
    if copied != available {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short release download").into());
    }
    match body.read(&mut [0]) {
        Ok(0) => Ok(()),
        result => {
            file.set_len(0)?;
            result?;
            Err(Error::Refused(
                "release response exceeds the signed size".into(),
            ))
        }
    }
}

fn response_etag(response: &Response<Body>) -> Option<&str> {
    response
        .headers()
        .get("etag")?
        .to_str()
        .ok()
        .filter(|value| value.len() >= 2 && value.starts_with('"') && value.ends_with('"'))
}

fn validate_response(
    response: &Response<Body>,
    total: u64,
    offset: u64,
    etag: Option<&str>,
) -> Result<u64, Error> {
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    if header("content-encoding").is_some_and(|encoding| encoding != "identity") {
        return Err(Error::Refused(
            "release response has unexpected content encoding".into(),
        ));
    }
    let start = match response.status() {
        StatusCode::OK => 0,
        StatusCode::PARTIAL_CONTENT
            if offset > 0
                && etag.is_some()
                && response_etag(response) == etag
                && header("content-range")
                    == Some(format!("bytes {offset}-{}/{total}", total - 1).as_str()) =>
        {
            offset
        }
        status => {
            return Err(Error::Refused(format!(
                "unexpected release response {status} or range validator"
            )));
        }
    };
    if header("content-length").is_some_and(|size| size.parse() != Ok(total - start)) {
        return Err(Error::Refused(
            "release response length disagrees with signed metadata".into(),
        ));
    }
    Ok(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };

    #[test]
    fn release_body_budget_accounts_for_the_signed_size() {
        assert_eq!(bundle_body_timeout(1), Duration::from_secs(121));
        assert_eq!(bundle_body_timeout(94_655_035), Duration::from_secs(482));
    }

    fn response(stream: &mut std::net::TcpStream, message: &[u8]) -> String {
        let mut headers = String::new();
        let mut reader = BufReader::new(&mut *stream);
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        stream.write_all(message).unwrap();
        headers.to_ascii_lowercase()
    }

    #[test]
    fn interrupted_download_resumes_at_the_verified_range() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut original, _) = listener.accept().unwrap();
            let request = response(&mut original,
                b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nETag: \"bundle\"\r\nConnection: close\r\n\r\nabc");
            assert!(!request.contains("range:"));
            drop(original);
            let (mut retry, _) = listener.accept().unwrap();
            let request = response(&mut retry,
                b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 3-5/6\r\nETag: \"bundle\"\r\nConnection: close\r\n\r\ndef");
            assert!(request.contains("range: bytes=3-"));
            assert!(request.contains("if-range: \"bundle\""));
        });
        let agent: Agent = Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .into();
        let channel = Channel {
            version: "demo".into(),
            generation: 2,
            bundle_len: 6,
            bundle_sha256: hatos_release::hex::encode(&Sha256::digest(b"abcdef")),
            expires_unix: u64::MAX,
        };
        let mut file = tempfile::tempfile().unwrap();
        let mut output = Vec::new();
        download(
            &agent,
            &format!("http://{address}/bundle"),
            &channel,
            &mut file,
            &mut output,
        )
        .unwrap();
        server.join().unwrap();
        assert!(
            String::from_utf8(output)
                .unwrap()
                .contains("received 3 of 6 bytes")
        );
        let mut content = Vec::new();
        file.read_to_end(&mut content).unwrap();
        assert_eq!(content, b"abcdef");
    }

    #[test]
    fn changed_validator_and_wrong_offsets_are_rejected() {
        let reply = Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("etag", "\"new\"")
            .header("content-range", "bytes 3-5/6")
            .header("content-length", "3")
            .body(Body::builder().data("def"))
            .unwrap();
        assert_eq!(validate_response(&reply, 6, 3, Some("\"new\"")).unwrap(), 3);
        assert!(validate_response(&reply, 6, 3, Some("\"old\"")).is_err());
        assert!(validate_response(&reply, 6, 2, Some("\"new\"")).is_err());
    }
}
