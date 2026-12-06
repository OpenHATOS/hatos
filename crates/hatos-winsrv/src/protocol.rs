use std::io::{self, Read, Write};

/// Win32 handle representation (`u64`, with `0` = null / invalid).
pub type WinHandle = u64;

/// Maximum IPC frame size (4 MiB).
const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Windows Registry root hives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u64)]
pub enum RegHive {
    ClassesRoot = 0x8000_0000,
    CurrentUser = 0x8000_0001,
    LocalMachine = 0x8000_0002,
    Users = 0x8000_0003,
}

impl RegHive {
    /// Decode a standard `HKEY_*` constant.
    #[must_use]
    pub const fn from_hkey(val: u64) -> Option<Self> {
        match val & 0xFFFF_FFFF {
            0x8000_0000 => Some(Self::ClassesRoot),
            0x8000_0001 => Some(Self::CurrentUser),
            0x8000_0002 => Some(Self::LocalMachine),
            0x8000_0003 => Some(Self::Users),
            _ => None,
        }
    }

    /// Canonical hive name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ClassesRoot => "HKCR",
            Self::CurrentUser => "HKCU",
            Self::LocalMachine => "HKLM",
            Self::Users => "HKU",
        }
    }
}

/// Registry value types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegValue {
    Sz(String),
    ExpandSz(String),
    Binary(Vec<u8>),
    Dword(u32),
    Qword(u64),
    MultiSz(Vec<String>),
}

impl RegValue {
    /// Win32 `REG_*` type code.
    #[must_use]
    pub const fn type_id(&self) -> u32 {
        match self {
            Self::Sz(_) => 1,
            Self::ExpandSz(_) => 2,
            Self::Binary(_) => 3,
            Self::Dword(_) => 4,
            Self::MultiSz(_) => 7,
            Self::Qword(_) => 11,
        }
    }
}

/// Wait result matching Win32 `WAIT_*` codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum WaitStatus {
    Signaled = 0x0000_0000,
    Abandoned = 0x0000_0080,
    Timeout = 0x0000_0102,
    Failed = 0xFFFF_FFFF,
}

/// Requests sent from a `hatos-win32` client to `hatos-winsrv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Ping,
    CreateEvent {
        manual_reset: bool,
        initial_state: bool,
        name: Option<String>,
    },
    SetEvent {
        handle: WinHandle,
    },
    ResetEvent {
        handle: WinHandle,
    },
    CreateMutex {
        initial_owner: bool,
        tid: u32,
        name: Option<String>,
    },
    ReleaseMutex {
        handle: WinHandle,
        tid: u32,
    },
    CreateSemaphore {
        initial_count: i32,
        max_count: i32,
        name: Option<String>,
    },
    ReleaseSemaphore {
        handle: WinHandle,
        release_count: i32,
    },
    WaitSingle {
        handle: WinHandle,
        tid: u32,
        timeout_ms: u32,
    },
    WaitMultiple {
        handles: Vec<WinHandle>,
        wait_all: bool,
        tid: u32,
        timeout_ms: u32,
    },
    DuplicateHandle {
        handle: WinHandle,
    },
    CloseHandle {
        handle: WinHandle,
    },
    RegOpenKey {
        root: WinHandle,
        subkey: String,
        create: bool,
    },
    RegQueryValue {
        key: WinHandle,
        name: String,
    },
    RegSetValue {
        key: WinHandle,
        name: String,
        value: RegValue,
    },
    RegDeleteValue {
        key: WinHandle,
        name: String,
    },
    RegEnumKey {
        key: WinHandle,
        index: u32,
    },
    RegEnumValue {
        key: WinHandle,
        index: u32,
    },
}

/// Responses returned by `hatos-winsrv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Pong,
    Handle {
        handle: WinHandle,
        already_existed: bool,
    },
    Bool(bool),
    PrevCount(i32),
    Wait(WaitStatus, u32),
    RegValue(RegValue),
    RegEnumName(String),
    Error(u32),
}

