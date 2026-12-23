"""Unit tests for scripts/smoke-x86-firefox.py (specs/001-firefox-on-hatos, T061).

The smoke boots a COSMIC VM with QEMU, which needs KVM, OVMF and a built image. These tests
cover the parts that decide the result without starting QEMU: the guest markers, the request
count of the local test page, the base archive listing (FR-028), the evaluation, the argument
checks and the HTTP test page itself, which is served on the loopback interface.
"""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import shutil
import struct
import subprocess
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

    def test_the_firefox_smoke_page_is_at_the_gateway_and_the_lifecycle_default_is_unchanged(self):
        # The Firefox smoke's page server is on the host's port 8080, which the guest reaches at 10.0.2.2.
        with smoke.PageServer(port=0, guest_address=smoke.GUEST_HOST) as server:
            self.assertEqual(server.guest_url, "http://10.0.2.2:8080/")
        # The lifecycle smoke keeps the address it has always used.
        with smoke.PageServer() as server:
            self.assertEqual(server.guest_url, f"http://{smoke.GUEST_SERVICE}:{smoke.GUEST_HTTP_PORT}/")


class ArgumentTests(unittest.TestCase):
    def parse(self, argv):
        with contextlib.redirect_stderr(io.StringIO()):
            return smoke.parse_args(argv)

    def test_defaults_are_a_two_minute_alive_check(self):
        args = self.parse([])
        self.assertEqual(args.alive, 120)
        self.assertEqual(args.timeout, 3600.0)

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


# Scenarios (T062 crash, T063 tabs, T082 tls) and the isolated network.

KERNEL_RECORD = ('HATOS failure: time=123 pid={pid} tid={pid} command=firefox-esr signal={signal} {name} '
                 'cause="{cause}" address=0000000000000000 pc=00000001000013f4')


def crash_serial(*, content_record=True, browser_record=True, survived=True, content_gone=True,
                 second_browser="0", restart_alive=20, restart_pid=5000, content_pid=101,
                 content_unknown=False):
    """A serial log of a healthy crash run, with the variations the tests need."""
    lines = [
        "HATOS x86 kernel: UEFI entry",
        "FIREFOX SMOKE START",
        "FIREFOX SMOKE BASE PASS",
        "FIREFOX SMOKE IMPORT PASS",
        "FIREFOX SMOKE INSTALL PASS",
        "FIREFOX SMOKE FIREFOX START pid=4242 url=http://10.0.2.2:9/",
        "FIREFOX SMOKE ALIVE after=60s pid=4242",
    ]
    if content_unknown:
        lines.append("FIREFOX SMOKE CONTENT UNKNOWN browser=4242")
    else:
        lines.append(f"FIREFOX SMOKE CONTENT KILL pid={content_pid} signal=SEGV browser=4242")
        if content_gone:
            lines.append(f"FIREFOX SMOKE CONTENT GONE pid={content_pid}")
        else:
            lines.append(f"FIREFOX SMOKE CONTENT STILL pid={content_pid}")
        if survived:
            lines.append("FIREFOX SMOKE BROWSER SURVIVED pid=4242")
        else:
            lines.append("FIREFOX SMOKE BROWSER LOST pid=4242")
        lines.append("FIREFOX SMOKE SECOND APP after=content status=0")
    lines += [
        "FIREFOX SMOKE BROWSER KILL pid=4242 signal=KILL",
        "FIREFOX SMOKE BROWSER GONE pid=4242 status=137",
        f"FIREFOX SMOKE SECOND APP after=browser status={second_browser}",
        f"FIREFOX SMOKE RESTART pid={restart_pid} url=http://10.0.2.2:9/",
        f"FIREFOX SMOKE RESTART ALIVE after={restart_alive}s pid={restart_pid}",
        "FIREFOX SMOKE STOP status=143",
        "FIREFOX SMOKE END status=0",
    ]
    if content_record:
        lines.append(KERNEL_RECORD.format(pid=content_pid, signal=11, name="SIGSEGV", cause="bad address"))
    if browser_record:
        lines.append(KERNEL_RECORD.format(pid=4242, signal=9, name="SIGKILL", cause="killed"))
    return "\n".join(lines) + "\n"


CRASH_REQUESTS = ["/", "/app.js"]


def failed(checks):
    return {check.name for check in checks if not check.passed}


