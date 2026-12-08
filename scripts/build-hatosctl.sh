#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

target=${1:-aarch64-unknown-linux-musl}

# Inspect the same package and target as the separate build, excluding dev features.
features=$(cargo tree --locked -p hatosctl --target "$target" \
    -e normal,build,features -i regex -i regex-automata)
if grep -Eq 'regex feature "perf|regex-automata feature "(perf|hybrid|dfa|nfa-backtrack)' <<< "$features"; then
    echo 'hatosctl unexpectedly enables regex acceleration features:' >&2
    echo "$features" >&2
    exit 1
fi
cargo build --locked --release --target "$target" -p hatosctl
