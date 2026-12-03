#!/usr/bin/env python3
"""Send commands to the ESP32-S3 HID injector and print the replies.

Usage: hid.py [--port PATH] [--timeout S] <line>...
       echo "KEY a" | hid.py -        (read lines from stdin)

Exit status is 0 when every reply is not ERR, and 1 on an ERR reply, a missing
reply, or when the injector does not answer PING.
"""
import argparse
import sys
import time

DEFAULT_PORT = "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0"
BAUD = 115200


def exchange(ser, line):
    """Send one line and return the reply text, or None on timeout."""
    ser.reset_input_buffer()
    ser.write(line.encode() + b"\n")
    reply = ser.readline()
    return reply.decode(errors="replace").strip() if reply else None


def sync(ser, attempts=8):
    """Wait out boot noise: True once the injector answers PING with PONG."""
    for _ in range(attempts):
        ser.reset_input_buffer()
        ser.write(b"PING\n")
        for _ in range(4):  # skip boot-text lines that arrive before the reply
            reply = ser.readline()
            if not reply:
                break
            if reply.strip() == b"PONG":
                return True
    return False


def run_lines(ser, lines):
    """Run each line in order; stop at the first missing reply."""
    status = 0
    for line in lines:
        reply = exchange(ser, line)
        if reply is None:
            print(f"{line}: no reply")
            return 1
        print(reply)
        if reply.startswith("ERR"):
            status = 1
    return status


def open_port(path, timeout):
    import serial  # pyserial

    ser = serial.Serial()
    ser.port, ser.baudrate, ser.timeout = path, BAUD, timeout
    ser.dtr = False  # avoid resetting the board through the CH340 auto-reset lines
    ser.rts = False
    ser.open()
    return ser


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--port", default=DEFAULT_PORT)
    ap.add_argument("--timeout", type=float, default=1.0, help="reply timeout in seconds")
    ap.add_argument("lines", nargs="+", help="command lines, or - to read stdin")
    args = ap.parse_args(argv)
    lines = []
    for item in args.lines:
        lines += [ln.rstrip("\n") for ln in sys.stdin] if item == "-" else [item]
    ser = open_port(args.port, args.timeout)
    try:
        time.sleep(0.2)
        if not sync(ser):
            print("injector did not answer PING", file=sys.stderr)
            return 1
        return run_lines(ser, lines)
    finally:
        ser.close()


if __name__ == "__main__":
    sys.exit(main())
