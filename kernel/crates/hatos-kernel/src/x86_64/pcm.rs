//! One write-only stereo S16LE, 48 kHz endpoint for native and virtual guests.
#[cfg(feature = "x86-hardware")]
use super::hda;
use super::virtio_sound;

// Major 240 belongs to the installed boot environment and inactive slot.
pub(super) const MAJOR: u32 = 241;
pub(super) const RDEV: u64 = (MAJOR as u64) << 8;

pub(super) fn available() -> bool {
    #[cfg(feature = "x86-hardware")]
    if hda::available() {
        return true;
    }
    virtio_sound::available()
}

pub(super) enum Playback {
    Virtio(virtio_sound::Playback),
    #[cfg(feature = "x86-hardware")]
    Hda(hda::Playback),
}

impl Playback {
    pub(super) fn open() -> Result<Self, i64> {
        #[cfg(feature = "x86-hardware")]
        if !virtio_sound::available() {
            return hda::Playback::open().map(Self::Hda);
        }
        virtio_sound::Playback::open().map(Self::Virtio)
    }

    pub(super) fn write(&mut self, input: &[u8]) -> Result<usize, i64> {
        match self {
            Self::Virtio(stream) => stream.write(input),
            #[cfg(feature = "x86-hardware")]
            Self::Hda(stream) => stream.write(input),
        }
    }
}
