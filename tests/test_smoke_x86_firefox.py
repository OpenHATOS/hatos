"""Unit tests for scripts/smoke-x86-firefox.py (specs/001-firefox-on-hatos, T061).

The smoke boots a COSMIC VM with QEMU, which needs KVM, OVMF and a built image. These tests
cover the parts that decide the result without starting QEMU: the guest markers, the request
count of the local test page, the base archive listing (FR-028), the evaluation, the argument
checks and the HTTP test page itself, which is served on the loopback interface.
"""
import contextlib
import importlib.util
import io
from pathlib import Path
import struct
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request


REPO = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("smoke_x86_firefox", REPO / "scripts/smoke-x86-firefox.py")
smoke = importlib.util.module_from_spec(SPEC)
sys.modules["smoke_x86_firefox"] = smoke
SPEC.loader.exec_module(smoke)


def healthy_serial(alive=60, status=0):
    return "\n".join([
        "HATOS x86 kernel: UEFI entry",
        "FIREFOX SMOKE START",
        "FIREFOX SMOKE BASE PASS",
        "FIREFOX SMOKE IMPORT PASS",
        "FIREFOX SMOKE INSTALL PASS",
        "FIREFOX SMOKE FIREFOX START pid=4242 url=http://10.0.2.2:9/",
        f"FIREFOX SMOKE ALIVE after={alive}s pid=4242",
        "FIREFOX SMOKE STOP status=143",
        f"FIREFOX SMOKE END status={status}",
    ]) + "\n"


def newc_entry(name, data=b""):
    """One newc archive entry, padded as cpio pads it."""
    encoded = name.encode() + b"\x00"
    header = b"070701" + b"".join(
        f"{value:08x}".encode() for value in (
            0, 0o100644, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(encoded), 0,
        )
    )
    body = header + encoded
    body += b"\x00" * (-len(body) % 4)
    body += data
    body += b"\x00" * (-len(body) % 4)
    return body


def newc_archive(names):
    entries = b"".join(newc_entry(name) for name in names)
    return entries + newc_entry("TRAILER!!!")


class FakeVm:
    def __init__(self, exits_after=None):
        self.exits_after = exits_after
        self.polls = 0
        self.terminated = False
        self.killed = False

    def poll(self):
        self.polls += 1
        if self.exits_after is not None and self.polls > self.exits_after:
            return 0
        return None

    def terminate(self):
        self.terminated = True

    def kill(self):
        self.killed = True

    def wait(self, timeout=None):
        return 0


class MarkerTests(unittest.TestCase):
    def test_markers_are_the_smoke_lines_in_order(self):
        markers = smoke.markers(healthy_serial())
        self.assertEqual(markers[0], "FIREFOX SMOKE START")
        self.assertEqual(markers[-1], "FIREFOX SMOKE END status=0")
        self.assertNotIn("HATOS x86 kernel: UEFI entry", markers)

    def test_alive_seconds_come_from_the_alive_marker(self):
        self.assertEqual(smoke.alive_seconds(healthy_serial(alive=60)), 60)
        self.assertEqual(smoke.alive_seconds(healthy_serial(alive=5)), 5)

    def test_alive_seconds_is_none_when_firefox_died(self):
        text = "FIREFOX SMOKE DEAD after=60s status=1\nFIREFOX SMOKE END status=1\n"
        self.assertIsNone(smoke.alive_seconds(text))

    def test_end_status_is_read_from_the_last_end_marker(self):
        self.assertEqual(smoke.end_status(healthy_serial(status=0)), 0)
        self.assertEqual(smoke.end_status(healthy_serial(status=1)), 1)
        self.assertIsNone(smoke.end_status("FIREFOX SMOKE START\n"))

    def test_kernel_fault_lines_are_reported(self):
        text = "HATOS x86 kernel: exception vector=0000000000000006 rip=0\nFIREFOX SMOKE START\n"
        self.assertEqual(smoke.kernel_faults(text),
                         ["HATOS x86 kernel: exception vector=0000000000000006 rip=0"])
        self.assertEqual(smoke.kernel_faults(healthy_serial()), [])

    def test_firefox_start_pid_is_read(self):
        self.assertEqual(smoke.firefox_pid(healthy_serial()), "4242")
        self.assertIsNone(smoke.firefox_pid("FIREFOX SMOKE START\n"))


