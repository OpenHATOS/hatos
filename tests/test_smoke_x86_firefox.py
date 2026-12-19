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


# Scenarios (T062 crash, T063 tabs).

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
        for name in ("page", "tabs", "crash"):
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


if __name__ == "__main__":
    unittest.main()