class FailureRecordTests(unittest.TestCase):
    def test_failure_records_are_read_with_their_fields(self):
        records = smoke.failure_records(crash_serial())
        self.assertEqual([record["pid"] for record in records], [101, 4242])
        self.assertEqual(records[0]["signal"], 11)
        self.assertEqual(records[0]["signal_name"], "SIGSEGV")
        self.assertEqual(records[0]["cause"], "bad address")
        self.assertEqual(records[0]["pc"], "00000001000013f4")

    def test_a_record_is_found_by_its_process_id(self):
        serial = crash_serial()
        self.assertEqual(smoke.failure_record_for(serial, 101)["signal_name"], "SIGSEGV")
        self.assertIsNone(smoke.failure_record_for(crash_serial(content_record=False), 101))

    def test_other_lines_are_not_failure_records(self):
        text = "HATOS failure record was printed by a helper\nHATOS fault map: pid=4 pc=0 region=none\n"
        self.assertEqual(smoke.failure_records(text), [])

    def test_last_match_returns_the_last_groups_or_none(self):
        self.assertIsNone(smoke.last_match(smoke.RESTART_RE, "FIREFOX SMOKE START\n"))
        text = "FIREFOX SMOKE RESTART pid=1\nFIREFOX SMOKE RESTART pid=2\n"
        self.assertEqual(smoke.last_match(smoke.RESTART_RE, text), ("2",))


class CrashEvaluationTests(unittest.TestCase):
    def evaluate(self, serial=None, requests=CRASH_REQUESTS):
        return smoke.evaluate_crash(crash_serial() if serial is None else serial, list(requests), [],
                                    expected_alive=60)

    def test_a_healthy_crash_run_passes_every_check(self):
        checks = self.evaluate()
        self.assertEqual(failed(checks), set(), [c for c in checks if not c.passed])
        self.assertTrue(smoke.overall(checks))

    def test_a_missing_failure_record_for_the_content_process_fails_only_that_check(self):
        checks = self.evaluate(serial=crash_serial(content_record=False))
        self.assertEqual(failed(checks), {"failure-record-content"})

    def test_a_missing_failure_record_for_the_browser_fails_only_that_check(self):
        checks = self.evaluate(serial=crash_serial(browser_record=False))
        self.assertEqual(failed(checks), {"failure-record-browser"})

    def test_a_browser_that_does_not_survive_the_content_failure_fails(self):
        self.assertIn("browser-survives-content", failed(self.evaluate(serial=crash_serial(survived=False))))

    def test_a_content_process_still_running_after_the_signal_fails(self):
        self.assertIn("content-gone", failed(self.evaluate(serial=crash_serial(content_gone=False))))

    def test_a_second_application_that_does_not_answer_after_the_browser_failure_fails(self):
        self.assertIn("second-app-after-browser",
                      failed(self.evaluate(serial=crash_serial(second_browser="1"))))

    def test_firefox_must_start_again_and_stay_alive_for_the_restart_time(self):
        self.assertIn("restart", failed(self.evaluate(serial=crash_serial(restart_alive=5))))
        self.assertIn("restart", failed(self.evaluate(serial=crash_serial(restart_pid=4242))))

    def test_a_run_without_the_crash_markers_fails_the_crash_checks(self):
        checks = self.evaluate(serial=healthy_serial())
        self.assertFalse(smoke.overall(checks))
        self.assertIn("content-kill", failed(checks))

    def test_an_unidentified_content_process_fails_the_content_checks_and_the_browser_part_still_counts(self):
        checks = self.evaluate(serial=crash_serial(content_unknown=True))
        self.assertEqual(failed(checks), {"content-kill", "content-gone", "browser-survives-content",
                                          "second-app-after-content", "failure-record-content"})
        kill = next(check for check in checks if check.name == "content-kill")
        self.assertIn("cannot read another process", kill.detail)

    def test_the_page_requests_must_still_appear(self):
        self.assertIn("page-request", failed(self.evaluate(requests=["/app.js"])))


def tab_reports():
    """The reports of a healthy tabs run, in the order the page sends them."""
    return [
        {"role": "main", "event": "load", "js": "pass", "wasm": "pass", "toolbar": True},
        {"role": "tab-one", "event": "load", "js": "pass", "wasm": "pass", "toolbar": True},
        {"role": "tab-fail", "event": "load", "js": "pass", "wasm": "pass", "toolbar": True},
        {"role": "window-two", "event": "load", "js": "pass", "wasm": "pass", "toolbar": False},
        {"role": "tab-fail", "event": "failing", "toolbar": True},
        {"role": "main", "event": "heartbeat", "toolbar": True},
        {"role": "tab-one", "event": "heartbeat", "toolbar": True},
        {"role": "window-two", "event": "heartbeat", "toolbar": False},
    ]


TAB_REQUESTS = ["/tabs", "/tabs.js", "/tab/one", "/tab/fail", "/window/two"]


