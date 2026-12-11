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
    def test_wait_line_is_not_sent(self):
        ser = FakeSerial([b"OK\r\n"])
        self.assertEqual(hid.run_lines(ser, ["WAIT 0", "KEY a"]), 0)
        self.assertEqual(ser.written, [b"KEY a\n"])

    def test_sleep_line_is_not_sent(self):
        ser = FakeSerial([b"OK\r\n"])
        self.assertEqual(hid.run_lines(ser, ["SLEEP 0", "KEY a"]), 0)
        self.assertEqual(ser.written, [b"KEY a\n"])


class TimeoutTests(unittest.TestCase):
    def test_short_commands_use_the_base_timeout(self):
        self.assertEqual(hid.timeout_for("PING"), 1.0)
        self.assertEqual(hid.timeout_for("KEY a"), 1.0)

    def test_type_scales_with_text_length(self):
        # about 20 ms per character once USB works; 123 characters is about 2.5 s
        self.assertGreaterEqual(hid.timeout_for("TYPE " + "a" * 123), 3.5)

    def test_large_mouse_motion_scales_with_distance(self):
        self.assertGreaterEqual(hid.timeout_for("MOUSE 10000 0"), 2.0)
        self.assertGreaterEqual(hid.timeout_for("MOUSE 0 -32767"), 4.0)

    def test_malformed_mouse_line_falls_back_to_base(self):
        self.assertEqual(hid.timeout_for("MOUSE x"), 1.0)

    def test_exchange_applies_the_per_command_timeout(self):
        ser = FakeSerial([b"OK\r\n"])
        hid.exchange(ser, "TYPE " + "a" * 100)
        self.assertGreaterEqual(ser.timeout, 3.0)


class WaitUsbTests(unittest.TestCase):
    def test_returns_true_once_configured(self):
        ser = FakeSerial([b"STATUS usb=unconfigured\r\n", b"STATUS usb=suspended\r\n", b"STATUS usb=configured\r\n"])
        self.assertTrue(hid.wait_usb(ser, 5.0, interval=0))

    def test_gives_up_after_the_deadline(self):
        ser = FakeSerial([b"STATUS usb=unconfigured\r\n"] * 50)
        self.assertFalse(hid.wait_usb(ser, 0.05, interval=0.01))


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


class MainTests(unittest.TestCase):
    """hid.main() with the serial port replaced by a scripted fake."""

    def run_main(self, argv, replies, stdin=""):
        ser = FakeSerial(replies)
        ser.close = lambda: None
        out, err = io.StringIO(), io.StringIO()
        saved = (hid.open_port, sys.stdin)
        hid.open_port = lambda path, timeout: ser
        sys.stdin = io.StringIO(stdin)
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = hid.main(argv)
        finally:
            hid.open_port, sys.stdin = saved
        return rc, out.getvalue(), err.getvalue(), ser

    def test_runs_lines_and_returns_zero(self):
        rc, out, _, ser = self.run_main(["PING", "KEY a"], [b"PONG\r\n", b"PONG\r\n", b"OK\r\n"])
        self.assertEqual(rc, 0)
        self.assertIn(b"KEY a\n", ser.written)

    def test_err_reply_returns_one(self):
        rc, *_ = self.run_main(["MOUSE x 1"], [b"PONG\r\n", b"ERR bad number\r\n"])
        self.assertEqual(rc, 1)

    def test_no_pong_returns_one_with_a_message(self):
        rc, _, err, _ = self.run_main(["KEY a"], [])
        self.assertEqual(rc, 1)
        self.assertIn("did not answer PING", err)

    def test_wait_usb_timeout_returns_one(self):
        replies = [b"PONG\r\n"] + [b"STATUS usb=unconfigured\r\n"] * 100
        rc, _, err, _ = self.run_main(["--wait-usb", "0.05", "KEY a"], replies)
        self.assertEqual(rc, 1)
        self.assertIn("usb not configured", err)

    def test_stdin_lines_skip_blank_lines(self):
        rc, _, _, ser = self.run_main(["-"], [b"PONG\r\n", b"OK\r\n"], stdin="KEY a\n\n  \n")
        self.assertEqual(rc, 0)
        self.assertEqual(ser.written, [b"PING\n", b"KEY a\n"])  # no empty line sent


class OpenPortTests(unittest.TestCase):
    def test_opens_a_loopback_port_without_asserting_modem_lines(self):
        ser = hid.open_port("loop://", 0.1)
        try:
            self.assertTrue(ser.is_open)
            self.assertEqual(ser.baudrate, hid.BAUD)
        finally:
            ser.close()


if __name__ == "__main__":
    unittest.main()
