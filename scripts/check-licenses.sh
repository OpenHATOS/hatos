#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

for manifest in Cargo.toml kernel/Cargo.toml tools/xiao-uart-bridge/Cargo.toml tools/esp32s3-hid-injector/Cargo.toml; do
    cargo deny --manifest-path "$manifest" --config deny.toml --workspace check licenses
done

output=$(mktemp)
trap 'rm -f "$output"' EXIT
if cargo deny --manifest-path tools/license-fixtures/consumer/Cargo.toml --config deny.toml --workspace check licenses >"$output" 2>&1; then
    echo 'licence gate no longer rejects GPL-3.0-only' >&2
    exit 1
fi
if ! grep -q 'error\[rejected\]' "$output" || ! grep -q 'gpl3-only-dep' "$output"; then
    cat "$output" >&2
    echo 'GPL-3.0-only fixture failed without the expected rejection' >&2
    exit 1
fi
echo 'fixture rejected as expected'

if ! cargo deny --manifest-path tools/license-fixtures/allowed-consumer/Cargo.toml --config deny.toml --workspace check licenses >"$output" 2>&1; then
    cat "$output" >&2
    echo 'licence gate rejects GPL-2.0-only' >&2
    exit 1
fi
