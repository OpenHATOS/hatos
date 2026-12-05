#!/usr/bin/env bash
set -euo pipefail
command=$1
device=$2
shift 2
initial=()
if [[ -n ${HATOS_CARD_INITIAL_FINGERPRINT:-} ]]; then
    initial=(--initial-fingerprint "$HATOS_CARD_INITIAL_FINGERPRINT")
fi
exec cargo run --locked --release -p hatos-image -- "$command" \
    --device "$device" --image "${HATOS_SD_IMAGE:-build/hatos-sd.img}" "${initial[@]}" "$@"
