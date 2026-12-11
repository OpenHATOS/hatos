#!/usr/bin/env python3
"""Send commands to the ESP32-S3 HID injector and print the replies.

Usage: hid.py [--port PATH] [--timeout S] <line>...
       echo "KEY a" | hid.py -        (read lines from stdin)

Exit status is 0 when every reply is not ERR, and 1 on an ERR reply, a missing
reply, when the injector does not answer PING, or when --wait-usb times out.

Opening the CH340 port resets the ESP32-S3 (the USB lines are re-asserted by the
driver), so every run reboots the injector and its USB device re-enumerates on the
target. Pass several lines in one run, and use --wait-usb to wait for the target to
configure the device again before sending input.
"""
import argparse
import sys
import time

DEFAULT_PORT = "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0"
BAUD = 115200


BASE_TIMEOUT = 1.0
PER_CHAR = 0.03  # TYPE: two reports per character, each waits for a host poll
PER_STEP = 0.03  # MOUSE: one report per 127 units of motion


def timeout_for(line):
    """Reply timeout for one command line: long TYPE and MOUSE lines take longer."""
    words = line.strip().split(None, 1)
    if not words:
        return BASE_TIMEOUT
    name = words[0].upper()
    rest = words[1] if len(words) > 1 else ""
    if name == "TYPE":
        return BASE_TIMEOUT + PER_CHAR * len(rest)
    if name == "MOUSE":
        try:
            dx, dy = (int(v) for v in rest.split())
        except ValueError:
            return BASE_TIMEOUT
        steps = -(-max(abs(dx), abs(dy)) // 127)
        return BASE_TIMEOUT + PER_STEP * steps
    return BASE_TIMEOUT


def exchange(ser, line):
    """Send one line and return the reply text, or None on timeout."""
    ser.timeout = timeout_for(line)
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


def wait_usb(ser, seconds, interval=0.5):
    """Poll STATUS until the target has configured the device, or time runs out."""
    deadline = time.monotonic() + seconds
    while True:
        reply = exchange(ser, "STATUS")
        if reply and "usb=configured" in reply:
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(interval)


def run_lines(ser, lines):
    """Run each line in order; stop at the first missing reply."""
    status = 0
    for line in lines:
        kind, _, rest = line.partition(" ")
        if kind.upper() in ("WAIT", "SLEEP"):
            time.sleep(float(rest.strip() or 0))
            continue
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

    ser = serial.serial_for_url(path, do_not_open=True)  # plain paths and loop:// URLs
    ser.baudrate, ser.timeout = BAUD, timeout
    ser.dtr = False  # best effort: the CH340 driver still resets the board on open
    ser.rts = False
    ser.open()
    return ser


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--port", default=DEFAULT_PORT)
    ap.add_argument("--timeout", type=float, default=1.0, help="reply timeout in seconds")
    ap.add_argument("--wait-usb", type=float, default=0.0, metavar="S",
                    help="wait up to S seconds for the target to configure the USB device")
    ap.add_argument("--delay", type=float, default=0.0, metavar="S",
                    help="sleep S seconds after the USB device is configured, before sending lines")
    ap.add_argument("lines", nargs="+", help="command lines, or - to read stdin")
    args = ap.parse_args(argv)
    lines = []
    for item in args.lines:
        lines += [ln.rstrip("\n") for ln in sys.stdin] if item == "-" else [item]
    lines = [ln for ln in lines if ln.strip()]  # the injector does not answer blank lines
    ser = open_port(args.port, args.timeout)
    try:
        time.sleep(0.2)
        if not sync(ser):
            print("injector did not answer PING", file=sys.stderr)
            return 1
        if args.wait_usb > 0 and not wait_usb(ser, args.wait_usb):
            print(f"usb not configured after {args.wait_usb:g} s", file=sys.stderr)
            return 1
        if args.delay > 0:
            time.sleep(args.delay)
        return run_lines(ser, lines)
    finally:
        ser.close()


if __name__ == "__main__":
    sys.exit(main())
