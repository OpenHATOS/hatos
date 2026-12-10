//! Read-only Linux DRM/KMS topology for the active `VirtIO` GPU scanout.
#![expect(
    unsafe_code,
    reason = "copies across validated userspace address ranges"
)]

use alloc::{
    alloc::Layout,
    collections::BTreeMap,
    rc::Rc,
};
use core::{
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
use kernel_core::abi::{errno, open_flags};

use super::{display, user::user_buffer};

pub(super) const CARD_RDEV: u64 = 226 << 8;
const CRTC: u32 = 1;
const ENCODER: u32 = 2;
const CONNECTOR: u32 = 3;

static MASTER_HELD: AtomicBool = AtomicBool::new(false);
const PLANE: u32 = 4;
const PLANE_TYPE: u32 = 5;
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
const CARD_OBJECT_LIMIT: usize = 8;
static NEXT_FB: AtomicU32 = AtomicU32::new(6);
static ACTIVE_FB: AtomicU32 = AtomicU32::new(0);
static FLIP_SEQUENCE: AtomicU32 = AtomicU32::new(0);
const FLIP_EVENT_BYTES: usize = 32;
const BUFFER_OFFSET: u64 = 4096;
/// Tallest dumb buffer. Allocators pad the height (1080 rows become 1088), so
/// this allows some rows above the display height, and at least 1024.
fn max_buffer_height() -> usize {
    (display::height() + 256).max(1024)
}

/// Widest dumb buffer. Allocators also pad the width (800 becomes 832).
fn max_buffer_width() -> usize {
    display::width() + 256
}
const PAGE_BYTES: usize = 4096;
static NEXT_BUFFER_INODE: AtomicU64 = AtomicU64::new(1);

pub(super) struct Buffer {
    pub(super) inode: u64,
    memory: NonNull<u8>,
    width: usize,
    height: usize,
    layout: Layout,
}

impl Buffer {
    fn new(width: usize, height: usize) -> Result<Rc<Self>, i64> {
        let size = (width * 4 * height).next_multiple_of(PAGE_BYTES);
        let layout = Layout::from_size_align(size, PAGE_BYTES).map_err(|_| -errno::EINVAL)?;
        let inode = NEXT_BUFFER_INODE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| -errno::ENOSPC)?;
        // SAFETY: The layout is nonempty and page aligned.
        // The display device reads the pixels by physical address.
        let memory = super::heap::dma_alloc(layout).ok_or(-errno::ENOMEM)?;
        Ok(Rc::new(Self {
            inode,
            memory,
            width,
            height,
            layout,
        }))
    }

    pub(super) fn size(&self) -> usize {
        self.layout.size()
    }

    /// Bytes from one row to the next.
    pub(super) fn pitch(&self) -> usize {
        self.width * 4
    }

    pub(super) fn as_ptr(&self) -> *const u8 {
        self.memory.as_ptr().cast_const()
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: The last owner releases the original allocation and layout.
        unsafe { super::heap::dma_free(self.memory, self.layout) };
    }
}

pub(super) struct Card {
    access: u32,
    master: bool,
    flip_event: Option<[u8; FLIP_EVENT_BYTES]>,
    universal_planes: bool,
    buffers: BTreeMap<u32, Rc<Buffer>>,
    next_handle: u32,
    framebuffers: BTreeMap<u32, Rc<Buffer>>,
}

impl Card {
    pub(super) fn new(access: u32) -> Self {
        Self {
            access,
            master: false,
            flip_event: None,
            universal_planes: false,
            buffers: BTreeMap::new(),
            next_handle: 1,
            framebuffers: BTreeMap::new(),
        }
    }

    fn set_client_cap(&mut self, address: u64) -> Result<(), i64> {
        let args = read::<16>(address)?;
        let value = u64_at(&args, 8);
        if u64_at(&args, 0) != 2 || value > 1 {
            return Err(-errno::EINVAL);
        }
        self.universal_planes = value == 1;
        Ok(())
    }

    fn plane_resources(&self, address: u64) -> Result<(), i64> {
        let mut args = read::<16>(address)?;
        if self.universal_planes && u32_at(&args, 8) != 0 {
            write(u64_at(&args, 0), &PLANE.to_le_bytes())?;
        }
        fields(&mut args[8..], &[u32::from(self.universal_planes), 0]);
        write(address, &args)
    }

