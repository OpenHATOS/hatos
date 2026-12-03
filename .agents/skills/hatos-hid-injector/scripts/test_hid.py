"""Unit tests for hid.py using a fake serial port (no hardware)."""
import contextlib
import io
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import hid  # noqa: E402


class FakeSerial:
    def __init__(self, replies):
        self.replies = list(replies)
        self.written = []

    def write(self, data):
        self.written.append(data)
        return len(data)

    def readline(self):
        return self.replies.pop(0) if self.replies else b""

    def reset_input_buffer(self):
        pass


class ExchangeTests(unittest.TestCase):
    def test_ok_reply(self):
        ser = FakeSerial([b"OK\r\n"])
        self.assertEqual(hid.exchange(ser, "KEY a"), "OK")
        self.assertEqual(ser.written, [b"KEY a\n"])

    def test_timeout_returns_none(self):
        self.assertIsNone(hid.exchange(FakeSerial([]), "PING"))

    def test_sync_retries_until_pong(self):
        ser = FakeSerial([b"", b"boot noise\r\n", b"PONG\r\n"])
        self.assertTrue(hid.sync(ser, attempts=5))

    def test_sync_gives_up(self):
        self.assertFalse(hid.sync(FakeSerial([]), attempts=3))


class RunLinesTests(unittest.TestCase):
    def run_lines(self, replies, lines):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = hid.run_lines(FakeSerial(replies), lines)
        return rc, out.getvalue()

    def test_all_ok_exits_zero(self):
        rc, out = self.run_lines([b"PONG\r\n", b"STATUS usb=unconfigured\r\n"], ["PING", "STATUS"])
        self.assertEqual(rc, 0)
        self.assertIn("PONG", out)

    def test_err_reply_exits_nonzero(self):
        rc, out = self.run_lines([b"ERR bad number\r\n"], ["MOUSE x 1"])
        self.assertEqual(rc, 1)
        self.assertIn("ERR bad number", out)

    def test_missing_reply_exits_nonzero_and_stops(self):
        rc, out = self.run_lines([], ["PING", "KEY a"])
        self.assertEqual(rc, 1)
        self.assertIn("no reply", out)


if __name__ == "__main__":
    unittest.main()