class TabEvaluationTests(unittest.TestCase):
    def evaluate(self, reports=None, requests=TAB_REQUESTS, serial=None):
        return smoke.evaluate_tabs(healthy_serial() if serial is None else serial, list(requests),
                                   tab_reports() if reports is None else reports, [], expected_alive=60)

    def test_a_healthy_tabs_run_passes_every_check(self):
        checks = self.evaluate()
        self.assertEqual(failed(checks), set(), [c for c in checks if not c.passed])

    def test_a_window_that_is_a_tab_fails_the_window_check(self):
        reports = tab_reports()
        reports[3] = dict(reports[3], toolbar=True)
        self.assertEqual(failed(self.evaluate(reports=reports)), {"window-kind"})

    def test_a_document_without_javascript_or_webassembly_fails(self):
        reports = tab_reports()
        reports[1] = dict(reports[1], js="fail")
        self.assertEqual(failed(self.evaluate(reports=reports)), {"js-and-wasm"})
        reports = tab_reports()
        reports[0] = dict(reports[0], wasm="fail: CompileError")
        self.assertEqual(failed(self.evaluate(reports=reports)), {"js-and-wasm"})

    def test_a_tab_that_stops_sending_after_the_failure_fails_the_open_check(self):
        reports = [r for r in tab_reports() if not (r["role"] == "tab-one" and r["event"] == "heartbeat")]
        self.assertEqual(failed(self.evaluate(reports=reports)), {"others-open-after-failure"})

    def test_a_heartbeat_before_the_failure_does_not_count(self):
        reports = tab_reports()
        heartbeats = [r for r in reports if r["event"] == "heartbeat"]
        reports = [r for r in reports if r["event"] != "heartbeat"]
        reports = heartbeats + reports
        self.assertIn("others-open-after-failure", failed(self.evaluate(reports=reports)))

    def test_a_run_without_the_forced_failure_fails(self):
        reports = [r for r in tab_reports() if r["event"] != "failing"]
        self.assertIn("forced-failure", failed(self.evaluate(reports=reports)))

    def test_every_tab_and_the_window_must_be_requested(self):
        self.assertEqual(failed(self.evaluate(requests=["/tabs", "/tabs.js", "/tab/one", "/tab/fail"])),
                         {"tabs-requested"})


class ScenarioArgumentTests(unittest.TestCase):
    def parse(self, argv):
        with contextlib.redirect_stderr(io.StringIO()):
            return smoke.parse_args(argv)

    def test_the_scenario_defaults_to_the_page_and_each_scenario_is_accepted(self):
        self.assertEqual(self.parse([]).scenario, "page")
        for name in ("page", "tabs", "crash", "tls"):
            self.assertEqual(self.parse(["--scenario", name]).scenario, name)

    def test_an_unknown_scenario_is_refused(self):
        with self.assertRaises(SystemExit):
            self.parse(["--scenario", "gpu"])

    def test_the_url_diagnostic_is_for_the_page_scenario_only(self):
        with self.assertRaises(SystemExit):
            self.parse(["--scenario", "tabs", "--url", "about:blank"])

    def test_the_scenario_is_written_to_the_data_volume(self):
        with tempfile.TemporaryDirectory() as scratch:
            commands = smoke.debugfs_writes(Path("/r/c.tar"), Path("/r/t.json"), "http://10.0.2.2:1/tabs",
                                            60, Path(scratch), "tabs")
            line = next(line for line in commands if line.endswith(" /smoke-scenario.txt"))
            self.assertEqual(Path(line.split()[1]).read_text(), "tabs\n")

    def test_the_gecko_log_modules_are_written_only_for_a_measurement(self):
        with tempfile.TemporaryDirectory() as scratch:
            commands = smoke.debugfs_writes(Path("/r/c.tar"), Path("/r/t.json"), "http://10.0.2.2:1/",
                                            60, Path(scratch))
            self.assertFalse(any(line.endswith(" /smoke-moz-log.txt") for line in commands))
            commands = smoke.debugfs_writes(Path("/r/c.tar"), Path("/r/t.json"), "http://10.0.2.2:1/",
                                            60, Path(scratch), "page", "cache2:5,nsHttp:5")
            line = next(line for line in commands if line.endswith(" /smoke-moz-log.txt"))
            self.assertEqual(Path(line.split()[1]).read_text(), "cache2:5,nsHttp:5\n")

    def test_the_gecko_log_modules_must_be_module_and_level_pairs(self):
        self.assertEqual(self.parse(["--moz-log", "cache2:5,nsHttp:5"]).moz_log, "cache2:5,nsHttp:5")
        for bad in ("cache2", "cache2:5;rm", "cache2:55", ""):
            with self.assertRaises(SystemExit):
                self.parse(["--moz-log", bad])

    def test_a_reused_volume_removes_each_input_before_writing_it(self):
        with tempfile.TemporaryDirectory() as scratch:
            commands = smoke.reused_volume_writes("http://10.0.2.2:1/", 60, Path(scratch), "page",
                                                  "cache2:5")
            for name in smoke.SMOKE_INPUTS:
                rm_at = commands.index(f"rm /{name}")  # every input is removed, written or not
                writes = [i for i, line in enumerate(commands)
                          if line.startswith("write ") and line.endswith(f" /{name}")]
                for write_at in writes:
                    self.assertLess(rm_at, write_at, name)
            self.assertIn("/smoke-skip-install.txt", " ".join(commands))
            self.assertEqual(Path(next(line.split()[1] for line in commands
                                       if line.startswith("write ") and line.endswith(" /smoke-moz-log.txt"))
                                  ).read_text(), "cache2:5\n")

    def test_a_reused_volume_without_a_gecko_log_writes_no_log_modules(self):
        with tempfile.TemporaryDirectory() as scratch:
            commands = smoke.reused_volume_writes("http://10.0.2.2:1/", 60, Path(scratch))
            self.assertFalse(any(line.endswith(" /smoke-moz-log.txt") and line.startswith("write")
                                 for line in commands))

    def test_reuse_volume_must_name_an_existing_data_volume(self):
        with self.assertRaises(SystemExit):
            self.parse(["--reuse-volume", "/nonexistent/data.ext4"])

    def test_the_default_scenario_is_written_as_page(self):
        with tempfile.TemporaryDirectory() as scratch:
            commands = smoke.debugfs_writes(Path("/r/c.tar"), Path("/r/t.json"), "http://10.0.2.2:1/",
                                            60, Path(scratch))
            line = next(line for line in commands if line.endswith(" /smoke-scenario.txt"))
            self.assertEqual(Path(line.split()[1]).read_text(), "page\n")

    def test_run_names_say_which_scenario_ran_and_the_page_keeps_its_name(self):
        self.assertIn("-cosmic-crash-smoke-", smoke.run_name(0, "crash"))
        self.assertIn("-cosmic-tabs-smoke-", smoke.run_name(0, "tabs"))
        self.assertIn("-cosmic-smoke-", smoke.run_name(0))
        self.assertEqual(set(smoke.SUCCESS), set(smoke.SCENARIOS))