    fn set_master(&mut self) -> Result<(), i64> {
        self.check_write()?;
        if !self.master {
            MASTER_HELD
                .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                .map_err(|_| -errno::EBUSY)?;
            self.master = true;
        }
        Ok(())
    }

    fn drop_master(&mut self) -> Result<(), i64> {
        if !self.master {
            return Err(-errno::EINVAL);
        }
        self.master = false;
        MASTER_HELD.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn check_write(&self) -> Result<(), i64> {
        if self.access == kernel_core::abi::open_flags::O_RDWR {
            Ok(())
        } else {
            Err(-errno::EACCES)
        }
    }

    pub(super) fn mapping(
        &self,
        offset: u64,
        length: usize,
        writable: bool,
    ) -> Result<Rc<Buffer>, i64> {
        if writable {
            self.check_write()?;
        }
        if !offset.is_multiple_of(BUFFER_OFFSET) {
            return Err(-errno::EINVAL);
        }
        let handle = u32::try_from(offset / BUFFER_OFFSET).map_err(|_| -errno::EINVAL)?;
        let buffer = self.export(handle)?;
        if length == 0 || length > buffer.size() {
            return Err(-errno::EINVAL);
        }
        Ok(buffer)
    }

    pub(super) fn export(&self, handle: u32) -> Result<Rc<Buffer>, i64> {
        self.buffers.get(&handle).cloned().ok_or(-errno::ENOENT)
    }

    pub(super) fn import(&mut self, buffer: Rc<Buffer>) -> Result<u32, i64> {
        self.check_write()?;
        if let Some((&handle, _)) = self
            .buffers
            .iter()
            .find(|(_, current)| Rc::ptr_eq(current, &buffer))
        {
            return Ok(handle);
        }
        let (handle, next) = self.allocate_handle()?;
        self.buffers.insert(handle, buffer);
        self.next_handle = next;
        Ok(handle)
    }

    fn allocate_handle(&self) -> Result<(u32, u32), i64> {
        if self.buffers.len() >= CARD_OBJECT_LIMIT {
            return Err(-errno::ENOSPC);
        }
        let handle = self.next_handle;
        Ok((handle, handle.checked_add(1).ok_or(-errno::ENOSPC)?))
    }

    fn create(&mut self, address: u64) -> Result<(), i64> {
        self.check_write()?;
        let mut args = read::<32>(address)?;
        let height = u32_at(&args, 0) as usize;
        let width = u32_at(&args, 4);
        if !(display::height()..=max_buffer_height()).contains(&height)
            || !(display::width()..=max_buffer_width()).contains(&(width as usize))
            || [8, 12].map(|offset| u32_at(&args, offset)) != [32, 0]
        {
            return Err(-errno::EINVAL);
        }
        let (handle, next) = self.allocate_handle()?;
        let buffer = Buffer::new(width as usize, height)?;
        fields(&mut args[16..24], &[handle, width * 4]);
        args[24..].copy_from_slice(&(buffer.layout.size() as u64).to_le_bytes());
        write(address, &args)?;
        self.buffers.insert(handle, buffer);
        self.next_handle = next;
        Ok(())
    }

    fn map(&self, address: u64) -> Result<(), i64> {
        let mut args = read::<16>(address)?;
        let handle = u32_at(&args, 0);
        if !self.buffers.contains_key(&handle) {
            return Err(-errno::ENOENT);
        }
        args[8..].copy_from_slice(&(u64::from(handle) * BUFFER_OFFSET).to_le_bytes());
        write(address, &args)
    }

    fn add_framebuffer(&mut self, address: u64) -> Result<(), i64> {
        let mut args = read::<28>(address)?;
        if u32_at(&args, 16) != 32 || !matches!(u32_at(&args, 20), 24 | 32) {
            return Err(-errno::EINVAL);
        }
        let [width, height, pitch, handle] = [4, 8, 12, 24].map(|offset| u32_at(&args, offset));
        self.register_framebuffer(address, &mut args, width, height, pitch, handle)
    }

    fn add_framebuffer2(&mut self, address: u64) -> Result<(), i64> {
        let mut args = read::<104>(address)?;
        if !matches!(u32_at(&args, 12), XRGB8888 | ARGB8888)
            || !matches!(u32_at(&args, 16), 0 | 2)
            || args[24..36]
                .iter()
                .chain(&args[40..68])
                .chain(&args[72..])
                .any(|&byte| byte != 0)
        {
            return Err(-errno::EINVAL);
        }
        let [width, height, pitch, handle] = [4, 8, 36, 20].map(|offset| u32_at(&args, offset));
        self.register_framebuffer(address, &mut args, width, height, pitch, handle)
    }

    fn register_framebuffer(
        &mut self,
        address: u64,
        args: &mut [u8],
        width: u32,
        height: u32,
        pitch: u32,
        handle: u32,
    ) -> Result<(), i64> {
        self.check_write()?;
        let buffer = self.export(handle)?;
        if !(display::width()..=buffer.width).contains(&(width as usize))
            || pitch as usize != buffer.pitch()
            || !(display::height()..=buffer.height).contains(&(height as usize))
        {
            return Err(-errno::EINVAL);
        }
        if self.framebuffers.len() >= CARD_OBJECT_LIMIT {
            return Err(-errno::ENOSPC);
        }
        let id = NEXT_FB
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| -errno::ENOSPC)?;
        fields(args, &[id]);
        write(address, args)?;
        self.framebuffers.insert(id, buffer);
        Ok(())
    }

