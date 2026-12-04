//! Hardware-accelerated H.264 (`/dev/video0`) + 48 kHz PCM (`/dev/audio`) media player
//! invoked via `hatosctl play --video <src> [--audio <src>] [--fps <rate>] [--seconds <max>]`.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufReader, Read, Write},
    net::TcpStream,
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};

/// Parsed source specification: either a local filesystem path or an `http://host:port/path` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaSource {
    File(String),
    Http {
        host: String,
        port: u16,
        path: String,
    },
}

/// Parse a local path or `http://host[:port]/path` string into a [`MediaSource`].
pub fn parse_source(spec: &str) -> Result<MediaSource, String> {
    let Some(rest) = spec.strip_prefix("http://") else {
        if spec.is_empty() {
            return Err("empty media source".into());
        }
        return Ok(MediaSource::File(spec.to_string()));
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("missing host in URL: {spec}"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let port = p
                .parse::<u16>()
                .map_err(|_| format!("invalid port in URL: {spec}"))?;
            (h.to_string(), port)
        }
        _ => (authority.to_string(), 80),
    };
    Ok(MediaSource::Http {
        host,
        port,
        path: path.to_string(),
    })
}

/// Reader wrapper carrying leftover body bytes read alongside the HTTP response header.
struct PrefixedReader<R> {
    prefix: Vec<u8>,
    offset: usize,
    inner: R,
}

impl<R: Read> Read for PrefixedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.offset < self.prefix.len() {
            let n = buf.len().min(self.prefix.len() - self.offset);
            buf[..n].copy_from_slice(&self.prefix[self.offset..self.offset + n]);
            self.offset += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

fn open_stream(source: &MediaSource) -> Result<Box<dyn Read + Send>, Box<dyn std::error::Error>> {
    match source {
        MediaSource::File(path) => Ok(Box::new(BufReader::with_capacity(
            256 * 1024,
            File::open(path)?,
        ))),
        MediaSource::Http { host, port, path } => {
            let mut stream = TcpStream::connect((host.as_str(), *port))?;
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            let req = format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            stream.write_all(req.as_bytes())?;
            stream.flush()?;

            let mut hdr = Vec::with_capacity(512);
            let mut tmp = [0u8; 1024];
            let header_end = loop {
                let n = stream.read(&mut tmp)?;
                if n == 0 {
                    return Err("unexpected EOF while reading HTTP header".into());
                }
                hdr.extend_from_slice(&tmp[..n]);
                if let Some(pos) = hdr.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
                if hdr.len() > 16_384 {
                    return Err("HTTP header exceeded 16 KiB".into());
                }
            };
            let status_line = std::str::from_utf8(&hdr[..header_end])
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("");
            if !status_line.contains(" 200") {
                return Err(format!("HTTP error for {path}: {status_line}").into());
            }
            let leftover = hdr[header_end + 4..].to_vec();
            Ok(Box::new(BufReader::with_capacity(
                256 * 1024,
                PrefixedReader {
                    prefix: leftover,
                    offset: 0,
                    inner: stream,
                },
            )))
        }
    }
}

/// Locate the next H.264 Annex-B start code (`00 00 01` or `00 00 00 01`) at or after `from`.
#[must_use]
pub fn find_start_code(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    if from + 3 > buf.len() {
        return None;
    }
    let mut i = from;
    while i + 3 <= buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 {
            if buf[i + 2] == 1 {
                return Some((i, 3));
            }
            if i + 4 <= buf.len() && buf[i + 2] == 0 && buf[i + 3] == 1 {
                return Some((i, 4));
            }
        }
        i += 1;
    }
    None
}

/// Incremental H.264 Annex-B access-unit (frame) splitter.
#[derive(Default)]
pub struct AnnexBSplitter {
    buf: Vec<u8>,
    scan_pos: usize,
    seen_vcl: bool,
}