class ReportServerTests(unittest.TestCase):
    def test_the_tabs_pages_and_script_are_served(self):
        with smoke.PageServer() as server:
            with urllib.request.urlopen(server.url + "tabs", timeout=5) as page:
                self.assertIn(b"/tabs.js", page.read())
            with urllib.request.urlopen(server.url + "tab/one", timeout=5) as tab:
                self.assertEqual(tab.status, 200)
            with urllib.request.urlopen(server.url + "tabs.js", timeout=5) as script:
                self.assertIn(b"WebAssembly", script.read())

    def test_a_report_is_kept_with_its_body_and_logged(self):
        with smoke.PageServer() as server:
            request = urllib.request.Request(
                server.url + "report", data=b'{"role": "main", "event": "load", "js": "pass"}',
                headers={"Content-Type": "application/json"}, method="POST")
            with urllib.request.urlopen(request, timeout=5) as response:
                self.assertEqual(response.status, 204)
            self.assertEqual(server.reports(), [{"role": "main", "event": "load", "js": "pass"}])
            self.assertEqual(server.entries()[-1]["report"]["role"], "main")
            self.assertEqual(server.paths()[-1], "/report")

    def test_a_malformed_report_is_kept_as_text_and_a_post_elsewhere_is_refused(self):
        with smoke.PageServer() as server:
            request = urllib.request.Request(server.url + "report", data=b"not json", method="POST")
            with urllib.request.urlopen(request, timeout=5):
                pass
            self.assertIn("unparsed", server.reports()[0])
            other = urllib.request.Request(server.url + "elsewhere", data=b"{}", method="POST")
            with self.assertRaises(urllib.error.HTTPError) as refused:
                urllib.request.urlopen(other, timeout=5)
            self.assertEqual(refused.exception.code, 404)
            refused.exception.close()


def wasm_sections(data: bytes) -> list[tuple[int, bytes]]:
    """The sections of a WebAssembly binary: (id, contents). The sizes here are one byte of LEB128."""
    assert data[:8] == b"\x00asm\x01\x00\x00\x00", data[:8]
    position, sections = 8, []
    while position < len(data):
        section_id, size = data[position], data[position + 1]
        assert size < 0x80, "this reader takes one-byte section sizes"
        sections.append((section_id, data[position + 2:position + 2 + size]))
        position += 2 + size
    assert position == len(data), "the sections do not fill the module"
    return sections


def page_modules() -> dict[str, bytes]:
    """The WebAssembly bytes that config/firefox/smoke/tabs.js declares, by name."""
    import re as regex
    text = smoke.TABS_SCRIPT.decode()
    modules = {}
    for name, body in regex.findall(r"var (ADD|BOOM) = new Uint8Array\(\[(.*?)\]\);", text, regex.S):
        modules[name] = bytes(int(value) for value in body.replace("\n", " ").split(",") if value.strip())
    return modules