    fn remove_framebuffer(&mut self, address: u64) -> Result<(), i64> {
        let id = u32_at(&read::<4>(address)?, 0);
        self.framebuffers.remove(&id).ok_or(-errno::ENOENT)?;
        clear_active_framebuffer(id);
        Ok(())
    }

    fn present(&self, address: u64) -> Result<(), i64> {
        if !self.master {
            return Err(-errno::EACCES);
        }
        let args = read::<104>(address)?;
        if [8, 12, 16, 32].map(|offset| u32_at(&args, offset)) == [0, CRTC, 0, 0] {
            display::disable_scanout().ok_or(-errno::EIO)?;
            ACTIVE_FB.store(0, Ordering::Relaxed);
            return Ok(());
        }
        let id = u32_at(&args, 16);
        let buffer = self.framebuffers.get(&id).ok_or(-errno::ENOENT)?;
        if [8, 12, 16, 20, 24, 32].map(|offset| u32_at(&args, offset)) != [1, CRTC, id, 0, 0, 1]
            || u32_at(&read::<4>(u64_at(&args, 0))?, 0) != CONNECTOR
            || args[36..68] != mode()[..32]
        {
            return Err(-errno::EINVAL);
        }
        display::display_buffer(buffer).ok_or(-errno::EIO)?;
        ACTIVE_FB.store(id, Ordering::Relaxed);
        Ok(())
    }

    fn page_flip(&mut self, address: u64) -> Result<(), i64> {
        let args = read::<24>(address)?;
        if !self.master {
            return Err(-errno::EACCES);
        }
        let flags = u32_at(&args, 8);
        if u32_at(&args, 0) != CRTC || flags > 1 || u32_at(&args, 12) != 0 {
            return Err(-errno::EINVAL);
        }
        if self.flip_event.is_some() {
            return Err(-errno::EBUSY);
        }
        if !display::scanout_enabled() {
            return Err(-errno::EINVAL);
        }
        let id = u32_at(&args, 4);
        let buffer = self.framebuffers.get(&id).ok_or(-errno::ENOENT)?;
        display::display_buffer(buffer).ok_or(-errno::EIO)?;
        ACTIVE_FB.store(id, Ordering::Relaxed);
        let sequence = FLIP_SEQUENCE
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if flags == 1 {
            let [seconds, nanos] =
                super::clock::gettime(kernel_core::abi::clock_id::CLOCK_MONOTONIC)
                    .unwrap_or_default();
            let mut event = [0; FLIP_EVENT_BYTES];
            fields(&mut event, &[2, u32::try_from(FLIP_EVENT_BYTES).unwrap()]);
            event[8..16].copy_from_slice(&args[16..24]);
            fields(
                &mut event[16..],
                &[
                    u32::try_from(seconds).unwrap_or(u32::MAX),
                    u32::try_from(nanos / 1000).unwrap_or(0),
                    sequence,
                    CRTC,
                ],
            );
            self.flip_event = Some(event);
        }
        Ok(())
    }

    pub(super) fn events_ready(&self) -> bool {
        self.flip_event.is_some()
    }