impl AnnexBSplitter {
    /// Push newly read bitstream bytes into the splitter buffer.
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Pop the next complete access unit (frame) if an access-unit boundary is present.
    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        loop {
            let Some((sc_pos, sc_len)) = find_start_code(&self.buf, self.scan_pos) else {
                // Keep the last 3 bytes in case a start code straddles the next read.
                self.scan_pos = self.buf.len().saturating_sub(3);
                return None;
            };
            let nal_pos = sc_pos + sc_len;
            // Need at least 2 bytes past start code (NAL header + first slice byte for ue(0) test).
            if nal_pos + 2 > self.buf.len() {
                self.scan_pos = sc_pos;
                return None;
            }
            let nal_type = self.buf[nal_pos] & 0x1f;
            let is_vcl = (1..=5).contains(&nal_type);
            let is_first_slice = is_vcl && (self.buf[nal_pos + 1] & 0x80) != 0;
            let starts_new_au = matches!(nal_type, 6..=9) || is_first_slice;

            if self.seen_vcl && starts_new_au && sc_pos > 0 {
                let frame = self.buf.drain(..sc_pos).collect::<Vec<u8>>();
                self.scan_pos = 0;
                self.seen_vcl = false;
                return Some(frame);
            }
            if is_vcl {
                self.seen_vcl = true;
            }
            self.scan_pos = nal_pos + 1;
        }
    }

    /// Drain any remaining buffered bytes at EOF as the final frame.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        if self.buf.is_empty() {
            return None;
        }
        self.scan_pos = 0;
        self.seen_vcl = false;
        Some(std::mem::take(&mut self.buf))
    }
}

struct PlayConfig {
    video_src: MediaSource,
    audio_src: Option<MediaSource>,
    fps: f64,
    max_seconds: Option<f64>,
}

fn parse_play_args(
    mut args: impl Iterator<Item = String>,
) -> Result<PlayConfig, Box<dyn std::error::Error>> {
    let mut video_spec: Option<String> = None;
    let mut audio_spec: Option<String> = None;
    let mut fps: f64 = 30.0;
    let mut max_seconds: Option<f64> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--video" => {
                video_spec = Some(
                    args.next()
                        .ok_or("--video requires a path or http:// URL")?,
                );
            }
            "--audio" => {
                audio_spec = Some(
                    args.next()
                        .ok_or("--audio requires a path or http:// URL")?,
                );
            }
            "--fps" => {
                let raw = args.next().ok_or("--fps requires a positive number")?;
                fps = raw.parse::<f64>()?;
                if !fps.is_finite() || fps <= 0.0 {
                    return Err("--fps must be positive".into());
                }
            }
            "--seconds" => {
                let raw = args.next().ok_or("--seconds requires a positive number")?;
                let secs = raw.parse::<f64>()?;
                if !secs.is_finite() || secs <= 0.0 {
                    return Err("--seconds must be positive".into());
                }
                max_seconds = Some(secs);
            }
            other => return Err(format!("unknown play option: {other}").into()),
        }
    }

    let video_src = parse_source(&video_spec.ok_or("hatosctl play requires --video <src>")?)?;
    let audio_src = match audio_spec {
        Some(spec) => Some(parse_source(&spec)?),
        None => None,
    };
    Ok(PlayConfig {
        video_src,
        audio_src,
        fps,
        max_seconds,
    })
}