/// Write a length-prefixed frame to `w`.
///
/// # Errors
/// Returns an `io::Error` if writing fails or the frame exceeds `MAX_FRAME_LEN`.
pub fn write_frame<W: Write>(w: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame exceeds maximum length",
        ));
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

/// Read a length-prefixed frame from `r`.
///
/// # Errors
/// Returns an `io::Error` on EOF, invalid length, or read failure.
pub fn read_frame<R: Read>(r: &mut R) -> io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = usize::try_from(u32::from_le_bytes(len_buf))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame length overflow"))?;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame exceeds maximum length",
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

/// Encode a [`Request`] into bytes.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn encode_request(req: &Request) -> Vec<u8> {
    let mut out = Vec::new();
    match req {
        Request::Ping => out.push(0),
        Request::CreateEvent {
            manual_reset,
            initial_state,
            name,
        } => {
            out.push(1);
            out.push(u8::from(*manual_reset));
            out.push(u8::from(*initial_state));
            put_opt_str(&mut out, name.as_deref());
        }
        Request::SetEvent { handle } => {
            out.push(2);
            out.extend_from_slice(&handle.to_le_bytes());
        }
        Request::ResetEvent { handle } => {
            out.push(3);
            out.extend_from_slice(&handle.to_le_bytes());
        }
        Request::CreateMutex {
            initial_owner,
            tid,
            name,
        } => {
            out.push(4);
            out.push(u8::from(*initial_owner));
            out.extend_from_slice(&tid.to_le_bytes());
            put_opt_str(&mut out, name.as_deref());
        }
        Request::ReleaseMutex { handle, tid } => {
            out.push(5);
            out.extend_from_slice(&handle.to_le_bytes());
            out.extend_from_slice(&tid.to_le_bytes());
        }
        Request::CreateSemaphore {
            initial_count,
            max_count,
            name,
        } => {
            out.push(6);
            out.extend_from_slice(&initial_count.to_le_bytes());
            out.extend_from_slice(&max_count.to_le_bytes());
            put_opt_str(&mut out, name.as_deref());
        }
        Request::ReleaseSemaphore {
            handle,
            release_count,
        } => {
            out.push(7);
            out.extend_from_slice(&handle.to_le_bytes());
            out.extend_from_slice(&release_count.to_le_bytes());
        }
        Request::WaitSingle {
            handle,
            tid,
            timeout_ms,
        } => {
            out.push(8);
            out.extend_from_slice(&handle.to_le_bytes());
            out.extend_from_slice(&tid.to_le_bytes());
            out.extend_from_slice(&timeout_ms.to_le_bytes());
        }
        Request::WaitMultiple {
            handles,
            wait_all,
            tid,
            timeout_ms,
        } => {
            out.push(9);
            out.push(u8::from(*wait_all));
            out.extend_from_slice(&tid.to_le_bytes());
            out.extend_from_slice(&timeout_ms.to_le_bytes());
            put_u32(&mut out, u32::try_from(handles.len()).unwrap_or(0));
            for h in handles {
                out.extend_from_slice(&h.to_le_bytes());
            }
        }
        Request::DuplicateHandle { handle } => {
            out.push(10);
            out.extend_from_slice(&handle.to_le_bytes());
        }
        Request::CloseHandle { handle } => {
            out.push(11);
            out.extend_from_slice(&handle.to_le_bytes());
        }
        Request::RegOpenKey {
            root,
            subkey,
            create,
        } => {
            out.push(12);
            out.extend_from_slice(&root.to_le_bytes());
            out.push(u8::from(*create));
            put_str(&mut out, subkey);
        }
        Request::RegQueryValue { key, name } => {
            out.push(13);
            out.extend_from_slice(&key.to_le_bytes());
            put_str(&mut out, name);
        }
        Request::RegSetValue { key, name, value } => {
            out.push(14);
            out.extend_from_slice(&key.to_le_bytes());
            put_str(&mut out, name);
            encode_reg_value(&mut out, value);
        }
        Request::RegDeleteValue { key, name } => {
            out.push(15);
            out.extend_from_slice(&key.to_le_bytes());
            put_str(&mut out, name);
        }
        Request::RegEnumKey { key, index } => {
            out.push(16);
            out.extend_from_slice(&key.to_le_bytes());
            put_u32(&mut out, *index);
        }
        Request::RegEnumValue { key, index } => {
            out.push(17);
            out.extend_from_slice(&key.to_le_bytes());
            put_u32(&mut out, *index);
        }
    }
    out
}

