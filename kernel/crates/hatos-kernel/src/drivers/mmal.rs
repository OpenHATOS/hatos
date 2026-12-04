//! Bare-metal `VideoCore` IV `MMAL` hardware H.264 video decode & HDMI overlay driver.
//!
//! Talks directly to the Pi 3 B firmware's `"mmal"` VCHIQ service to construct a zero-copy
//! `vc.ril.video_decode` (`H264` -> `OPQV`) -> `vc.ril.video_render` (HDMI HVS overlay)
//! pipeline exposed to userspace as `/dev/video0` and `/proc/video`.
#![expect(
    unsafe_code,
    reason = "MMAL serializes #[repr(C)] wire messages matching VideoCore IV's C ABI"
)]
#![expect(
    clippy::cast_possible_truncation,
    reason = "MMAL message and buffer lengths are bounded by 512 bytes / 1 MiB"
)]

use crate::{
    arch,
    drivers::vchiq::{self, ServiceHandle},
    kprintln,
    sync::IrqSpinLock,
};
use alloc::{format, string::String, vec::Vec};
use core::{
    mem::size_of,
    sync::atomic::{AtomicBool, Ordering},
};

use kernel_core::vchiq_mmal::mmal_fourcc;

const VC_MMAL_VER: i16 = 15;
const VC_MMAL_MIN_VER: i16 = 10;
const MMAL_MSG_MAX_SIZE: usize = 512;

const MMAL_MAGIC: u32 = mmal_fourcc(b'm', b'm', b'a', b'l');
const MMAL_ENCODING_H264: u32 = mmal_fourcc(b'H', b'2', b'6', b'4');
const MMAL_ENCODING_OPAQUE: u32 = mmal_fourcc(b'O', b'P', b'Q', b'V');
const MMAL_EVENT_ERROR: u32 = mmal_fourcc(b'E', b'R', b'R', b'O');
const MMAL_EVENT_EOS: u32 = mmal_fourcc(b'E', b'E', b'O', b'S');
const MMAL_EVENT_FORMAT_CHANGED: u32 = mmal_fourcc(b'E', b'F', b'C', b'H');

const MMAL_TIME_UNKNOWN: i64 = i64::MIN; // BIT_ULL(63)

const MMAL_MSG_TYPE_GET_VERSION: u32 = 3;
const MMAL_MSG_TYPE_COMPONENT_CREATE: u32 = 4;
const MMAL_MSG_TYPE_COMPONENT_DESTROY: u32 = 5;
const MMAL_MSG_TYPE_COMPONENT_ENABLE: u32 = 6;
const MMAL_MSG_TYPE_COMPONENT_DISABLE: u32 = 7;
const MMAL_MSG_TYPE_PORT_INFO_GET: u32 = 8;
const MMAL_MSG_TYPE_PORT_INFO_SET: u32 = 9;
const MMAL_MSG_TYPE_PORT_ACTION: u32 = 10;
const MMAL_MSG_TYPE_BUFFER_FROM_HOST: u32 = 11;
const MMAL_MSG_TYPE_BUFFER_TO_HOST: u32 = 12;
const MMAL_MSG_TYPE_PORT_PARAMETER_SET: u32 = 14;
const MMAL_MSG_TYPE_EVENT_TO_HOST: u32 = 16;
const MMAL_MSG_TYPE_BUFFER_FROM_HOST_ZEROLEN: u32 = 24;

const MMAL_PORT_TYPE_CONTROL: u32 = 1;
const MMAL_PORT_TYPE_INPUT: u32 = 2;
const MMAL_PORT_TYPE_OUTPUT: u32 = 3;

const MMAL_ES_TYPE_VIDEO: u32 = 3;

const MMAL_PORT_ACTION_ENABLE: u32 = 1;
const MMAL_PORT_ACTION_DISABLE: u32 = 2;
const MMAL_PORT_ACTION_CONNECT: u32 = 4;
const MMAL_PORT_ACTION_DISCONNECT: u32 = 5;

const MMAL_BUFFER_HEADER_FLAG_EOS: u32 = 1 << 0;

const MMAL_PARAMETER_DISPLAYREGION: u32 = 2 << 16;
const MMAL_DISPLAY_SET_FULLSCREEN: u32 = 1 << 1;
const MMAL_DISPLAY_SET_MODE: u32 = 1 << 5;
const MMAL_DISPLAY_SET_LAYER: u32 = 1 << 8;
const MMAL_DISPLAY_MODE_LETTERBOX: u32 = 1;

