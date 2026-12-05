#!/usr/bin/env python3
"""Call the hatos-mcp tools over HTTP and check the answers.

Needs `just telemetry-install`. Prints `PASS: mcp tools` on success.
"""

import json
import os
import sys
import urllib.error
import urllib.request
from pathlib import Path

CONFIG = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config"))
CREDENTIALS = Path(os.environ.get("HATOS_OTEL_CREDENTIALS", CONFIG / "hatos-openobserve" / "credentials.env"))
URL = os.environ.get("HATOS_MCP_URL", "http://127.0.0.1:5090/mcp")
EXPECTED = {"get_trace", "latency_summary", "list_dashboards", "list_instances", "query_metrics", "search_logs", "search_traces"}


def rpc(method: str, params: dict | None = None) -> dict:
    body = {"jsonrpc": "2.0", "id": 1, "method": method}
    if params is not None:
        body["params"] = params
    request = urllib.request.Request(
        URL,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "Accept": "application/json, text/event-stream"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.loads(response.read())


def call(name: str, arguments: dict) -> dict:
    return rpc("tools/call", {"name": name, "arguments": arguments})["result"]


def main() -> int:
    password = dict(
        line.split("=", 1) for line in CREDENTIALS.read_text().splitlines() if "=" in line
    )["ZO_ROOT_USER_PASSWORD"]
    answers = []
    try:
        names = {t["name"] for t in rpc("tools/list")["result"]["tools"]}
        if names != EXPECTED:
            raise AssertionError(f"tools: {sorted(names)}")
        for name, arguments in [("list_instances", {}), ("search_traces", {"limit": 1}), ("search_logs", {"limit": 1}), ("list_dashboards", {})]:
            result = call(name, arguments)
            answers.append(json.dumps(result))
            if result.get("isError"):
                raise AssertionError(f"{name}: {result}")
        bad_log = call("search_logs", {"text": "x' OR '1'='1"})
        answers.append(json.dumps(bad_log))
        if bad_log.get("isError") is not True:
            raise AssertionError(f"bad log text accepted: {bad_log}")
        bad = call("search_traces", {"instance": "x' OR '1'='1"})
        answers.append(json.dumps(bad))
        if bad.get("isError") is not True:
            raise AssertionError(f"bad instance accepted: {bad}")
    except (urllib.error.URLError, AssertionError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    if any(password in a for a in answers):
        print("FAIL: the OpenObserve password appears in a tool answer", file=sys.stderr)
        return 1
    print("PASS: mcp tools")
    return 0


if __name__ == "__main__":
    sys.exit(main())