class TabsPageTests(unittest.TestCase):
    def test_the_page_declares_two_valid_webassembly_modules(self):
        modules = page_modules()
        self.assertEqual(set(modules), {"ADD", "BOOM"})
        for name, data in modules.items():
            sections = wasm_sections(data)
            self.assertEqual([section_id for section_id, _ in sections], [1, 3, 7, 10], name)
        self.assertIn(b"add", wasm_sections(modules["ADD"])[2][1])
        self.assertIn(b"boom", wasm_sections(modules["BOOM"])[2][1])

    @unittest.skipUnless(shutil.which("node"), "node runs the page's WebAssembly check")
    def test_node_runs_the_add_module_and_traps_in_the_boom_module(self):
        modules = page_modules()
        program = (
            "const add = new Uint8Array(" + json.dumps(list(modules["ADD"])) + ");"
            "const boom = new Uint8Array(" + json.dumps(list(modules['BOOM'])) + ");"
            "WebAssembly.instantiate(add).then(r => {"
            "  console.log('add=' + r.instance.exports.add(2, 3));"
            "  return WebAssembly.instantiate(boom);"
            "}).then(r => { try { r.instance.exports.boom(); console.log('boom=none'); }"
            "  catch (e) { console.log('boom=' + e.constructor.name); } });"
        )
        result = subprocess.run(["node", "-e", program], capture_output=True, text=True, check=True, timeout=180)
        self.assertEqual(result.stdout.split(), ["add=5", "boom=RuntimeError"])

    @unittest.skipUnless(shutil.which("node"), "node checks the page's script syntax")
    def test_the_tabs_script_is_valid_javascript(self):
        result = subprocess.run(["node", "--check", str(smoke.TABS_SCRIPT_FILE)], capture_output=True,
                                text=True, check=False, timeout=180)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_the_guest_probe_is_valid_posix_shell(self):
        probe = REPO / "config/firefox/smoke/hatos-firefox-smoke.sh"
        result = subprocess.run(["sh", "-n", str(probe)], capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)


class IsolatedNetworkTests(unittest.TestCase):
    """The guest's NIC (T082): the test servers are at the gateway 10.0.2.2, with no guestfwd."""

    @staticmethod
    def netdev(network=False, restrict=False, capture=None):
        spec = importlib.util.spec_from_file_location("hatos_x86_rust_desktop",
                                                      REPO / "scripts/hatos-x86-rust-desktop.py")
        module = importlib.util.module_from_spec(spec)
        sys.path.insert(0, str(REPO / "scripts"))
        try:
            spec.loader.exec_module(module)
        finally:
            sys.path.remove(str(REPO / "scripts"))
        return module.netdev_arguments(network, capture=capture, restrict=restrict)

    def test_no_network_attaches_no_nic(self):
        self.assertEqual(self.netdev(), ["-nic", "none"])

    def test_plain_user_networking_is_unchanged_for_other_callers(self):
        self.assertEqual(self.netdev(network=True)[:2], ["-netdev", "user,id=net0"])

    def test_restrict_is_the_only_isolation_option_and_no_guestfwd_is_added(self):
        netdev = self.netdev(network=True, restrict=True)[1]
        self.assertEqual(netdev, "user,id=net0,restrict=on")
        self.assertNotIn("guestfwd", netdev)

    def test_the_capture_option_writes_a_filter_dump_of_net0(self):
        args = self.netdev(network=True, capture="/r/guest-net.pcap")
        self.assertIn("filter-dump,id=capture0,netdev=net0,file=/r/guest-net.pcap", args)

    def test_the_smoke_uses_the_gateway_and_the_test_server_ports(self):
        # The guest connects to GUEST_HOST:<port>, and each test server listens on that port of the host.
        self.assertEqual(smoke.GUEST_HOST, "10.0.2.2")
        self.assertEqual(smoke.GUEST_HTTP_PORT, 8080)
        self.assertEqual(smoke.GUEST_TLS_PORT, 8443)
        self.assertEqual(smoke.GUEST_TLS_BAD_PORT, 8444)
        self.assertEqual(smoke.GUEST_DNS_PORT, 53)
        self.assertNotEqual(smoke.GUEST_TLS_PORT, smoke.GUEST_TLS_BAD_PORT)


    def test_the_probe_resolves_both_test_names_over_dns_without_hosts_entries_or_guestfwd(self):
        probe = (REPO / "config/firefox/smoke/hatos-firefox-smoke.sh").read_text()
        self.assertIn('echo "nameserver 10.0.2.2" > /etc/resolv.conf', probe)
        self.assertIn("via=package-libc-dns", probe)
        self.assertNotIn("hatos-smoke.test\" >> /etc/hosts", probe)
        self.assertNotIn("hatos-untrusted.test\" >> /etc/hosts", probe)
        self.assertNotIn("10.0.2.100", probe)
        self.assertNotIn("10.0.2.101", probe)

    def test_the_probe_never_adds_a_default_route(self):
        # The base's kernel installs the DHCP default route and exposes it in /proc/net/route (#554);
        # the probe verifies it via `busybox route -n` and /proc/net/route without adding one.
        probe = (REPO / "config/firefox/smoke/hatos-firefox-smoke.sh").read_text()
        self.assertNotIn("ip route add default", probe)
        self.assertIn("/proc/net/route", probe)
        self.assertIn("FIREFOX SMOKE NET route=default via=10.0.2.2 status=", probe)

    def test_the_probe_measures_the_outside_with_a_documentation_address(self):
        probe = (REPO / "config/firefox/smoke/hatos-firefox-smoke.sh").read_text()
        self.assertIn('"http://192.0.2.1/"', probe)
        self.assertIn("FIREFOX SMOKE NET outside=", probe)