    pub(super) fn read_events(&mut self, output: &mut [u8]) -> Result<usize, i64> {
        let event = self.flip_event.as_ref().ok_or(-errno::EAGAIN)?;
        let destination = output.get_mut(..FLIP_EVENT_BYTES).ok_or(-errno::EINVAL)?;
        destination.copy_from_slice(event);
        self.flip_event = None;
        Ok(FLIP_EVENT_BYTES)
    }

    fn destroy(&mut self, address: u64) -> Result<(), i64> {
        self.check_write()?;
        let handle = u32_at(&read::<4>(address)?, 0);
        self.buffers.remove(&handle).ok_or(-errno::ENOENT)?;
        Ok(())
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        let _ = self.drop_master();
        for &id in self.framebuffers.keys() {
            clear_active_framebuffer(id);
        }
    }
}

fn clear_active_framebuffer(id: u32) {
    let _ = ACTIVE_FB.compare_exchange(id, 0, Ordering::Relaxed, Ordering::Relaxed);
}

fn read<const N: usize>(address: u64) -> Result<[u8; N], i64> {
    let source = user_buffer(address, N, false).ok_or(-errno::EFAULT)?;
    // SAFETY: The caller's full input range was validated above.
    Ok(unsafe { source.cast::<[u8; N]>().read_unaligned() })
}

fn write(address: u64, bytes: &[u8]) -> Result<(), i64> {
    let target = user_buffer(address, bytes.len(), true).ok_or(-errno::EFAULT)?;
    // SAFETY: The destination is validated userspace and bytes live in kernel memory.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len()) };
    Ok(())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..][..8].try_into().unwrap())
}

fn fields(bytes: &mut [u8], values: &[u32]) {
    for (field, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        field.copy_from_slice(&value.to_le_bytes());
    }
}

fn mode() -> [u8; 68] {
    let (width, height) = (display::width() as u32, display::height() as u32);
    // The display has one fixed mode. Blanking follows the 640x480 VGA timing,
    // which gives that mode its standard 800x525 total.
    let (total_width, total_height) = (width + 160, height + 45);
    let mut mode = [0; 68];
    fields(&mut mode, &[total_width * total_height * 60 / 1000]);
    let timings = [
        width,
        width + 16,
        width + 112,
        total_width,
        0,
        height,
        height + 10,
        height + 12,
        total_height,
        0,
    ];
    for (field, timing) in mode[4..24].as_chunks_mut::<2>().0.iter_mut().zip(timings) {
        field.copy_from_slice(&(timing as u16).to_le_bytes());
    }
    // Negative H/V sync, driver-provided preferred mode.
    fields(&mut mode[24..], &[60, 0xa, 0x48]);
    let mut name = [0u8; 32];
    let mut at = 0;
    for (value, separator) in [(width, Some(b'x')), (height, None)] {
        let mut digits = [0u8; 10];
        let mut count = 0;
        let mut rest = value;
        loop {
            digits[count] = b'0' + (rest % 10) as u8;
            count += 1;
            rest /= 10;
            if rest == 0 {
                break;
            }
        }
        for &digit in digits[..count].iter().rev() {
            name[at] = digit;
            at += 1;
        }
        if let Some(separator) = separator {
            name[at] = separator;
            at += 1;
        }
    }
    mode[36..68].copy_from_slice(&name);
    mode
}

fn resources(card: &Card, address: u64) -> Result<(), i64> {
    let mut args = read::<64>(address)?;
    for (index, id) in [CRTC, CONNECTOR, ENCODER].into_iter().enumerate() {
        if u32_at(&args, 36 + index * 4) != 0 {
            write(u64_at(&args, 8 + index * 8), &id.to_le_bytes())?;
        }
    }
    if u32_at(&args, 32) as usize >= card.framebuffers.len() && !card.framebuffers.is_empty() {
        let mut ids = [0; CARD_OBJECT_LIMIT * 4];
        for (entry, &id) in ids
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(card.framebuffers.keys())
        {
            *entry = id.to_le_bytes();
        }
        write(u64_at(&args, 0), &ids[..card.framebuffers.len() * 4])?;
    }
    let width = u32::try_from(display::width()).unwrap();
    let height = u32::try_from(display::height()).unwrap();
    fields(
        &mut args[32..],
        &[
            u32::try_from(card.framebuffers.len()).unwrap(),
            1,
            1,
            1,
            width,
            width,
            height,
            height,
        ],
    );
    write(address, &args)
}

