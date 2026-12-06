#!/usr/bin/env python3
"""Post one OTLP/JSON span through the mutual-TLS gateway and find it in OpenObserve.

Needs `just journal-install` (certificates) and `just telemetry-install`.
Prints `PASS: telemetry ingest` on success.
"""

import base64
import json
import os
import subprocess
import sys
import time
import urllib.request
import uuid
from pathlib import Path

CONFIG = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config"))
TLS = Path(os.environ.get("HATOS_OTEL_TLS_DIR", CONFIG / "hatos-logd" / "tls"))
CREDENTIALS = Path(os.environ.get("HATOS_OTEL_CREDENTIALS", CONFIG / "hatos-openobserve" / "credentials.env"))
GATEWAY = os.environ.get("HATOS_OTEL_GATEWAY", "127.0.0.1:4318")
OPENOBSERVE = os.environ.get("HATOS_OTEL_UPSTREAM", "127.0.0.1:5080")
ORG = os.environ.get("HATOS_OTEL_ORG", "default")
WAIT_SECONDS = 60


def credentials() -> str:
    values = dict(line.split("=", 1) for line in CREDENTIALS.read_text().splitlines() if "=" in line)
    return base64.b64encode(f"{values['ZO_ROOT_USER_EMAIL']}:{values['ZO_ROOT_USER_PASSWORD']}".encode()).decode()


def post_span(service: str) -> None:
    now = time.time_ns()
    body = {
        "resourceSpans": [{
            "resource": {"attributes": [
                {"key": "service.name", "value": {"stringValue": service}},
                {"key": "host.name", "value": {"stringValue": "smoke"}},
            ]},
            "scopeSpans": [{"scope": {"name": "smoke"}, "spans": [{
                "traceId": uuid.uuid4().hex,
                "spanId": uuid.uuid4().hex[:16],
                "name": "smoke.span",
                "kind": 1,
                "startTimeUnixNano": str(now - 5_000_000),
                "endTimeUnixNano": str(now),
            }]}],
        }]
    }
    subprocess.run(
        ["curl", "--silent", "--show-error", "--fail", "--max-time", "10",
         "--cacert", str(TLS / "ca.pem"), "--cert", str(TLS / "client.pem"), "--key", str(TLS / "client.key"),
         "-H", "Content-Type: application/json", "--data", json.dumps(body),
         f"https://{GATEWAY}/v1/traces"],
        check=True,
    )


def found(service: str, auth: str) -> bool:
    end = time.time_ns() // 1000
    query = {"query": {"sql": f"select * from \"default\" where service_name = '{service}'",
                       "start_time": end - 600_000_000, "end_time": end + 60_000_000, "from": 0, "size": 5}}
    request = urllib.request.Request(
        f"http://{OPENOBSERVE}/api/{ORG}/_search?type=traces", data=json.dumps(query).encode(),
        headers={"Authorization": f"Basic {auth}", "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return json.load(response).get("total", 0) > 0
    except OSError:
        return False


def main() -> int:
    service = f"smoke-{uuid.uuid4().hex[:8]}"
    deadline = time.monotonic() + WAIT_SECONDS
    try:
        auth = credentials()
    except (OSError, KeyError) as error:
        print(f"FAIL: no OpenObserve credentials ({error}); run `just telemetry-install`")
        return 1
    while True:  # OpenObserve may still be starting right after an install
        try:
            post_span(service)
            break
        except (OSError, subprocess.CalledProcessError) as error:
            if time.monotonic() > deadline:
                print(f"FAIL: could not send through the gateway ({type(error).__name__}); run `just telemetry-install`")
                return 1
            time.sleep(3)
    while time.monotonic() < deadline:
        if found(service, auth):
            print("PASS: telemetry ingest")
            return 0
        time.sleep(2)
    print(f"FAIL: span for {service} not found in OpenObserve after {WAIT_SECONDS}s")
    return 1


if __name__ == "__main__":
    sys.exit(main())