const MMAL_FORMAT_EXTRADATA_MAX_SIZE: usize = 128;
const MMAL_VC_SHORT_DATA: usize = 128;
const MMAL_WORKER_EVENT_SPACE: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmMsgHeader {
    magic: u32,
    msg_type: u32,
    control_service: u32,
    context: u32,
    status: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmVersion {
    flags: u32,
    major: u32,
    minor: u32,
    minimum: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmComponentCreate {
    client_component: u32,
    name: [u8; 128],
    pid: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmComponentCreateReply {
    status: u32,
    component_handle: u32,
    input_num: u32,
    output_num: u32,
    clock_num: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmFract {
    num: i32,
    den: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmVideoFormat {
    width: u32,
    height: u32,
    crop: MmRect,
    frame_rate: MmFract,
    par: MmFract,
    color_space: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmEsFormat {
    es_type: u32,
    encoding: u32,
    encoding_variant: u32,
    es_ptr: u32,
    bitrate: u32,
    flags: u32,
    extradata_size: u32,
    extradata_ptr: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmPort {
    priv_ptr: u32,
    name_ptr: u32,
    port_type: u32,
    index: u16,
    index_all: u16,
    is_enabled: u32,
    format_ptr: u32,
    buffer_num_min: u32,
    buffer_size_min: u32,
    buffer_alignment_min: u32,
    buffer_num_recommended: u32,
    buffer_size_recommended: u32,
    buffer_num: u32,
    buffer_size: u32,
    component_ptr: u32,
    userdata: u32,
    capabilities: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmPortInfoGet {
    component_handle: u32,
    port_type: u32,
    index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmPortInfoReply {
    status: u32,
    component_handle: u32,
    port_type: u32,
    port_index: u32,
    found: i32,
    port_handle: u32,
    port: MmPort,
    format: MmEsFormat,
    video: MmVideoFormat,
    extradata: [u8; MMAL_FORMAT_EXTRADATA_MAX_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmPortInfoSet {
    component_handle: u32,
    port_type: u32,
    port_index: u32,
    port: MmPort,
    format: MmEsFormat,
    video: MmVideoFormat,
    extradata: [u8; MMAL_FORMAT_EXTRADATA_MAX_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmPortActionPort {
    component_handle: u32,
    port_handle: u32,
    action: u32,
    port: MmPort,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmPortActionHandle {
    component_handle: u32,
    port_handle: u32,
    action: u32,
    connect_component_handle: u32,
    connect_port_handle: u32,
    /// `VideoCore` checks `len >= sizeof(mmal_worker_port_action)` (header + 12 + 64-byte union).
    _pad: [u32; 14],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmDriverBuffer {
    magic: u32,
    component_handle: u32,
    port_handle: u32,
    client_context: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmBufferHeader {
    next: u32,
    priv_ptr: u32,
    cmd: u32,
    data: u32,
    alloc_size: u32,
    length: u32,
    offset: u32,
    flags: u32,
    pts: i64,
    dts: i64,
    type_ptr: u32,
    user_data: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MmBufferTypeSpecificVideo {
    planes: u32,
    offset: [u32; 4],
    pitch: [u32; 4],
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmBufferFromHost {
    drvbuf: MmDriverBuffer,
    drvbuf_ref: MmDriverBuffer,
    buffer_header: MmBufferHeader,
    type_specific: MmBufferTypeSpecificVideo,
    is_zero_copy: i32,
    has_reference: i32,
    payload_in_message: u32,
    short_data: [u8; MMAL_VC_SHORT_DATA],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmDisplayRegionValue {
    set: u32,
    display_num: u32,
    fullscreen: i32,
    transform: u32,
    dest_rect: MmRect,
    src_rect: MmRect,
    noaspect: i32,
    mode: u32,
    pixel_x: u32,
    pixel_y: u32,
    layer: i32,
    copyprotect_required: i32,
    alpha: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmEventFormatChanged {
    buffer_size_min: u32,
    buffer_num_min: u32,
    buffer_size_recommended: u32,
    buffer_num_recommended: u32,
    es_ptr: u32,
    format: MmEsFormat,
    video: MmVideoFormat,
    extradata: [u8; MMAL_FORMAT_EXTRADATA_MAX_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MmEventToHost {
    client_component: u32,
    port_type: u32,
    port_num: u32,
    cmd: u32,
    length: u32,
    data: [u8; MMAL_WORKER_EVENT_SPACE],
    delayed_buffer: u32,
}

const _: () = assert!(size_of::<MmMsgHeader>() == 24);
const _: () = assert!(size_of::<MmPort>() == 64);
const _: () = assert!(size_of::<MmPortActionPort>() == 76);
const _: () = assert!(size_of::<MmPortActionHandle>() == 76);
const _: () = assert!(size_of::<MmEsFormat>() == 32);
const _: () = assert!(size_of::<MmVideoFormat>() == 44);
const _: () = assert!(size_of::<MmBufferHeader>() == 56);
const _: () = assert!(size_of::<MmBufferTypeSpecificVideo>() == 40);
const _: () = assert!(size_of::<MmBufferFromHost>() == 272);
const _: () = assert!(size_of::<MmDisplayRegionValue>() == 76);
const _: () = assert!(size_of::<MmMsgHeader>() + size_of::<MmPortInfoReply>() <= MMAL_MSG_MAX_SIZE);
const _: () =
    assert!(size_of::<MmMsgHeader>() + size_of::<MmBufferFromHost>() <= MMAL_MSG_MAX_SIZE);

fn as_bytes<T: Copy>(val: &T) -> &[u8] {
    // SAFETY: All `Mm*` wire structs are `#[repr(C)]` plain old data without uninitialized gaps
    // that are read as Rust invariants; caller zero-initializes buffers before copying.
    unsafe {
        core::slice::from_raw_parts(core::ptr::from_ref::<T>(val).cast::<u8>(), size_of::<T>())
    }
}

fn read_struct<T: Copy>(bytes: &[u8]) -> Option<T> {
    if bytes.len() < size_of::<T>() {
        return None;
    }
    let mut out = core::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: `bytes.len() >= size_of::<T>()` and `T` is a `#[repr(C)]` wire struct.
    unsafe {
        core::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            out.as_mut_ptr().cast::<u8>(),
            size_of::<T>(),
        );
        Some(out.assume_init())
    }
}

fn now_ms() -> u64 {
    let freq = arch::cntfrq_el0().max(1);
    arch::cntpct_el0().saturating_mul(1000) / freq
}

fn poll_yield_step() {
    crate::drivers::audio::poll_periodic();
    for _ in 0..256 {
        core::hint::spin_loop();
    }
}

#[derive(Clone, Copy)]
struct PortState {
    component_handle: u32,
    port_handle: u32,
    port_type: u32,
    index: u32,
    port: MmPort,
    format: MmEsFormat,
    video: MmVideoFormat,
    extradata: [u8; MMAL_FORMAT_EXTRADATA_MAX_SIZE],
    enabled: bool,
}

impl PortState {
    fn from_reply(r: &MmPortInfoReply) -> Self {
        Self {
            component_handle: r.component_handle,
            port_handle: r.port_handle,
            port_type: r.port_type,
            index: r.port_index,
            port: r.port,
            format: r.format,
            video: r.video,
            extradata: r.extradata,
            enabled: r.port.is_enabled != 0,
        }
    }
}

struct Pipeline {
    dec_handle: u32,
    dec_ctrl: PortState,
    dec_in: PortState,
    dec_out: PortState,
    ren_handle: u32,
    ren_ctrl: PortState,
    ren_in: PortState,
    tunnel_connected: bool,
    in_flight: u32,
    max_in_flight: u32,
    chunk_size: usize,
    next_buf_ctx: u32,
    eos_seen: bool,
    pending_fmt_change: Option<MmEventFormatChanged>,
}

struct MmalState {
    ready: bool,
    svc: Option<ServiceHandle>,
    major: u32,
    minor: u32,
    next_ctx: u32,
    pipeline: Option<Pipeline>,
    /// Lifetime & session telemetry for `/proc/video`.
    sessions_opened: u64,
    bytes_fed: u64,
    buffers_sent: u64,
    buffers_returned: u64,
    format_changes: u64,
    eos_events: u64,
    errors: u64,
    width: u32,
    height: u32,
    last_status: u32,
    last_sync_type: u32,
    last_error: &'static str,
}

impl MmalState {
    const fn new() -> Self {
        Self {
            ready: false,
            svc: None,
            major: 0,
            minor: 0,
            next_ctx: 1,
            pipeline: None,
            sessions_opened: 0,
            bytes_fed: 0,
            buffers_sent: 0,
            buffers_returned: 0,
            format_changes: 0,
            eos_events: 0,
            errors: 0,
            width: 0,
            height: 0,
            last_status: 0,
            last_sync_type: 0,
            last_error: "none",
        }
    }
}

static MMAL: IrqSpinLock<MmalState> = IrqSpinLock::new(MmalState::new());
static MMAL_READY: AtomicBool = AtomicBool::new(false);

fn build_msg(msg_type: u32, ctx: u32, payload: &[u8]) -> Vec<u8> {
    let hdr = MmMsgHeader {
        magic: MMAL_MAGIC,
        msg_type,
        control_service: 0,
        context: ctx,
        status: 0,
        padding: 0,
    };
    let mut out = Vec::with_capacity(size_of::<MmMsgHeader>() + payload.len());
    out.extend_from_slice(as_bytes(&hdr));
    out.extend_from_slice(payload);
    out
}

fn handle_async_msg(st: &mut MmalState, raw: &[u8]) {
    let Some(hdr) = read_struct::<MmMsgHeader>(raw) else {
        return;
    };
    let body = &raw[size_of::<MmMsgHeader>()..];
    match hdr.msg_type {
        MMAL_MSG_TYPE_BUFFER_TO_HOST => {
            if let Some(p) = st.pipeline.as_mut() {
                p.in_flight = p.in_flight.saturating_sub(1);
            }
            st.buffers_returned = st.buffers_returned.wrapping_add(1);
        }
        MMAL_MSG_TYPE_EVENT_TO_HOST => {
            if let Some(ev) = read_struct::<MmEventToHost>(body) {
                match ev.cmd {
                    MMAL_EVENT_FORMAT_CHANGED => {
                        st.format_changes = st.format_changes.wrapping_add(1);
                        if let Some(fc) = read_struct::<MmEventFormatChanged>(&ev.data) {
                            st.width = fc.video.crop.width.unsigned_abs().max(fc.video.width);
                            st.height = fc.video.crop.height.unsigned_abs().max(fc.video.height);
                            kprintln!(
                                "mmal: EFCH comp={} port={}:{} {}x{} (crop {}x{}) enc={:#x} bufs={}x{}",
                                ev.client_component,
                                ev.port_type,
                                ev.port_num,
                                fc.video.width,
                                fc.video.height,
                                fc.video.crop.width,
                                fc.video.crop.height,
                                fc.format.encoding,
                                fc.buffer_num_recommended,
                                fc.buffer_size_recommended
                            );
                            if ev.client_component == 0
                                && ev.port_type == MMAL_PORT_TYPE_OUTPUT
                                && let Some(p) = st.pipeline.as_mut()
                            {
                                p.pending_fmt_change = Some(fc);
                            }
                        }
                    }
                    MMAL_EVENT_EOS => {
                        st.eos_events = st.eos_events.wrapping_add(1);
                        if let Some(p) = st.pipeline.as_mut() {
                            p.eos_seen = true;
                        }
                    }
                    MMAL_EVENT_ERROR => {
                        st.errors = st.errors.wrapping_add(1);
                        let code =
                            u32::from_le_bytes([ev.data[0], ev.data[1], ev.data[2], ev.data[3]]);
                        kprintln!(
                            "mmal: EVENT_ERROR comp={} port={}:{} status={code}",
                            ev.client_component,
                            ev.port_type,
                            ev.port_num
                        );
                    }
                    other => {
                        kprintln!(
                            "mmal: event cmd={other:#x} comp={} port={}:{} len={}",
                            ev.client_component,
                            ev.port_type,
                            ev.port_num,
                            ev.length
                        );
                    }
                }
            }
        }
        _ => {}
    }
}

fn send_sync(svc: ServiceHandle, msg_type: u32, payload: &[u8]) -> Result<Vec<u8>, &'static str> {
    let ctx = {
        let mut st = MMAL.lock();
        let c = st.next_ctx;
        st.next_ctx = st.next_ctx.wrapping_add(1).max(1);
        st.last_sync_type = msg_type;
        c
    };
    let wire = build_msg(msg_type, ctx, payload);
    vchiq::send_data(svc, &wire)?;

    let start = now_ms();
    while now_ms().saturating_sub(start) < 3000 {
        if let Some(reply) = vchiq::try_recv_data(svc)
            && let Some(hdr) = read_struct::<MmMsgHeader>(&reply)
        {
            if hdr.msg_type == msg_type && hdr.context == ctx {
                return Ok(reply);
            }
            kprintln!(
                "mmal: async/other reply type={} ctx={} (waiting type={msg_type} ctx={ctx})",
                hdr.msg_type,
                hdr.context
            );
            let mut st = MMAL.lock();
            handle_async_msg(&mut st, &reply);
            continue;
        }
        poll_yield_step();
    }
    kprintln!(
        "mmal: send_sync TIMEOUT type={msg_type} ctx={ctx} payload_len={}",
        payload.len()
    );
    Err("mmal sync reply timeout")
}

fn drain_async(svc: ServiceHandle) {
    while let Some(raw) = vchiq::try_recv_data(svc) {
        let mut st = MMAL.lock();
        handle_async_msg(&mut st, &raw);
    }
}

fn mmal_component_create(
    svc: ServiceHandle,
    client_id: u32,
    name: &str,
) -> Result<MmComponentCreateReply, &'static str> {
    let mut req = MmComponentCreate {
        client_component: client_id,
        name: [0; 128],
        pid: 1,
    };
    let n = name.len().min(127);
    req.name[..n].copy_from_slice(&name.as_bytes()[..n]);
    let reply = send_sync(svc, MMAL_MSG_TYPE_COMPONENT_CREATE, as_bytes(&req))?;
    let body = read_struct::<MmComponentCreateReply>(&reply[size_of::<MmMsgHeader>()..])
        .ok_or("short component_create reply")?;
    if body.status != 0 {
        MMAL.lock().last_status = body.status;
        kprintln!("mmal: create({name}) failed status={}", body.status);
        return Err("mmal component create failed");
    }
    Ok(body)
}

fn mmal_component_op(svc: ServiceHandle, msg_type: u32, handle: u32) -> Result<(), &'static str> {
    let reply = send_sync(svc, msg_type, &handle.to_le_bytes())?;
    let body = &reply[size_of::<MmMsgHeader>()..];
    if body.len() < 4 {
        return Err("short component op reply");
    }
    let status = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    if status != 0 {
        return Err("mmal component op status nonzero");
    }
    Ok(())
}

fn mmal_port_info_get(
    svc: ServiceHandle,
    comp: u32,
    port_type: u32,
    index: u32,
) -> Result<PortState, &'static str> {
    let req = MmPortInfoGet {
        component_handle: comp,
        port_type,
        index,
    };
    let reply = send_sync(svc, MMAL_MSG_TYPE_PORT_INFO_GET, as_bytes(&req))?;
    let body = read_struct::<MmPortInfoReply>(&reply[size_of::<MmMsgHeader>()..])
        .ok_or("short port_info_get reply")?;
    if body.status != 0 {
        return Err("mmal port_info_get failed");
    }
    Ok(PortState::from_reply(&body))
}

fn mmal_port_info_set(svc: ServiceHandle, port: &mut PortState) -> Result<(), &'static str> {
    let req = MmPortInfoSet {
        component_handle: port.component_handle,
        port_type: port.port_type,
        port_index: port.index,
        port: port.port,
        format: port.format,
        video: port.video,
        extradata: port.extradata,
    };
    let reply = send_sync(svc, MMAL_MSG_TYPE_PORT_INFO_SET, as_bytes(&req))?;
    let body = read_struct::<MmPortInfoReply>(&reply[size_of::<MmMsgHeader>()..])
        .ok_or("short port_info_set reply")?;
    if body.status != 0 {
        MMAL.lock().last_status = body.status;
        kprintln!(
            "mmal: port_info_set comp={:#x} type={} idx={} failed status={}",
            port.component_handle,
            port.port_type,
            port.index,
            body.status
        );
        return Err("mmal port_info_set failed");
    }
    *port = mmal_port_info_get(svc, port.component_handle, port.port_type, port.index)?;
    Ok(())
}

fn mmal_port_action_port(
    svc: ServiceHandle,
    port: &mut PortState,
    action: u32,
) -> Result<(), &'static str> {
    let req = MmPortActionPort {
        component_handle: port.component_handle,
        port_handle: port.port_handle,
        action,
        port: port.port,
    };
    let reply = send_sync(svc, MMAL_MSG_TYPE_PORT_ACTION, as_bytes(&req))?;
    let body = &reply[size_of::<MmMsgHeader>()..];
    if body.len() < 4 {
        return Err("short port_action reply");
    }
    let status = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    if status != 0 {
        MMAL.lock().last_status = status;
        kprintln!(
            "mmal: port_action({action}) comp={:#x} port={} failed status={status}",
            port.component_handle,
            port.port_handle
        );
        return Err("mmal port_action failed");
    }
    *port = mmal_port_info_get(svc, port.component_handle, port.port_type, port.index)?;
    Ok(())
}

fn mmal_port_action_handle(
    svc: ServiceHandle,
    src: &PortState,
    action: u32,
    dst_comp: u32,
    dst_port: u32,
) -> Result<(), &'static str> {
    let req = MmPortActionHandle {
        component_handle: src.component_handle,
        port_handle: src.port_handle,
        action,
        connect_component_handle: dst_comp,
        connect_port_handle: dst_port,
        _pad: [0; 14],
    };
    let reply = send_sync(svc, MMAL_MSG_TYPE_PORT_ACTION, as_bytes(&req))?;
    let body = &reply[size_of::<MmMsgHeader>()..];
    if body.len() < 4 {
        return Err("short port_action_handle reply");
    }
    let status = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    if status != 0 {
        MMAL.lock().last_status = status;
        kprintln!(
            "mmal: port_action_handle({action}) src={:#x}:{} dst={:#x}:{} failed status={status}",
            src.component_handle,
            src.port_handle,
            dst_comp,
            dst_port
        );
        return Err("mmal port_action_handle failed");
    }
    Ok(())
}

fn mmal_port_parameter_set(
    svc: ServiceHandle,
    port: &PortState,
    param_id: u32,
    value: &[u8],
) -> Result<(), &'static str> {
    let mut payload = Vec::with_capacity(16 + value.len());
    payload.extend_from_slice(&port.component_handle.to_le_bytes());
    payload.extend_from_slice(&port.port_handle.to_le_bytes());
    payload.extend_from_slice(&param_id.to_le_bytes());
    payload.extend_from_slice(&((8 + value.len()) as u32).to_le_bytes());
    payload.extend_from_slice(value);
    let reply = send_sync(svc, MMAL_MSG_TYPE_PORT_PARAMETER_SET, &payload)?;
    let body = &reply[size_of::<MmMsgHeader>()..];
    if body.len() < 4 {
        return Err("short port_parameter_set reply");
    }
    let status = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    if status != 0 {
        MMAL.lock().last_status = status;
        kprintln!("mmal: param_set({param_id:#x}) failed status={status}");
        return Err("mmal port_parameter_set failed");
    }
    Ok(())
}

fn configure_display_region(svc: ServiceHandle, ren_in: &PortState) -> Result<(), &'static str> {
    let region = MmDisplayRegionValue {
        set: MMAL_DISPLAY_SET_FULLSCREEN | MMAL_DISPLAY_SET_MODE | MMAL_DISPLAY_SET_LAYER,
        display_num: 0,
        fullscreen: 1,
        transform: 0,
        dest_rect: MmRect::default(),
        src_rect: MmRect::default(),
        noaspect: 0,
        mode: MMAL_DISPLAY_MODE_LETTERBOX,
        pixel_x: 0,
        pixel_y: 0,
        layer: 128,
        copyprotect_required: 0,
        alpha: 255,
    };
    mmal_port_parameter_set(svc, ren_in, MMAL_PARAMETER_DISPLAYREGION, as_bytes(&region))
}

fn connect_and_enable_tunnel(svc: ServiceHandle, pipe: &mut Pipeline) -> Result<(), &'static str> {
    // Request VideoCore opaque zero-copy buffers between decoder and HVS renderer.
    pipe.dec_out.format.encoding = MMAL_ENCODING_OPAQUE;
    pipe.dec_out.format.encoding_variant = 0;
    mmal_port_info_set(svc, &mut pipe.dec_out)?;

    // Mirror decoder output format onto renderer input.
    pipe.ren_in.format.es_type = pipe.dec_out.format.es_type;
    pipe.ren_in.format.encoding = pipe.dec_out.format.encoding;
    pipe.ren_in.format.encoding_variant = pipe.dec_out.format.encoding_variant;
    pipe.ren_in.video = pipe.dec_out.video;
    mmal_port_info_set(svc, &mut pipe.ren_in)?;

    configure_display_region(svc, &pipe.ren_in)?;

    mmal_port_action_handle(
        svc,
        &pipe.dec_out,
        MMAL_PORT_ACTION_CONNECT,
        pipe.ren_handle,
        pipe.ren_in.port_handle,
    )?;
    pipe.tunnel_connected = true;

    mmal_port_action_port(svc, &mut pipe.dec_out, MMAL_PORT_ACTION_ENABLE)?;
    Ok(())
}

fn apply_format_change_if_pending(svc: ServiceHandle) -> Result<(), &'static str> {
    let pending = {
        let mut st = MMAL.lock();
        st.pipeline
            .as_mut()
            .and_then(|p| p.pending_fmt_change.take())
    };
    let Some(fc) = pending else {
        return Ok(());
    };

    // Extract pipeline temporarily to perform synchronous MMAL reconfiguration without holding lock.
    let mut pipe = {
        let mut st = MMAL.lock();
        let Some(p) = st.pipeline.take() else {
            return Ok(());
        };
        p
    };

    let res = (|| -> Result<(), &'static str> {
        if pipe.dec_out.enabled {
            let _ = mmal_port_action_port(svc, &mut pipe.dec_out, MMAL_PORT_ACTION_DISABLE);
        }
        if pipe.tunnel_connected {
            let _ = mmal_port_action_handle(
                svc,
                &pipe.dec_out,
                MMAL_PORT_ACTION_DISCONNECT,
                pipe.ren_handle,
                pipe.ren_in.port_handle,
            );
            pipe.tunnel_connected = false;
        }
        pipe.dec_out.format = fc.format;
        pipe.dec_out.video = fc.video;
        pipe.dec_out.extradata = fc.extradata;
        pipe.dec_out.port.buffer_num = fc.buffer_num_recommended.max(fc.buffer_num_min).max(3);
        pipe.dec_out.port.buffer_size = fc.buffer_size_recommended.max(fc.buffer_size_min);
        connect_and_enable_tunnel(svc, &mut pipe)?;
        kprintln!(
            "mmal: reconfigured tunnel {}x{} (crop {}x{})",
            pipe.dec_out.video.width,
            pipe.dec_out.video.height,
            pipe.dec_out.video.crop.width,
            pipe.dec_out.video.crop.height
        );
        Ok(())
    })();

    MMAL.lock().pipeline = Some(pipe);
    res
}

/// Initialize the MMAL VCHIQ service at boot and verify firmware version.
pub fn init() {
    if !vchiq::is_ready() {
        return;
    }
    let svc = match vchiq::open_service(
        vchiq::make_fourcc(b'm', b'm', b'a', b'l'),
        VC_MMAL_VER,
        VC_MMAL_MIN_VER,
    ) {
        Ok(s) => s,
        Err(e) => {
            kprintln!("mmal: open_service('mmal') failed: {e}");
            return;
        }
    };

    let ver_req = MmVersion::default();
    let reply = match send_sync(svc, MMAL_MSG_TYPE_GET_VERSION, as_bytes(&ver_req)) {
        Ok(r) => r,
        Err(e) => {
            kprintln!("mmal: GET_VERSION failed: {e}");
            return;
        }
    };
    let Some(ver) = read_struct::<MmVersion>(&reply[size_of::<MmMsgHeader>()..]) else {
        kprintln!("mmal: short GET_VERSION reply");
        return;
    };

    {
        let mut st = MMAL.lock();
        st.ready = true;
        st.svc = Some(svc);
        st.major = ver.major;
        st.minor = ver.minor;
    }
    MMAL_READY.store(true, Ordering::Release);
    kprintln!(
        "mmal: ready vchiq_port={}->{} version={}.{} (min={})",
        svc.local_port,
        svc.remote_port,
        ver.major,
        ver.minor,
        ver.minimum
    );
}

/// Returns `true` when the `VideoCore` IV MMAL service is online.
#[must_use]
pub fn is_ready() -> bool {
    MMAL_READY.load(Ordering::Acquire)
}

/// Open a hardware H.264 decode + HDMI overlay session (called on `open("/dev/video0")`).
#[expect(
    clippy::too_many_lines,
    reason = "Sequential MMAL component creation, port setup, tunnel connection, and rollback"
)]
pub fn open_session() -> Result<(), &'static str> {
    let svc = {
        let st = MMAL.lock();
        if !st.ready {
            return Err("mmal not ready");
        }
        if st.pipeline.is_some() {
            return Err("video0 already busy");
        }
        st.svc.ok_or("no mmal vchiq handle")?
    };

    drain_async(svc);

    // Note: VideoCore MMAL component names on the VCHIQ wire omit the userland `"vc."` prefix.
    let dec = match mmal_component_create(svc, 0, "ril.video_decode") {
        Ok(d) => d,
        Err(e) => {
            MMAL.lock().last_error = e;
            return Err(e);
        }
    };
    let ren = match mmal_component_create(svc, 1, "ril.video_render") {
        Ok(r) => r,
        Err(e) => {
            let _ = mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_DESTROY, dec.component_handle);
            MMAL.lock().last_error = e;
            return Err(e);
        }
    };

    let setup = (|| -> Result<Pipeline, &'static str> {
        let mut dec_ctrl =
            mmal_port_info_get(svc, dec.component_handle, MMAL_PORT_TYPE_CONTROL, 0)?;
        let mut dec_in = mmal_port_info_get(svc, dec.component_handle, MMAL_PORT_TYPE_INPUT, 0)?;
        let dec_out = mmal_port_info_get(svc, dec.component_handle, MMAL_PORT_TYPE_OUTPUT, 0)?;
        let mut ren_ctrl =
            mmal_port_info_get(svc, ren.component_handle, MMAL_PORT_TYPE_CONTROL, 0)?;
        let ren_in = mmal_port_info_get(svc, ren.component_handle, MMAL_PORT_TYPE_INPUT, 0)?;

        // Configure H.264 Annex-B input port.
        dec_in.format.es_type = MMAL_ES_TYPE_VIDEO;
        dec_in.format.encoding = MMAL_ENCODING_H264;
        dec_in.format.encoding_variant = 0; // Annex-B byte stream
        dec_in.format.flags = 0; // Let VideoCore parse NAL units across write() boundaries
        dec_in.port.buffer_num = dec_in.port.buffer_num_recommended.clamp(4, 16);
        dec_in.port.buffer_size = dec_in
            .port
            .buffer_size_recommended
            .max(dec_in.port.buffer_size_min)
            .clamp(65_536, 262_144);
        mmal_port_info_set(svc, &mut dec_in)?;

        // Enable control ports so VideoCore delivers EFCH / EOS / ERROR events.
        mmal_port_action_port(svc, &mut dec_ctrl, MMAL_PORT_ACTION_ENABLE)?;
        mmal_port_action_port(svc, &mut ren_ctrl, MMAL_PORT_ACTION_ENABLE)?;

        let max_in_flight = dec_in.port.buffer_num.max(2);
        let chunk_size = (dec_in.port.buffer_size as usize).clamp(4096, vchiq::BULK_TX_MAX_BYTES);

        let mut pipe = Pipeline {
            dec_handle: dec.component_handle,
            dec_ctrl,
            dec_in,
            dec_out,
            ren_handle: ren.component_handle,
            ren_ctrl,
            ren_in,
            tunnel_connected: false,
            in_flight: 0,
            max_in_flight,
            chunk_size,
            next_buf_ctx: 1,
            eos_seen: false,
            pending_fmt_change: None,
        };

        connect_and_enable_tunnel(svc, &mut pipe)?;
        mmal_port_action_port(svc, &mut pipe.dec_in, MMAL_PORT_ACTION_ENABLE)?;
        mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_ENABLE, pipe.dec_handle)?;
        mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_ENABLE, pipe.ren_handle)?;

        kprintln!(
            "mmal: session opened dec={:#x} ren={:#x} in_bufs={}x{}B",
            pipe.dec_handle,
            pipe.ren_handle,
            pipe.max_in_flight,
            pipe.chunk_size
        );
        Ok(pipe)
    })();

    match setup {
        Ok(pipe) => {
            let mut st = MMAL.lock();
            st.pipeline = Some(pipe);
            st.sessions_opened = st.sessions_opened.wrapping_add(1);
            st.bytes_fed = 0;
            st.buffers_sent = 0;
            st.buffers_returned = 0;
            st.format_changes = 0;
            st.eos_events = 0;
            st.errors = 0;
            st.width = 0;
            st.height = 0;
            st.last_error = "none";
            Ok(())
        }
        Err(e) => {
            let _ = mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_DESTROY, ren.component_handle);
            let _ = mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_DESTROY, dec.component_handle);
            MMAL.lock().last_error = e;
            Err(e)
        }
    }
}