fn connector(address: u64) -> Result<(), i64> {
    let mut args = read::<80>(address)?;
    if u32_at(&args, 48) != CONNECTOR {
        return Err(-errno::ENOENT);
    }
    let connected = display::connected().ok_or(-errno::EIO)?;
    if connected && u32_at(&args, 32) != 0 {
        write(u64_at(&args, 8), &mode())?;
    }
    if u32_at(&args, 40) != 0 {
        write(u64_at(&args, 0), &ENCODER.to_le_bytes())?;
    }
    // Virtual connector with unknown physical size and subpixel order.
    fields(
        &mut args[32..],
        &[
            u32::from(connected),
            0,
            1,
            ENCODER,
            CONNECTOR,
            15,
            1,
            if connected { 1 } else { 2 },
            0,
            0,
            1,
            0,
        ],
    );
    write(address, &args)
}

fn version(address: u64) -> Result<(), i64> {
    let mut args = read::<64>(address)?;
    fields(&mut args, &[1, 0, 0, 0]);
    for (offset, value) in [
        (16, &b"hatos"[..]),
        (32, &b""[..]),
        (48, &b"HATOS VirtIO GPU"[..]),
    ] {
        let length = u64_at(&args, offset).min(value.len() as u64);
        if length != 0 {
            write(
                u64_at(&args, offset + 8),
                &value[..usize::try_from(length).unwrap()],
            )?;
        }
        args[offset..][..8].copy_from_slice(&(value.len() as u64).to_le_bytes());
    }
    write(address, &args)
}

fn capability(address: u64) -> Result<(), i64> {
    let mut args = read::<16>(address)?;
    let value = match u64_at(&args, 0) {
        // Dumb buffer, preferred XRGB8888 depth, and a shadow copy on present.
        0x01 | 0x04 | 0x06 | 0x12 => 1_u64,
        0x03 => 24,
        // Recognized Linux DRM capabilities with no driver support yet.
        0x05 => 3,
        0x02 | 0x07..=0x09 | 0x10..=0x11 | 0x13..=0x15 => 0,
        _ => return Err(-errno::EINVAL),
    };
    args[8..].copy_from_slice(&value.to_le_bytes());
    write(address, &args)
}

fn plane(address: u64) -> Result<(), i64> {
    let mut args = read::<32>(address)?;
    if u32_at(&args, 0) != PLANE {
        return Err(-errno::ENOENT);
    }
    if u32_at(&args, 20) >= 2 {
        let mut formats = [0; 8];
        fields(&mut formats, &[XRGB8888, ARGB8888]);
        write(u64_at(&args, 24), &formats)?;
    }
    let framebuffer = ACTIVE_FB.load(Ordering::Relaxed);
    let crtc = if display::scanout_enabled() {
        CRTC
    } else {
        0
    };
    fields(&mut args[4..24], &[crtc, framebuffer, 1, 0, 2]);
    write(address, &args)
}

fn object_properties(address: u64) -> Result<(), i64> {
    let mut args = read::<32>(address)?;
    let id = u32_at(&args, 20);
    let count = match (id, u32_at(&args, 24)) {
        (PLANE, 0xeeee_eeee) => {
            if u32_at(&args, 16) != 0 {
                write(u64_at(&args, 0), &PLANE_TYPE.to_le_bytes())?;
                write(u64_at(&args, 8), &1_u64.to_le_bytes())?;
            }
            1
        }
        (CRTC, 0xcccc_cccc) | (CONNECTOR, 0xc0c0_c0c0) => 0,
        _ => return Err(-errno::ENOENT),
    };
    fields(&mut args[16..20], &[count]);
    write(address, &args)
}