class RequestTests(unittest.TestCase):
    def test_page_and_subresource_pass(self):
        result = smoke.check_requests(["/", "/app.js"])
        self.assertTrue(result["page"])
        self.assertTrue(result["subresource"])
        self.assertEqual(result["counts"], {"/": 1, "/app.js": 1})

    def test_missing_subresource_fails(self):
        result = smoke.check_requests(["/"])
        self.assertTrue(result["page"])
        self.assertFalse(result["subresource"])

    def test_no_requests_fails_both(self):
        result = smoke.check_requests([])
        self.assertFalse(result["page"])
        self.assertFalse(result["subresource"])

    def test_extra_requests_are_counted_not_refused(self):
        result = smoke.check_requests(["/", "/favicon.ico", "/app.js", "/", "/app.js"])
        self.assertTrue(result["page"] and result["subresource"])
        self.assertEqual(result["counts"]["/favicon.ico"], 1)
        self.assertEqual(result["counts"]["/"], 2)

    def test_query_strings_do_not_change_the_path(self):
        result = smoke.check_requests(["/?cache=1", "/app.js?v=2"])
        self.assertTrue(result["page"] and result["subresource"])


class BaseArchiveTests(unittest.TestCase):
    def test_archive_names_are_listed_up_to_the_trailer(self):
        data = b"070701" + b"x" * 200 + newc_archive(["etc", "etc/hatos/app-api", "bin/rack"])
        self.assertEqual(smoke.cpio_names(data), ["etc", "etc/hatos/app-api", "bin/rack"])

    def test_archive_without_trailer_has_no_names(self):
        self.assertEqual(smoke.cpio_names(newc_entry("etc")), [])

    def test_firefox_files_are_found_by_path_component(self):
        names = ["bin/rack", "usr/lib/firefox-esr/libxul.so", "usr/bin/firefox-esr",
                 "usr/share/applications/firefox-esr.desktop", "usr/lib/libxul.so.1",
                 "usr/share/cosmic/app.ron"]
        self.assertEqual(smoke.firefox_files(names), [
            "usr/bin/firefox-esr",
            "usr/lib/firefox-esr/libxul.so",
            "usr/lib/libxul.so.1",
            "usr/share/applications/firefox-esr.desktop",
        ])

    def test_smoke_harness_files_are_not_firefox_files(self):
        names = ["usr/bin/hatos-firefox-smoke", "etc/hatos/units/firefox-smoke.service"]
        self.assertEqual(smoke.firefox_files(names), [])

    def test_a_name_that_only_contains_the_word_is_not_a_component_match(self):
        self.assertEqual(smoke.firefox_files(["usr/share/doc/notes-about-firefox.txt"]), [])


class EvaluationTests(unittest.TestCase):
    def results(self, serial=None, requests=("/", "/app.js"), base=(), alive=60):
        checks = smoke.evaluate(
            healthy_serial(alive=alive) if serial is None else serial,
            list(requests), list(base), expected_alive=alive,
        )
        return {check.name: check.passed for check in checks}, checks

    def test_a_healthy_run_passes_every_check(self):
        passed, checks = self.results()
        self.assertTrue(all(passed.values()), [c for c in checks if not c.passed])
        self.assertEqual(smoke.overall(checks), True)

    def test_a_kernel_fault_fails_the_run(self):
        serial = "HATOS x86 kernel: exception vector=6\n" + healthy_serial()
        passed, checks = self.results(serial=serial)
        self.assertFalse(passed["kernel"])
        self.assertFalse(smoke.overall(checks))

    def test_firefox_on_the_base_fails_fr028(self):
        passed, _ = self.results(base=["usr/bin/firefox-esr"])
        self.assertFalse(passed["base-image"])

    def test_missing_page_request_fails_the_page_check(self):
        passed, checks = self.results(requests=("/app.js",))
        self.assertFalse(passed["page-request"])
        self.assertTrue(passed["subresource-request"])
        self.assertFalse(smoke.overall(checks))

    def test_a_short_alive_time_fails(self):
        serial = healthy_serial(alive=10)
        passed, _ = self.results(serial=serial, alive=60)
        self.assertFalse(passed["alive"])

    def test_a_run_without_the_end_marker_fails(self):
        serial = healthy_serial().replace("FIREFOX SMOKE END status=0\n", "")
        passed, _ = self.results(serial=serial)
        self.assertFalse(passed["end"])

    def test_a_failed_guest_install_fails_the_install_check(self):
        serial = healthy_serial().replace("INSTALL PASS", "INSTALL FAIL status=1")
        passed, _ = self.results(serial=serial)
        self.assertFalse(passed["install"])

    def test_a_guest_base_failure_fails_the_guest_base_check(self):
        serial = "FIREFOX SMOKE BASE FAIL present=/usr/bin/firefox-esr\n" + healthy_serial()
        passed, _ = self.results(serial=serial)
        self.assertFalse(passed["base-guest"])