/// Decode a [`Request`] from bytes.
///
/// # Errors
/// Returns `io::Error` if the payload is truncated or has an unknown tag.
pub fn decode_request(buf: &[u8]) -> io::Result<Request> {
    let mut cur = Cursor::new(buf);
    let tag = cur.u8()?;
    match tag {
        0 => Ok(Request::Ping),
        1 => Ok(Request::CreateEvent {
            manual_reset: cur.u8()? != 0,
            initial_state: cur.u8()? != 0,
            name: cur.opt_str()?,
        }),
        2 => Ok(Request::SetEvent { handle: cur.u64()? }),
        3 => Ok(Request::ResetEvent { handle: cur.u64()? }),
        4 => Ok(Request::CreateMutex {
            initial_owner: cur.u8()? != 0,
            tid: cur.u32()?,
            name: cur.opt_str()?,
        }),
        5 => Ok(Request::ReleaseMutex {
            handle: cur.u64()?,
            tid: cur.u32()?,
        }),
        6 => Ok(Request::CreateSemaphore {
            initial_count: cur.i32()?,
            max_count: cur.i32()?,
            name: cur.opt_str()?,
        }),
        7 => Ok(Request::ReleaseSemaphore {
            handle: cur.u64()?,
            release_count: cur.i32()?,
        }),
        8 => Ok(Request::WaitSingle {
            handle: cur.u64()?,
            tid: cur.u32()?,
            timeout_ms: cur.u32()?,
        }),
        9 => {
            let wait_all = cur.u8()? != 0;
            let tid = cur.u32()?;
            let timeout_ms = cur.u32()?;
            let count = usize::try_from(cur.u32()?)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "handle count"))?;
            if count > 64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many wait handles",
                ));
            }
            let mut handles = Vec::with_capacity(count);
            for _ in 0..count {
                handles.push(cur.u64()?);
            }
            Ok(Request::WaitMultiple {
                handles,
                wait_all,
                tid,
                timeout_ms,
            })
        }
        10 => Ok(Request::DuplicateHandle { handle: cur.u64()? }),
        11 => Ok(Request::CloseHandle { handle: cur.u64()? }),
        12 => Ok(Request::RegOpenKey {
            root: cur.u64()?,
            create: cur.u8()? != 0,
            subkey: cur.str()?,
        }),
        13 => Ok(Request::RegQueryValue {
            key: cur.u64()?,
            name: cur.str()?,
        }),
        14 => Ok(Request::RegSetValue {
            key: cur.u64()?,
            name: cur.str()?,
            value: decode_reg_value(&mut cur)?,
        }),
        15 => Ok(Request::RegDeleteValue {
            key: cur.u64()?,
            name: cur.str()?,
        }),
        16 => Ok(Request::RegEnumKey {
            key: cur.u64()?,
            index: cur.u32()?,
        }),
        17 => Ok(Request::RegEnumValue {
            key: cur.u64()?,
            index: cur.u32()?,
        }),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown request tag",
        )),
    }
}

/// Encode a [`Response`] into bytes.
#[must_use]
pub fn encode_response(resp: &Response) -> Vec<u8> {
    let mut out = Vec::new();
    match resp {
        Response::Pong => out.push(0),
        Response::Handle {
            handle,
            already_existed,
        } => {
            out.push(1);
            out.extend_from_slice(&handle.to_le_bytes());
            out.push(u8::from(*already_existed));
        }
        Response::Bool(b) => {
            out.push(2);
            out.push(u8::from(*b));
        }
        Response::PrevCount(c) => {
            out.push(3);
            out.extend_from_slice(&c.to_le_bytes());
        }
        Response::Wait(st, idx) => {
            out.push(4);
            put_u32(&mut out, *st as u32);
            put_u32(&mut out, *idx);
        }
        Response::RegValue(v) => {
            out.push(5);
            encode_reg_value(&mut out, v);
        }
        Response::RegEnumName(s) => {
            out.push(6);
            put_str(&mut out, s);
        }
        Response::Error(code) => {
            out.push(7);
            put_u32(&mut out, *code);
        }
    }
    out
}