class IsolationCommandTests(unittest.TestCase):
    def test_the_harness_runs_again_in_a_new_user_and_network_namespace(self):
        command = smoke.isolation_command(["--scenario", "tls"])
        self.assertEqual(command[:4], ["unshare", "-r", "-n", "sh"])
        self.assertIn("ip link set lo up", command[5])
        self.assertEqual(command[6:8], [sys.executable, str(smoke.Path(smoke.__file__).resolve())])
        self.assertEqual(command[8:], ["--scenario", "tls"])


class TlsAndFontCheckTests(unittest.TestCase):
    def test_a_trusted_handshake_and_a_refused_one_pass(self):
        good = [{"event": "handshake-ok"}, {"event": "request", "path": "/"}]
        bad = [{"event": "handshake-failed", "detail": "unknown CA"}]
        self.assertTrue(all(check.passed for check in smoke.tls_checks(good, bad)))

    def test_a_completed_handshake_with_the_untrusted_server_fails_the_refusal(self):
        checks = {c.name: c.passed for c in smoke.tls_checks(
            [{"event": "handshake-ok"}, {"event": "request", "path": "/"}],
            [{"event": "handshake-ok"}, {"event": "request", "path": "/"}],
        )}
        self.assertTrue(checks["tls-trusted"])
        self.assertFalse(checks["tls-untrusted-refused"])

    def test_no_request_to_the_trusted_server_fails_the_trust_check(self):
        checks = {c.name: c.passed for c in smoke.tls_checks(
            [{"event": "handshake-ok"}], [{"event": "handshake-failed", "detail": "x"}])}
        self.assertFalse(checks["tls-trusted"])
        self.assertTrue(checks["tls-untrusted-refused"])

    def test_a_handshake_that_timed_out_is_not_a_refusal(self):
        # The 2026-12-19 TLS run: both server handshakes timed out and the refusal check passed on them.
        checks = {c.name: c.passed for c in smoke.tls_checks(
            [{"event": "handshake-ok"}, {"event": "request", "path": "/"}],
            [{"event": "handshake-failed", "detail": "_ssl.c:1129: The handshake operation timed out"}],
        )}
        self.assertFalse(checks["tls-untrusted-refused"])

    def test_the_untrusted_server_must_show_a_refusal_not_just_silence(self):
        checks = {c.name: c.passed for c in smoke.tls_checks(
            [{"event": "handshake-ok"}, {"event": "request", "path": "/"}], [])}
        self.assertFalse(checks["tls-untrusted-refused"])

    def test_the_name_must_be_resolved_and_fetched_through_the_package_libc(self):
        serial = ("FIREFOX SMOKE NAME host=hatos-smoke.test status=0 via=package-libc-dns out=\n")
        self.assertTrue(smoke.name_check(serial).passed)
        self.assertFalse(smoke.name_check(serial.replace("status=0", "status=1")).passed)
        self.assertFalse(smoke.name_check(serial.replace("via=package-libc-dns", "via=package-libc-hosts")).passed)
        self.assertFalse(smoke.name_check(serial.replace("via=package-libc-dns", "via=base")).passed)
        self.assertFalse(smoke.name_check("nothing measured\n").passed)