/// Entry point for `hatosctl play --video <src> [--audio <src>] [--fps <rate>] [--seconds <max>]`.
pub fn run_play(args: impl Iterator<Item = String>) -> Result<(), Box<dyn std::error::Error>> {
    let PlayConfig {
        video_src,
        audio_src,
        fps,
        max_seconds,
    } = parse_play_args(args)?;

    let mut video_reader = open_stream(&video_src)?;
    let mut video_dev = OpenOptions::new().write(true).open("/dev/video0")?;

    let barrier = Arc::new(Barrier::new(if audio_src.is_some() { 2 } else { 1 }));
    let audio_handle = if let Some(src) = audio_src {
        let mut audio_reader = open_stream(&src)?;
        let mut audio_dev = OpenOptions::new().write(true).open("/dev/audio")?;
        let audio_barrier = Arc::clone(&barrier);
        Some(thread::spawn(move || -> Result<u64, String> {
            let mut buf = vec![0u8; 16_384];
            let mut total = 0u64;
            audio_barrier.wait();
            let start = Instant::now();
            loop {
                if let Some(limit) = max_seconds
                    && start.elapsed().as_secs_f64() >= limit
                {
                    break;
                }
                let n = audio_reader.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                // Write every byte intact (never drop `n % 4` tail bytes after HTTP headers,
                // which would byte-shift 16-bit s16le samples into static); `/dev/audio`
                // reassembles 4-byte stereo frames across arbitrary write boundaries.
                audio_dev.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                total += n as u64;
            }
            Ok(total)
        }))
    } else {
        None
    };

    let mut splitter = AnnexBSplitter::default();
    let mut chunk = vec![0u8; 65_536];
    let mut frames_sent: u64 = 0;
    let mut bytes_sent: u64 = 0;
    let frame_period = Duration::from_secs_f64(1.0 / fps);

    barrier.wait();
    let start = Instant::now();
    let mut eof = false;

    loop {
        if let Some(limit) = max_seconds
            && start.elapsed().as_secs_f64() >= limit
        {
            break;
        }
        if let Some(frame) = splitter.next_frame() {
            video_dev.write_all(&frame)?;
            frames_sent += 1;
            bytes_sent += frame.len() as u64;
            let target =
                frame_period.saturating_mul(u32::try_from(frames_sent).unwrap_or(u32::MAX));
            if let Some(rem) = target.checked_sub(start.elapsed()) {
                thread::sleep(rem);
            }
            continue;
        }
        if eof {
            if let Some(last) = splitter.finish() {
                video_dev.write_all(&last)?;
                frames_sent += 1;
                bytes_sent += last.len() as u64;
            }
            break;
        }
        let n = video_reader.read(&mut chunk)?;
        if n == 0 {
            eof = true;
        } else {
            splitter.push(&chunk[..n]);
        }
    }

    drop(video_dev);
    let audio_bytes = match audio_handle {
        Some(h) => h.join().map_err(|_| "audio playback thread panicked")??,
        None => 0,
    };
    let elapsed_ms = start.elapsed().as_millis();
    println!(
        "play: done frames={frames_sent} video_bytes={bytes_sent} audio_bytes={audio_bytes} elapsed_ms={elapsed_ms}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_and_http_sources() {
        assert_eq!(
            parse_source("/data/crab.h264").unwrap(),
            MediaSource::File("/data/crab.h264".into())
        );
        assert_eq!(
            parse_source("http://192.168.1.199:18081/crab.h264").unwrap(),
            MediaSource::Http {
                host: "192.168.1.199".into(),
                port: 18081,
                path: "/crab.h264".into(),
            }
        );
        assert_eq!(
            parse_source("http://192.168.1.199/clip.pcm").unwrap(),
            MediaSource::Http {
                host: "192.168.1.199".into(),
                port: 80,
                path: "/clip.pcm".into(),
            }
        );
        assert!(parse_source("").is_err());
        assert!(parse_source("http://192.168.1.199:bad/x").is_err());
    }

    #[test]
    fn annexb_splitter_groups_sps_pps_idr_and_splits_following_frames() {
        let mut stream = Vec::new();
        // Frame 1: SPS (7) + PPS (8) + IDR slice (5, first_mb=0 => 0x88) + second slice (5, first_mb>0 => 0x40)
        stream.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x1f]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xee, 0x3c]);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0xaa]);
        stream.extend_from_slice(&[0, 0, 1, 0x65, 0x40, 0xbb]);
        let frame1_len = stream.len();
        // Frame 2: non-IDR P-slice (1, first_mb=0 => 0x9a)
        stream.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9a, 0xcc]);
        let frame2_len = stream.len() - frame1_len;
        // Frame 3: AUD (9) + non-IDR slice (1, first_mb=0 => 0x9a)
        stream.extend_from_slice(&[0, 0, 0, 1, 0x09, 0x30]);
        stream.extend_from_slice(&[0, 0, 1, 0x41, 0x9a, 0xdd]);
        let frame3_len = stream.len() - frame1_len - frame2_len;

        let mut sp = AnnexBSplitter::default();
        // Feed in small irregular chunks to verify boundary reassembly.
        for part in stream.chunks(5) {
            sp.push(part);
        }
        let f1 = sp.next_frame().expect("frame 1");
        assert_eq!(f1.len(), frame1_len);
        let f2 = sp.next_frame().expect("frame 2");
        assert_eq!(f2.len(), frame2_len);
        assert!(sp.next_frame().is_none());
        let f3 = sp.finish().expect("frame 3 at EOF");
        assert_eq!(f3.len(), frame3_len);
        assert!(sp.finish().is_none());
    }

    #[test]
    fn prefixed_reader_preserves_unaligned_http_leftover_bytes() {
        // Regression test: an HTTP header whose length is not a multiple of 4 leaves an
        // unaligned prefix (here 5 bytes); every PCM byte must pass through verbatim so
        // 16-bit s16le samples never byte-shift into static.
        let expected: Vec<u8> = (0..64u8).collect();
        let mut reader = PrefixedReader {
            prefix: expected[..5].to_vec(),
            offset: 0,
            inner: &expected[5..],
        };
        let mut out = Vec::new();
        let mut tmp = [0u8; 7];
        loop {
            let n = reader.read(&mut tmp).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&tmp[..n]);
        }
        assert_eq!(out, expected);
    }
}
