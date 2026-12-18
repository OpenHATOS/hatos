//! One write-only stereo S16LE, 48 kHz endpoint for native and virtual guests.
//!
//! A USB Audio Class 1.0 playback device on the xHCI controller takes precedence
//! when one is attached, because the mini PC's front jack is USB (issue #390). Then
//! HD Audio, then VirtIO sound. Output selection is still to come (T074).
use super::virtio_sound;
#[cfg(feature = "x86-hardware")]
use super::{hda, usb_audio};

// Major 240 belongs to the installed boot environment and inactive slot.
pub(super) const MAJOR: u32 = 241;
pub(super) const RDEV: u64 = (MAJOR as u64) << 8;

pub(super) fn available() -> bool {
    #[cfg(feature = "x86-hardware")]
    if usb_audio::available() || hda::available() {
        return true;
    }
    virtio_sound::available()
}

pub(super) enum Playback {
    #[cfg(feature = "x86-hardware")]
    Usb(usb_audio::Playback),
    Virtio(virtio_sound::Playback),
    #[cfg(feature = "x86-hardware")]
    Hda(hda::Playback),
}

impl Playback {
    pub(super) fn open() -> Result<Self, i64> {
        #[cfg(feature = "x86-hardware")]
        if usb_audio::available() {
            return usb_audio::Playback::open().map(Self::Usb);
        }
        #[cfg(feature = "x86-hardware")]
        if !virtio_sound::available() {
            return hda::Playback::open().map(Self::Hda);
        }
        virtio_sound::Playback::open().map(Self::Virtio)
    }

    pub(super) fn write(&mut self, input: &[u8]) -> Result<usize, i64> {
        match self {
            #[cfg(feature = "x86-hardware")]
            Self::Usb(stream) => stream.write(input),
            Self::Virtio(stream) => stream.write(input),
            #[cfg(feature = "x86-hardware")]
            Self::Hda(stream) => stream.write(input),
        }
    }
}