class DnsServerTests(unittest.TestCase):
    @staticmethod
    def _query(name: str, qtype: int = 1, txid: int = 0x1234) -> bytes:
        import struct
        header = struct.pack("!HHHHHH", txid, 0x0100, 1, 0, 0, 0)
        qname = b"".join(bytes([len(p)]) + p.encode("ascii") for p in name.split(".")) + b"\x00"
        return header + qname + struct.pack("!HH", qtype, 1)

    def test_answers_a_nodata_aaaa_and_nxdomain_over_udp(self):
        import socket
        import struct
        with smoke.DnsServer() as dns:
            sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            sock.settimeout(2.0)
            try:
                # A query for trusted name (case-insensitive) -> 10.0.2.2, RCODE=0, ANCOUNT=1.
                sock.sendto(self._query("HATOS-SMOKE.TEST", 1, 0x1111), ("127.0.0.1", dns.port))
                reply, _ = sock.recvfrom(512)
                txid, flags, qd, an, _ns, _ar = struct.unpack("!HHHHHH", reply[:12])
                self.assertEqual((txid, flags & 0xF, qd, an), (0x1111, 0, 1, 1))
                self.assertEqual(socket.inet_ntoa(reply[-4:]), "10.0.2.2")

                # A query for untrusted name -> 10.0.2.2.
                sock.sendto(self._query("hatos-untrusted.test", 1, 0x2222), ("127.0.0.1", dns.port))
                reply, _ = sock.recvfrom(512)
                self.assertEqual(socket.inet_ntoa(reply[-4:]), "10.0.2.2")

                # AAAA query for known name -> NOERROR with 0 answers (NODATA for musl getaddrinfo).
                sock.sendto(self._query("hatos-smoke.test", 28, 0x3333), ("127.0.0.1", dns.port))
                reply, _ = sock.recvfrom(512)
                txid, flags, qd, an, _ns, _ar = struct.unpack("!HHHHHH", reply[:12])
                self.assertEqual((txid, flags & 0xF, qd, an), (0x3333, 0, 1, 0))

                # Unknown name -> NXDOMAIN (RCODE=3).
                sock.sendto(self._query("outside.example", 1, 0x4444), ("127.0.0.1", dns.port))
                reply, _ = sock.recvfrom(512)
                txid, flags, qd, an, _ns, _ar = struct.unpack("!HHHHHH", reply[:12])
                self.assertEqual((txid, flags & 0xF, qd, an), (0x4444, 3, 1, 0))
            finally:
                sock.close()
            self.assertEqual(len(dns.queries()), 4)
            self.assertEqual(dns.queries()[0]["answer"], "10.0.2.2")
            self.assertEqual(dns.queries()[3]["rcode"], 3)

    def test_malformed_queries_return_none(self):
        self.assertIsNone(smoke.build_dns_response(b"short", smoke.DNS_RECORDS))
        # Compression pointer in question section is rejected.
        self.assertIsNone(smoke.build_dns_response(b"\x00\x01\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\xc0\x0c\x00\x01\x00\x01", smoke.DNS_RECORDS))
        # Response packet (QR=1) is ignored.
        self.assertIsNone(smoke.build_dns_response(b"\x00\x01\x81\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x01", smoke.DNS_RECORDS))

    def test_the_package_fontconfig_must_map_each_generic_family_into_the_package(self):
        lines = "".join(
            f"FIREFOX SMOKE FONTCONFIG generic={generic} match={face}|"
            "/var/lib/hatos/rack/objects/abc/payload/share/fonts/dejavu/x.ttf\n"
            for generic, face in smoke.GENERIC_FACES.items())
        self.assertTrue(all(check.passed for check in smoke.font_checks(lines)))
        wrong = lines.replace("DejaVu Serif|", "DejaVu Math TeX Gyre|")
        self.assertFalse({c.name: c.passed for c in smoke.font_checks(wrong)}["font-serif"])
        outside = lines.replace("/payload/share/fonts/", "/usr/share/fonts/")
        self.assertFalse(all(check.passed for check in smoke.font_checks(outside)))

    def test_the_page_must_measure_each_family_as_its_face_and_the_missing_face_differently(self):
        widths = {"sans-serif": 10, "serif": 20, "monospace": 30, "DejaVu Sans": 10,
                  "DejaVu Serif": 20, "DejaVu Sans Mono": 30, smoke.NO_FACE: 5}
        self.assertTrue(smoke.page_font_checks([{"event": "fonts", "widths": widths}])[0].passed)
        self.assertFalse(smoke.page_font_checks([{"event": "fonts", "widths": {**widths, "serif": 99}}])[0].passed)
        self.assertFalse(smoke.page_font_checks([{"event": "fonts", "widths": {**widths, smoke.NO_FACE: 10}}])[0].passed)
        self.assertFalse(smoke.page_font_checks([])[0].passed)

    def test_the_font_script_names_each_family_and_reports_to_the_report_path(self):
        script = smoke.font_script().decode("utf-8")
        for name in (*smoke.GENERIC_FACES, *smoke.GENERIC_FACES.values(), smoke.NO_FACE):
            self.assertIn(f'"{name}"', script)
        self.assertIn('"/report"', script)

    def test_the_tls_inputs_are_written_to_fixed_guest_paths(self):
        with tempfile.TemporaryDirectory() as scratch:
            commands = smoke.debugfs_writes(
                Path("/r/c.tar"), Path("/r/t.json"), "https://10.0.2.2:8443/", 60, Path(scratch), "tls",
                bad_url="https://10.0.2.2:8444/",
                tls_files=((Path("/r/profile/cert9.db"), "/tls-cert9.db"), (Path("/r/profile/key4.db"), "/tls-key4.db")),
            )
            self.assertIn("write /r/profile/cert9.db /tls-cert9.db", commands)
            self.assertIn("write /r/profile/key4.db /tls-key4.db", commands)
            bad_line = next(line for line in commands if line.endswith(" /smoke-url-bad.txt"))
            self.assertEqual(Path(bad_line.split()[1]).read_text(), "https://10.0.2.2:8444/\n")

    @unittest.skipUnless(shutil.which("openssl") and shutil.which("certutil"),
                         "the test CA needs openssl and certutil")
    def test_the_test_ca_signs_the_server_and_the_smoke_profile_trusts_it(self):
        with tempfile.TemporaryDirectory() as scratch:
            pki = smoke.make_test_pki(Path(scratch))
            verified = subprocess.run(["openssl", "verify", "-CAfile", str(Path(scratch) / "ca.pem"),
                                       str(pki.good_cert)], capture_output=True, text=True, check=False)
            self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)
            self.assertTrue(pki.profile_cert9.is_file() and pki.profile_key4.is_file())
            listed = subprocess.run(["certutil", "-L", "-d", f"sql:{pki.profile_cert9.parent}",
                                     "-n", "HATOS smoke test CA"], capture_output=True, text=True, check=False)
            self.assertEqual(listed.returncode, 0, listed.stderr)

    def test_the_tls_server_logs_a_trusted_handshake_and_a_refused_one(self):
        if not (shutil.which("openssl") and shutil.which("certutil")):
            self.skipTest("the test CA needs openssl and certutil")
        import socket
        import ssl
        with tempfile.TemporaryDirectory() as scratch:
            pki = smoke.make_test_pki(Path(scratch))
            with smoke.TlsServer(pki.good_cert, pki.good_key) as good, \
                    smoke.TlsServer(pki.bad_cert, pki.bad_key) as bad:
                context = ssl.create_default_context(cafile=str(Path(scratch) / "ca.pem"))
                with socket.create_connection(("127.0.0.1", good.port), timeout=5) as raw:
                    with context.wrap_socket(raw, server_hostname=smoke.TLS_NAME) as tls:
                        tls.sendall(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                        self.assertIn(b"200", tls.recv(200))
                with self.assertRaises(ssl.SSLError), \
                        socket.create_connection(("127.0.0.1", bad.port), timeout=5) as raw:
                    with context.wrap_socket(raw, server_hostname=smoke.BAD_TLS_NAME):
                        pass
                time.sleep(0.3)
                self.assertIn({"event": "request", "path": "/"}, good.events())
                self.assertFalse([e for e in bad.events() if e["event"] != "handshake-failed"])
                self.assertTrue(any(e["event"] == "handshake-failed" for e in bad.events()))



class ProbeScriptTests(unittest.TestCase):
    """The guest probe (config/firefox/smoke/hatos-firefox-smoke.sh) runs under `set -u` on a base with no sed.

    Run 1 on 2026-12-19 ended at the first fetch: GUEST_HTTP_PORT was unset and the probe had no
    end marker, so the host waited for its timeout. These checks keep both faults out.
    """

    SCRIPT = REPO / "config/firefox/smoke/hatos-firefox-smoke.sh"

    def setUp(self):
        self.text = self.SCRIPT.read_text(encoding="utf-8")

    def test_the_guest_port_is_assigned_before_use(self):
        self.assertIn("GUEST_HTTP_PORT=8080\n", self.text)
        self.assertLess(self.text.index("GUEST_HTTP_PORT=8080"), self.text.index("$GUEST_HTTP_PORT"))

    def test_the_probe_uses_no_sed(self):
        # The base has no sed applet: a `sed` command prints nothing and the diagnostics go missing.
        commands = [line.strip() for line in self.text.splitlines() if not line.lstrip().startswith("#")]
        self.assertFalse([line for line in commands if "sed " in line or "| sed" in line or "$(sed" in line])

    def test_an_aborted_probe_still_prints_an_end_marker(self):
        self.assertIn("trap on_exit EXIT", self.text)
        self.assertIn('echo "FIREFOX SMOKE END status=$status"', self.text)
        self.assertLess(self.text.index("ended=1"), self.text.index('echo "FIREFOX SMOKE END status=$1"'))


if __name__ == "__main__":
    unittest.main()
