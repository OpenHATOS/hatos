"""scripts/import-dashboards.py replaces OpenObserve dashboards by title."""

import importlib.util
import json
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "import_dashboards", Path(__file__).resolve().parents[1] / "scripts" / "import-dashboards.py"
)
module = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(module)


def fake_openobserve(existing: list[dict]):
    calls: list[tuple[str, str, dict | None, str | None]] = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args) -> None:  # silence
            pass

        def reply(self, payload) -> None:
            data = json.dumps(payload).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self) -> None:
            calls.append(("GET", self.path, None, self.headers.get("Authorization")))
            self.reply({"dashboards": existing} if self.path.endswith("/dashboards") else {"status": "ok"})

        def do_DELETE(self) -> None:
            calls.append(("DELETE", self.path, None, self.headers.get("Authorization")))
            self.reply({})

        def do_POST(self) -> None:
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            calls.append(("POST", self.path, body, self.headers.get("Authorization")))
            self.reply({})

    server = HTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, calls


class ImportDashboards(unittest.TestCase):
    def run_import(self, existing: list[dict]) -> list[tuple]:
        server, calls = fake_openobserve(existing)
        with tempfile.TemporaryDirectory() as directory:
            Path(directory, "a.json").write_text(json.dumps({"title": "HATOS latency", "version": 5}))
            Path(directory, "notes.txt").write_text("ignored")
            module.import_dashboards(f"127.0.0.1:{server.server_port}", "default", "Zm9v", Path(directory))
        server.shutdown()
        return [c for c in calls if c[0] != "GET" or c[1].endswith("/dashboards")]

    def test_creates_a_missing_dashboard(self) -> None:
        calls = self.run_import([])
        self.assertEqual([c[0] for c in calls], ["GET", "POST"])
        self.assertEqual(calls[1][2]["title"], "HATOS latency")
        self.assertEqual(calls[1][3], "Basic Zm9v")

    def test_replaces_a_dashboard_with_the_same_title(self) -> None:
        existing = [{"v5": {"dashboardId": "42", "title": "HATOS latency"}}, {"v5": {"dashboardId": "7", "title": "Other"}}]
        calls = self.run_import(existing)
        self.assertEqual([c[0] for c in calls], ["GET", "DELETE", "POST"])
        self.assertTrue(calls[1][1].endswith("/dashboards/42"))


if __name__ == "__main__":
    unittest.main()
