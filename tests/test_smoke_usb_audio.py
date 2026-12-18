"""Tests for the USB audio waveform check in scripts/smoke-x86-rust-uefi.py (issue #390, T071)."""

import importlib.util
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import wave
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
sys.path.insert(0, str(SCRIPTS))
SPEC = importlib.util.spec_from_file_location("smoke_x86_rust_uefi", SCRIPTS / "smoke-x86-rust-uefi.py")
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SMOKE)


def tone(periods, high=3855, low=-3856):
    """The fixture's square wave: 32 frames high, 32 low, 16 cycles per 4096-byte period."""
    return (struct.pack("<hh", high, high) * 32 + struct.pack("<hh", low, low) * 32) * (16 * periods)


class UsbSoundTests(unittest.TestCase):
    def record(self, frames: bytes) -> Path:
        handle = tempfile.NamedTemporaryFile(suffix=".wav", delete=False)
        handle.close()
        with wave.open(handle.name, "wb") as audio:
            audio.setnchannels(2)
            audio.setsampwidth(2)
            audio.setframerate(48000)
            audio.writeframes(frames)
        self.addCleanup(Path(handle.name).unlink)
        return Path(handle.name)

    def test_exact_square_wave_at_qemu_gain_passes(self) -> None:
        # The padding of the final partial packet is silence and may follow the tone.
        recording = self.record(tone(8) + bytes(64))
        with patch.object(SMOKE, "finalize_qemu_wav", lambda path: None):
            SMOKE.verify_usb_sound(recording, 8)

    def test_leading_silence_is_allowed(self) -> None:
        recording = self.record(bytes(16) + tone(8))
        with patch.object(SMOKE, "finalize_qemu_wav", lambda path: None):
            SMOKE.verify_usb_sound(recording, 8)

    def test_a_lost_packet_breaks_the_tone(self) -> None:
        # Drop one 192-byte packet (48 frames) from the middle of the recording.
        body = tone(8)
        recording = self.record(body[:4096] + body[4096 + 192:])
        with patch.object(SMOKE, "finalize_qemu_wav", lambda path: None):
            with self.assertRaisesRegex(RuntimeError, "lacks the complete test tone"):
                SMOKE.verify_usb_sound(recording, 8)

    def test_amplitude_outside_the_tolerated_gain_fails(self) -> None:
        recording = self.record(tone(8, high=1000, low=-1000))
        with patch.object(SMOKE, "finalize_qemu_wav", lambda path: None):
            with self.assertRaisesRegex(RuntimeError, "outside the tolerated gain"):
                SMOKE.verify_usb_sound(recording, 8)

    def test_extra_audio_after_the_tone_fails(self) -> None:
        recording = self.record(tone(8) + struct.pack("<hh", 100, 100))
        with patch.object(SMOKE, "finalize_qemu_wav", lambda path: None):
            with self.assertRaisesRegex(RuntimeError, "extra non-silent samples"):
                SMOKE.verify_usb_sound(recording, 8)

    def test_silence_fails(self) -> None:
        recording = self.record(bytes(4096 * 8))
        with patch.object(SMOKE, "finalize_qemu_wav", lambda path: None):
            with self.assertRaisesRegex(RuntimeError, "silent"):
                SMOKE.verify_usb_sound(recording, 8)


if __name__ == "__main__":
    unittest.main()
