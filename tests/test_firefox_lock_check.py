"""Tests for scripts/firefox_lock_check.py (issue #513), which HEADs each archive pinned in the lock.

The HTTP layer is mocked: urllib.request.urlopen is replaced, so these tests make no network
requests. One test reads the real config/firefox/packages.lock, offline, to check that the
parser covers every pinned package.
"""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
import io
import tempfile
import unittest
from unittest import mock
import urllib.error
import sys


ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / "config" / "firefox" / "packages.lock"
sys.path.insert(0, str(ROOT / "scripts"))

import firefox_lock_check as check  # noqa: E402


MAIN = "https://cdn.alpinelinux.org/v3.25/main"
COMMUNITY = "https://cdn.alpinelinux.org/v3.25/community"
LOCK_TEXT = (
    "# packages.lock fixture\n"
    f"package busybox 1.38.0-r13 {MAIN} abc GPL-2.0-only\n"
    f"package firefox-esr 153.8.0-r0 {COMMUNITY}/ dfe GPL-3.0-only AND MPL-2.0\n"
    "file usr/bin/busybox bin/busybox busybox 755 no\n"
)


class FakeResponse:
    def __init__(self, status):
        self.status = status

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


def http_error(code):
    return urllib.error.HTTPError("https://example.invalid", code, "x", {}, io.BytesIO(b""))


class ParseTests(unittest.TestCase):
    def test_each_package_record_gives_its_archive_url(self):
        archives = check.parse_archives(LOCK_TEXT)

        self.assertEqual(archives, [
            check.Archive("busybox", "1.38.0-r13", f"{MAIN}/x86_64/busybox-1.38.0-r13.apk"),
            # A trailing slash on the repository is not doubled in the URL.
            check.Archive("firefox-esr", "153.8.0-r0",
                          f"{COMMUNITY}/x86_64/firefox-esr-153.8.0-r0.apk"),
        ])

    def test_file_and_link_records_are_not_archives(self):
        archives = check.parse_archives("file a b c 644 no\nlink a b c d no\n"
                                        f"package busybox 1.38.0-r13 {MAIN} abc GPL-2.0-only\n")

        self.assertEqual([archive.name for archive in archives], ["busybox"])

    def test_a_lock_without_package_records_is_refused(self):
        with self.assertRaises(check.LockCheckError):
            check.parse_archives("# nothing pinned\n")

    def test_a_short_package_record_is_refused(self):
        with self.assertRaises(check.LockCheckError) as raised:
            check.parse_archives(f"package busybox 1.38.0-r13 {MAIN}\n")

        self.assertIn("line 1", str(raised.exception))

    def test_the_real_lock_names_every_pinned_archive(self):
        # Offline: the lock is read, not fetched.
        text = LOCK.read_text()
        package_lines = [line for line in text.splitlines() if line.startswith("package ")]

        archives = check.parse_archives(text)

        self.assertEqual(len(archives), len(package_lines))
        self.assertEqual(len(archives), 127)
        self.assertIn(f"{COMMUNITY}/x86_64/firefox-esr-153.8.0-r0.apk",
                      [archive.url for archive in archives])


class HeadStatusTests(unittest.TestCase):
    def test_a_head_request_returns_the_status_of_the_response(self):
        with mock.patch("urllib.request.urlopen", return_value=FakeResponse(200)) as urlopen:
            status = check.head_status("https://example.invalid/a.apk", timeout=5)

        self.assertEqual(status, 200)
        request = urlopen.call_args.args[0]
        self.assertEqual(request.get_method(), "HEAD")
        self.assertEqual(request.full_url, "https://example.invalid/a.apk")
        self.assertEqual(urlopen.call_args.kwargs["timeout"], 5)

    def test_a_404_is_returned_as_a_status_not_raised(self):
        with mock.patch("urllib.request.urlopen", side_effect=http_error(404)):
            self.assertEqual(check.head_status("https://example.invalid/gone.apk"), 404)

    def test_a_connection_failure_is_raised_as_oserror(self):
        failure = urllib.error.URLError("name or service not known")
        with mock.patch("urllib.request.urlopen", side_effect=failure):
            with self.assertRaises(OSError):
                check.head_status("https://example.invalid/a.apk")


