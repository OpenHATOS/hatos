#!/usr/bin/env python3
"""Import every config/openobserve/dashboards/*.json into OpenObserve, replacing by title."""

import base64
import json
import os
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONFIG = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config"))
CREDENTIALS = Path(os.environ.get("HATOS_OTEL_CREDENTIALS", CONFIG / "hatos-openobserve" / "credentials.env"))


def request(method: str, url: str, auth: str, body: dict | None = None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(
        url, data=data, method=method,
        headers={"Authorization": f"Basic {auth}", "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as response:
        return json.load(response)


def import_dashboards(host: str, org: str, auth: str, directory: Path) -> int:
    """Replace dashboards with the same title; return how many were imported."""
    base = f"http://{host}/api/{org}/dashboards"
    listing = request("GET", base, auth).get("dashboards", [])
    existing: dict[str, list[str]] = {}
    for entry in listing:
        dashboard = next((entry[v] for v in ("v5", "v4", "v3", "v2", "v1") if entry.get(v)), None)
        if dashboard:
            existing.setdefault(dashboard["title"], []).append(dashboard["dashboardId"])
    count = 0
    for path in sorted(directory.glob("*.json")):
        dashboard = json.loads(path.read_text())
        for dashboard_id in existing.get(dashboard["title"], []):
            request("DELETE", f"{base}/{dashboard_id}", auth)
        request("POST", base, auth, dashboard)
        count += 1
    return count


def main() -> int:
    values = dict(line.split("=", 1) for line in CREDENTIALS.read_text().splitlines() if "=" in line)
    auth = base64.b64encode(f"{values['ZO_ROOT_USER_EMAIL']}:{values['ZO_ROOT_USER_PASSWORD']}".encode()).decode()
    host = os.environ.get("HATOS_OTEL_UPSTREAM", "127.0.0.1:5080")
    org = os.environ.get("HATOS_OTEL_ORG", "default")
    deadline = time.monotonic() + 180
    while True:  # OpenObserve may still be starting right after an install
        try:
            request("GET", f"http://{host}/api/{org}/dashboards", auth)
            break
        except (OSError, urllib.error.URLError):
            if time.monotonic() > deadline:
                print("import-dashboards: OpenObserve did not become ready", file=sys.stderr)
                return 1
            time.sleep(3)
    count = import_dashboards(host, org, auth, ROOT / "config" / "openobserve" / "dashboards")
    print(f"imported {count} OpenObserve dashboard(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