fn property(address: u64) -> Result<(), i64> {
    let mut args = read::<64>(address)?;
    if u32_at(&args, 16) != PLANE_TYPE {
        return Err(-errno::ENOENT);
    }
    if u32_at(&args, 56) >= 3 {
        let mut values = [0; 24];
        values[8..16].copy_from_slice(&1_u64.to_le_bytes());
        values[16..24].copy_from_slice(&2_u64.to_le_bytes());
        write(u64_at(&args, 0), &values)?;
    }
    if u32_at(&args, 60) >= 3 {
        let mut enums = [0; 120];
        for (index, name) in [b"Overlay".as_slice(), b"Primary", b"Cursor"]
            .into_iter()
            .enumerate()
        {
            let offset = index * 40;
            enums[offset..offset + 8].copy_from_slice(&(index as u64).to_le_bytes());
            enums[offset + 8..][..name.len()].copy_from_slice(name);
        }
        write(u64_at(&args, 8), &enums)?;
    }
    // DRM_MODE_PROP_ENUM | DRM_MODE_PROP_IMMUTABLE.
    fields(&mut args[20..24], &[0xc]);
    args[24..56].fill(0);
    args[24..28].copy_from_slice(b"type");
    fields(&mut args[56..], &[3, 3]);
    write(address, &args)
}

pub(super) fn prime_ioctl(card_fd: u64, request: u32, address: u64) -> Result<(), i64> {
    let mut args = read::<12>(address)?;
    // Validate the copyout before installing an fd or a handle.
    user_buffer(address, args.len(), true).ok_or(-errno::EFAULT)?;
    let flags = u32_at(&args, 4);
    if request == 0xc00c_642d {
        if flags & !(open_flags::O_RDWR | open_flags::O_CLOEXEC) != 0 {
            return Err(-errno::EINVAL);
        }
        let buffer = super::fs::drm_card(card_fd, |card| card.export(u32_at(&args, 0)))?;
        let fd = super::fs::dma_buf_create(buffer, flags)?;
        fields(&mut args[8..], &[fd]);
    } else {
        if flags != 0 {
            return Err(-errno::EINVAL);
        }
        let buffer = super::fs::dma_buf(u64::from(u32_at(&args, 8)), true)?;
        let handle = super::fs::drm_card(card_fd, |card| card.import(buffer))?;
        fields(&mut args, &[handle]);
    }
    write(address, &args)
}

pub(super) fn dma_buf_sync(fd: u64, address: u64) -> Result<(), i64> {
    let flags = u64_at(&read::<8>(address)?, 0);
    if !matches!(flags, 1..=3 | 5..=7) {
        return Err(-errno::EINVAL);
    }
    super::fs::dma_buf(fd, flags & 2 != 0)?;
    // The single CPU accesses coherent RAM and scanout copies into private DMA storage.
    Ok(())
}

pub(super) fn ioctl(card: &mut Card, request: u32, address: u64) -> Result<(), i64> {
    match request {
        0xc040_6400 => version(address),
        0xc010_640c => capability(address),
        0x4010_640d => card.set_client_cap(address),
        0x641e => card.set_master(),
        0x641f => card.drop_master(),
        0xc040_64a0 => resources(card, address),
        0xc068_64a1 => {
            let mut args = read::<104>(address)?;
            if u32_at(&args, 12) != CRTC {
                return Err(-errno::ENOENT);
            }
            fields(
                &mut args[8..36],
                &[
                    0,
                    CRTC,
                    ACTIVE_FB.load(Ordering::Relaxed),
                    0,
                    0,
                    0,
                    u32::from(display::scanout_enabled()),
                ],
            );
            args[36..].copy_from_slice(&if display::scanout_enabled() {
                mode()
            } else {
                [0; 68]
            });
            write(address, &args)
        }
        0xc068_64a2 => card.present(address),
        0xc01c_64ae => card.add_framebuffer(address),
        0xc068_64b8 => card.add_framebuffer2(address),
        0xc004_64af => card.remove_framebuffer(address),
        0xc018_64b0 => card.page_flip(address),
        0xc014_64a6 => {
            let mut args = read::<20>(address)?;
            if u32_at(&args, 0) != ENCODER {
                return Err(-errno::ENOENT);
            }
            fields(&mut args, &[ENCODER, 5, CRTC, 1, 0]);
            write(address, &args)
        }
        0xc050_64a7 => connector(address),
        0xc020_64b2 => card.create(address),
        0xc010_64b3 => card.map(address),
        0xc004_64b4 => card.destroy(address),
        0xc010_64b5 => card.plane_resources(address),
        0xc020_64b6 => plane(address),
        0xc020_64b9 => object_properties(address),
        0xc040_64aa => property(address),
        _ => Err(-errno::ENOTTY),
    }
}