class CheckArchivesTests(unittest.TestCase):
    def setUp(self):
        self.archives = check.parse_archives(LOCK_TEXT)

    def test_results_keep_the_order_of_the_lock(self):
        results = check.check_archives(self.archives, head=lambda url: 200)

        self.assertEqual([result.archive.name for result in results], ["busybox", "firefox-esr"])
        self.assertTrue(all(result.served for result in results))

    def test_a_404_is_reported_as_not_served(self):
        statuses = {self.archives[0].url: 404, self.archives[1].url: 200}

        results = check.check_archives(self.archives, head=lambda url: statuses[url])

        self.assertFalse(results[0].served)
        self.assertEqual(results[0].status, 404)
        self.assertTrue(results[1].served)

    def test_a_redirect_that_is_not_followed_is_not_served(self):
        results = check.check_archives(self.archives[:1], head=lambda url: 301)

        self.assertFalse(results[0].served)

    def test_a_transport_failure_is_reported_with_its_reason(self):
        def head(url):
            raise urllib.error.URLError("timed out")

        results = check.check_archives(self.archives[:1], head=head)

        self.assertIsNone(results[0].status)
        self.assertFalse(results[0].served)
        self.assertEqual(results[0].detail, "timed out")

    def test_describe_names_missing_archives(self):
        result = check.Result(self.archives[0], 404)

        self.assertEqual(check.describe(result), "MISSING (404): busybox 1.38.0-r13")


class MainTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.lock = Path(directory.name) / "packages.lock"
        self.lock.write_text(LOCK_TEXT)

    def run_main(self, responses):
        """Run main() with urlopen answering from `responses` (URL -> status or exception)."""
        def urlopen(request, timeout):
            answer = responses[request.full_url]
            if isinstance(answer, Exception):
                raise answer
            return FakeResponse(answer)

        out, err = StringIO(), StringIO()
        with mock.patch("urllib.request.urlopen", side_effect=urlopen), \
                redirect_stdout(out), redirect_stderr(err):
            code = check.main(["--lock", str(self.lock)])
        return code, out.getvalue(), err.getvalue()

    def test_exit_zero_when_every_archive_is_served(self):
        code, out, err = self.run_main({
            f"{MAIN}/x86_64/busybox-1.38.0-r13.apk": 200,
            f"{COMMUNITY}/x86_64/firefox-esr-153.8.0-r0.apk": 200,
        })

        self.assertEqual(code, 0, err)
        self.assertIn("2 pinned archives, 0 not served", out)
        self.assertEqual(err, "")

    def test_exit_one_and_names_the_archive_that_returns_404(self):
        code, out, err = self.run_main({
            f"{MAIN}/x86_64/busybox-1.38.0-r13.apk": http_error(404),
            f"{COMMUNITY}/x86_64/firefox-esr-153.8.0-r0.apk": 200,
        })

        self.assertEqual(code, 1)
        self.assertIn("MISSING (404): busybox 1.38.0-r13", err)
        self.assertIn(f"{MAIN}/x86_64/busybox-1.38.0-r13.apk", err)
        self.assertNotIn("firefox-esr", err)
        self.assertIn("2 pinned archives, 1 not served", out)

    def test_exit_one_when_a_request_cannot_be_made(self):
        code, _, err = self.run_main({
            f"{MAIN}/x86_64/busybox-1.38.0-r13.apk": urllib.error.URLError("no route to host"),
            f"{COMMUNITY}/x86_64/firefox-esr-153.8.0-r0.apk": 200,
        })

        self.assertEqual(code, 1)
        self.assertIn("UNCHECKED (no route to host): busybox", err)

    def test_exit_one_when_the_lock_cannot_be_read(self):
        self.lock.unlink()
        err = StringIO()
        with redirect_stderr(err):
            code = check.main(["--lock", str(self.lock)])

        self.assertEqual(code, 1)
        self.assertIn("firefox lock check:", err.getvalue())

    def test_no_request_is_made_for_a_lock_without_archives(self):
        self.lock.write_text("# empty\n")
        with mock.patch("urllib.request.urlopen") as urlopen, redirect_stderr(StringIO()):
            code = check.main(["--lock", str(self.lock)])

        self.assertEqual(code, 1)
        urlopen.assert_not_called()


if __name__ == "__main__":
    unittest.main()
