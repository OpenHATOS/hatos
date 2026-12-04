"""Access-control regression tests for the physical video smoke server."""
import importlib.util
import pathlib
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer

spec = importlib.util.spec_from_file_location("smoke_video", pathlib.Path(__file__).with_name("smoke-rust-video.py"))
video = importlib.util.module_from_spec(spec)
spec.loader.exec_module(video)


class MediaHandlerTest(unittest.TestCase):
    def test_capability_and_file_allowlist(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "clip").write_bytes(b"media")
            (root / "private").write_bytes(b"private")
            server = ThreadingHTTPServer(("127.0.0.1", 0), video.media_handler(root, "secret", {"clip"}))
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            try:
                base = f"http://127.0.0.1:{server.server_port}"
                with urllib.request.urlopen(base + "/secret/clip") as response:
                    self.assertEqual(response.read(), b"media")
                for path in ("/wrong/clip", "/secret/private", "/secret/../private"):
                    with self.subTest(path=path), self.assertRaises(urllib.error.HTTPError) as error:
                        urllib.request.urlopen(base + path)
                    self.assertEqual(error.exception.code, 404)
                    error.exception.close()
            finally:
                server.shutdown()
                thread.join()
                server.server_close()


if __name__ == "__main__":
    unittest.main()