/// Decode a [`Response`] from bytes.
///
/// # Errors
/// Returns `io::Error` if the payload is truncated or malformed.
pub fn decode_response(buf: &[u8]) -> io::Result<Response> {
    let mut cur = Cursor::new(buf);
    match cur.u8()? {
        0 => Ok(Response::Pong),
        1 => Ok(Response::Handle {
            handle: cur.u64()?,
            already_existed: cur.u8()? != 0,
        }),
        2 => Ok(Response::Bool(cur.u8()? != 0)),
        3 => Ok(Response::PrevCount(cur.i32()?)),
        4 => {
            let st_raw = cur.u32()?;
            let st = match st_raw {
                0x0000_0000 => WaitStatus::Signaled,
                0x0000_0080 => WaitStatus::Abandoned,
                0x0000_0102 => WaitStatus::Timeout,
                _ => WaitStatus::Failed,
            };
            Ok(Response::Wait(st, cur.u32()?))
        }
        5 => Ok(Response::RegValue(decode_reg_value(&mut cur)?)),
        6 => Ok(Response::RegEnumName(cur.str()?)),
        7 => Ok(Response::Error(cur.u32()?)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown response tag",
        )),
    }
}

fn encode_reg_value(out: &mut Vec<u8>, val: &RegValue) {
    match val {
        RegValue::Sz(s) => {
            out.push(1);
            put_str(out, s);
        }
        RegValue::ExpandSz(s) => {
            out.push(2);
            put_str(out, s);
        }
        RegValue::Binary(b) => {
            out.push(3);
            put_u32(out, u32::try_from(b.len()).unwrap_or(0));
            out.extend_from_slice(b);
        }
        RegValue::Dword(v) => {
            out.push(4);
            put_u32(out, *v);
        }
        RegValue::Qword(v) => {
            out.push(5);
            out.extend_from_slice(&v.to_le_bytes());
        }
        RegValue::MultiSz(items) => {
            out.push(6);
            put_u32(out, u32::try_from(items.len()).unwrap_or(0));
            for item in items {
                put_str(out, item);
            }
        }
    }
}

fn decode_reg_value(cur: &mut Cursor<'_>) -> io::Result<RegValue> {
    match cur.u8()? {
        1 => Ok(RegValue::Sz(cur.str()?)),
        2 => Ok(RegValue::ExpandSz(cur.str()?)),
        3 => {
            let len = usize::try_from(cur.u32()?)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "binary len"))?;
            Ok(RegValue::Binary(cur.bytes(len)?.to_vec()))
        }
        4 => Ok(RegValue::Dword(cur.u32()?)),
        5 => Ok(RegValue::Qword(cur.u64()?)),
        6 => {
            let count = usize::try_from(cur.u32()?)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "multi_sz len"))?;
            let mut items = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                items.push(cur.str()?);
            }
            Ok(RegValue::MultiSz(items))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown RegValue tag",
        )),
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_u32(out, u32::try_from(s.len()).unwrap_or(0));
    out.extend_from_slice(s.as_bytes());
}

fn put_opt_str(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(v) => {
            out.push(1);
            put_str(out, v);
        }
        None => out.push(0),
    }
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn bytes(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "overflow"))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated"))?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u32(&mut self) -> io::Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self) -> io::Result<i32> {
        let b = self.bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> io::Result<u64> {
        let b = self.bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn str(&mut self) -> io::Result<String> {
        let len = usize::try_from(self.u32()?)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "str len"))?;
        let b = self.bytes(len)?;
        std::str::from_utf8(b)
            .map(ToOwned::to_owned)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8"))
    }

    fn opt_str(&mut self) -> io::Result<Option<String>> {
        if self.u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some(self.str()?))
        }
    }
}