/// Stream raw H.264 Annex-B bytes into the open hardware decoder pipeline.
pub fn write_h264(data: &[u8]) -> Result<usize, &'static str> {
    if data.is_empty() {
        return Ok(0);
    }
    let (svc, chunk_size, dec_handle, in_port_handle, alloc_size) = {
        let st = MMAL.lock();
        let svc = st.svc.ok_or("mmal not ready")?;
        let p = st.pipeline.as_ref().ok_or("video0 not open")?;
        (
            svc,
            p.chunk_size,
            p.dec_handle,
            p.dec_in.port_handle,
            p.dec_in.port.buffer_size,
        )
    };

    let mut written = 0usize;
    while written < data.len() {
        drain_async(svc);
        apply_format_change_if_pending(svc)?;

        // Wait until VideoCore has returned at least one input buffer header.
        let wait_start = now_ms();
        loop {
            drain_async(svc);
            apply_format_change_if_pending(svc)?;
            let can_send = {
                let st = MMAL.lock();
                st.pipeline
                    .as_ref()
                    .is_some_and(|p| p.in_flight < p.max_in_flight)
            };
            if can_send {
                break;
            }
            if now_ms().saturating_sub(wait_start) > 3000 {
                MMAL.lock().last_error = "input buffer backpressure timeout";
                return Err("mmal input buffer timeout");
            }
            poll_yield_step();
        }

        let end = (written + chunk_size).min(data.len());
        let chunk = &data[written..end];

        let buf_ctx = {
            let mut st = MMAL.lock();
            let p = st.pipeline.as_mut().ok_or("video0 closed")?;
            let c = p.next_buf_ctx;
            p.next_buf_ctx = p.next_buf_ctx.wrapping_add(1).max(1);
            p.in_flight += 1;
            st.buffers_sent = st.buffers_sent.wrapping_add(1);
            st.bytes_fed = st.bytes_fed.wrapping_add(chunk.len() as u64);
            c
        };

        let msg = MmBufferFromHost {
            drvbuf: MmDriverBuffer {
                magic: MMAL_MAGIC,
                component_handle: dec_handle,
                port_handle: in_port_handle,
                client_context: buf_ctx,
            },
            drvbuf_ref: MmDriverBuffer::default(),
            buffer_header: MmBufferHeader {
                next: 0,
                priv_ptr: 0,
                cmd: 0,
                data: buf_ctx,
                alloc_size,
                length: chunk.len() as u32,
                offset: 0,
                flags: 0,
                pts: MMAL_TIME_UNKNOWN,
                dts: MMAL_TIME_UNKNOWN,
                type_ptr: 0,
                user_data: 0,
            },
            type_specific: MmBufferTypeSpecificVideo::default(),
            is_zero_copy: 0,
            has_reference: 0,
            payload_in_message: 0,
            short_data: [0; MMAL_VC_SHORT_DATA],
        };

        let wire = build_msg(MMAL_MSG_TYPE_BUFFER_FROM_HOST, buf_ctx, as_bytes(&msg));
        if let Err(e) = vchiq::send_data(svc, &wire) {
            MMAL.lock().last_error = e;
            return Err(e);
        }
        if let Err(e) = vchiq::bulk_transmit(svc, chunk) {
            MMAL.lock().last_error = e;
            return Err(e);
        }

        written = end;
        drain_async(svc);
        let _ = apply_format_change_if_pending(svc);
        refresh_output_dimensions(svc, dec_handle);
    }

    Ok(written)
}

