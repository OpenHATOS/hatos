#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

for manifest in Cargo.toml kernel/Cargo.toml tools/xiao-uart-bridge/Cargo.toml tools/esp32s3-hid-injector/Cargo.toml; do
    features=()
    if [[ "$manifest" == tools/esp32s3-hid-injector/Cargo.toml ]]; then
        features=(--features firmware)
    fi
    cargo deny --locked --manifest-path "$manifest" --config deny.toml --workspace "${features[@]}" check licenses
done

output=$(mktemp)
trap 'rm -f "$output"' EXIT
if cargo deny --locked --format json --manifest-path tools/license-fixtures/consumer/Cargo.toml --config deny.toml --workspace check licenses >"$output" 2>&1; then
    echo 'licence gate no longer rejects GPL-3.0-only' >&2
    exit 1
fi
if ! python3 - "$output" <<'PYJSON'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as output:
        diagnostics = [json.loads(line) for line in output]
    matched = any(
        item.get("type") == "diagnostic"
        and (fields := item.get("fields", {})).get("severity") == "error"
        and fields.get("code") == "rejected"
        and any(graph.get("Krate", {}).get("name") == "gpl3-only-dep"
                for graph in fields.get("graphs", []))
        and any(label.get("span") == "GPL-3.0-only"
                and label.get("message", "").startswith("rejected:")
                for label in fields.get("labels", []))
        for item in diagnostics
    )
except (OSError, ValueError, AttributeError, TypeError):
    matched = False
sys.exit(0 if matched else 1)
PYJSON
then
    cat "$output" >&2
    echo 'GPL-3.0-only fixture failed without the expected rejection' >&2
    exit 1
fi
echo 'fixture rejected as expected'

if ! cargo deny --locked --manifest-path tools/license-fixtures/allowed-consumer/Cargo.toml --config deny.toml --workspace check licenses >"$output" 2>&1; then
    cat "$output" >&2
    echo 'licence gate rejects GPL-2.0-only' >&2
    exit 1
fi