class WaitTests(unittest.TestCase):
    def test_wait_returns_ended_when_the_end_marker_appears(self):
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.log"
            serial.write_text(healthy_serial())
            self.assertEqual(smoke.wait_for_end(FakeVm(), serial, timeout=5, poll=0.01), "ended")

    def test_wait_stops_at_a_kernel_fault(self):
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.log"
            serial.write_text("HATOS x86 kernel: exception vector=14\n")
            self.assertEqual(smoke.wait_for_end(FakeVm(), serial, timeout=5, poll=0.01), "kernel-fault")

    def test_wait_reports_an_exited_vm(self):
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.log"
            self.assertEqual(smoke.wait_for_end(FakeVm(exits_after=2), serial, timeout=5, poll=0.01),
                             "exited")

    def test_wait_times_out(self):
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.log"
            started = time.monotonic()
            self.assertEqual(smoke.wait_for_end(FakeVm(), serial, timeout=0.05, poll=0.01), "timeout")
            self.assertLess(time.monotonic() - started, 5)


class PageServerTests(unittest.TestCase):
    def test_the_page_and_its_script_are_served_and_logged(self):
        with smoke.PageServer() as server:
            with urllib.request.urlopen(server.url, timeout=5) as page:
                self.assertEqual(page.status, 200)
                self.assertIn(b"/app.js", page.read())
            with urllib.request.urlopen(server.url + "app.js", timeout=5) as script:
                self.assertIn(b"textContent", script.read())
            with self.assertRaises(urllib.error.HTTPError) as missing:
                urllib.request.urlopen(server.url + "missing", timeout=5)
            self.assertEqual(missing.exception.code, 404)
            missing.exception.close()
            self.assertEqual(server.paths(), ["/", "/app.js", "/missing"])

    def test_the_guest_url_uses_the_user_network_gateway(self):
        with smoke.PageServer() as server:
            self.assertTrue(server.guest_url.startswith("http://10.0.2.2:"))
            self.assertTrue(server.guest_url.endswith("/"))
            self.assertEqual(server.guest_url.rsplit(":", 1)[1].rstrip("/"), str(server.port))


class ArgumentTests(unittest.TestCase):
    def parse(self, argv):
        with contextlib.redirect_stderr(io.StringIO()):
            return smoke.parse_args(argv)

    def test_defaults_are_a_sixty_second_alive_check(self):
        args = self.parse([])
        self.assertEqual(args.alive, 60)
        self.assertEqual(args.timeout, 600.0)

    def test_a_diagnostic_url_is_optional_and_recorded_as_one(self):
        self.assertIsNone(self.parse([]).url)
        self.assertEqual(self.parse(["--url", "about:blank"]).url, "about:blank")

    def test_alive_and_timeout_must_be_positive(self):
        with self.assertRaises(SystemExit):
            self.parse(["--alive", "0"])
        with self.assertRaises(SystemExit):
            self.parse(["--timeout", "-1"])

    def test_alive_must_leave_room_for_the_guest_steps(self):
        with self.assertRaises(SystemExit):
            self.parse(["--alive", "7200"])


class CommandTests(unittest.TestCase):
    def test_the_data_volume_is_built_with_room_for_the_package(self):
        command = smoke.build_volume_command(Path("/tmp/x/data.ext4"))
        self.assertIn("build-volume", command)
        self.assertEqual(command[command.index("--installed-volume") + 1], "data")
        self.assertEqual(command[command.index("--out") + 1], "/tmp/x/data.ext4")

    def test_the_inputs_are_written_to_fixed_guest_paths(self):
        with tempfile.TemporaryDirectory() as scratch:
            commands = smoke.debugfs_writes(
                Path("/repo/build/firefox/catalog/hatos-firefox.tar"),
                Path("/repo/build/firefox/catalog/trust.json"),
                "http://10.0.2.2:4000/", 60, Path(scratch),
            )
            self.assertIn("write /repo/build/firefox/catalog/hatos-firefox.tar /hatos-firefox.tar", commands)
            self.assertIn("write /repo/build/firefox/catalog/trust.json /trust.json", commands)
            url_line = next(line for line in commands if line.endswith(" /smoke-url.txt"))
            alive_line = next(line for line in commands if line.endswith(" /smoke-alive.txt"))
            url_file = Path(url_line.split()[1])
            self.assertEqual(url_file.read_text(), "http://10.0.2.2:4000/\n")
            self.assertEqual(Path(alive_line.split()[1]).read_text(), "60\n")

    def test_a_space_in_a_path_is_refused_because_debugfs_splits_on_it(self):
        with tempfile.TemporaryDirectory() as scratch, self.assertRaises(ValueError):
            smoke.debugfs_writes(Path("/repo x/hatos-firefox.tar"), Path("/repo/trust.json"),
                                 "http://10.0.2.2:1/", 60, Path(scratch))


if __name__ == "__main__":
    unittest.main()