fn refresh_output_dimensions(svc: ServiceHandle, dec_handle: u32) {
    let need_dims = {
        let st = MMAL.lock();
        st.width == 0 && st.buffers_sent == 15
    };
    if need_dims && let Ok(out_info) = mmal_port_info_get(svc, dec_handle, MMAL_PORT_TYPE_OUTPUT, 0)
    {
        let w = out_info
            .video
            .crop
            .width
            .unsigned_abs()
            .max(out_info.video.width);
        let h = out_info
            .video
            .crop
            .height
            .unsigned_abs()
            .max(out_info.video.height);
        if w > 0 && h > 0 {
            let mut st = MMAL.lock();
            st.width = w;
            st.height = h;
            kprintln!(
                "mmal: decoded stream {}x{} (crop {}x{})",
                out_info.video.width,
                out_info.video.height,
                out_info.video.crop.width,
                out_info.video.crop.height
            );
        }
    }
}

/// Signal EOS, drain pending frames, and tear down the HDMI video overlay cleanly on `close()`.
pub fn close_session() {
    let (svc, mut pipe) = {
        let mut st = MMAL.lock();
        let Some(svc) = st.svc else {
            return;
        };
        let Some(pipe) = st.pipeline.take() else {
            return;
        };
        (svc, pipe)
    };

    // Send an EOS zero-length buffer with an 8-byte dummy bulk transfer (per mmal_vc_api.c).
    let eos_ctx = pipe.next_buf_ctx.wrapping_add(1).max(1);
    let eos_msg = MmBufferFromHost {
        drvbuf: MmDriverBuffer {
            magic: MMAL_MAGIC,
            component_handle: pipe.dec_handle,
            port_handle: pipe.dec_in.port_handle,
            client_context: eos_ctx,
        },
        drvbuf_ref: MmDriverBuffer::default(),
        buffer_header: MmBufferHeader {
            alloc_size: pipe.dec_in.port.buffer_size,
            length: 0,
            flags: MMAL_BUFFER_HEADER_FLAG_EOS,
            pts: MMAL_TIME_UNKNOWN,
            dts: MMAL_TIME_UNKNOWN,
            ..MmBufferHeader::default()
        },
        type_specific: MmBufferTypeSpecificVideo::default(),
        is_zero_copy: 0,
        has_reference: 0,
        payload_in_message: 0,
        short_data: [0; MMAL_VC_SHORT_DATA],
    };
    let wire = build_msg(
        MMAL_MSG_TYPE_BUFFER_FROM_HOST_ZEROLEN,
        eos_ctx,
        as_bytes(&eos_msg),
    );
    if vchiq::send_data(svc, &wire).is_ok() {
        let _ = vchiq::bulk_transmit(svc, &[0u8; 8]);
    }

    // Drain briefly so the final frames flush to HDMI before overlay teardown.
    let start = now_ms();
    while now_ms().saturating_sub(start) < 400 {
        drain_async(svc);
        if MMAL.lock().eos_events > 0 {
            break;
        }
        poll_yield_step();
    }

    let _ = mmal_port_action_port(svc, &mut pipe.dec_in, MMAL_PORT_ACTION_DISABLE);
    if pipe.dec_out.enabled {
        let _ = mmal_port_action_port(svc, &mut pipe.dec_out, MMAL_PORT_ACTION_DISABLE);
    }
    if pipe.tunnel_connected {
        let _ = mmal_port_action_handle(
            svc,
            &pipe.dec_out,
            MMAL_PORT_ACTION_DISCONNECT,
            pipe.ren_handle,
            pipe.ren_in.port_handle,
        );
    }
    let _ = mmal_port_action_port(svc, &mut pipe.dec_ctrl, MMAL_PORT_ACTION_DISABLE);
    let _ = mmal_port_action_port(svc, &mut pipe.ren_ctrl, MMAL_PORT_ACTION_DISABLE);
    let _ = mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_DISABLE, pipe.ren_handle);
    let _ = mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_DISABLE, pipe.dec_handle);
    let _ = mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_DESTROY, pipe.ren_handle);
    let _ = mmal_component_op(svc, MMAL_MSG_TYPE_COMPONENT_DESTROY, pipe.dec_handle);
    drain_async(svc);

    kprintln!("mmal: session closed (HDMI overlay torn down)");
}

/// Format `/proc/video` diagnostic telemetry.
#[must_use]
pub fn proc_status() -> String {
    let st = MMAL.lock();
    let active = st.pipeline.is_some();
    let in_flight = st.pipeline.as_ref().map_or(0, |p| p.in_flight);
    format!(
        "ready={}\nversion={}.{}\nactive={}\nsessions={}\nwidth={}\nheight={}\nbytes_fed={}\nbuffers_sent={}\nbuffers_returned={}\nin_flight={}\nformat_changes={}\neos_events={}\nerrors={}\nlast_status={}\nlast_sync_type={}\nlast_error={}\n",
        st.ready,
        st.major,
        st.minor,
        active,
        st.sessions_opened,
        st.width,
        st.height,
        st.bytes_fed,
        st.buffers_sent,
        st.buffers_returned,
        in_flight,
        st.format_changes,
        st.eos_events,
        st.errors,
        st.last_status,
        st.last_sync_type,
        st.last_error
    )
}
