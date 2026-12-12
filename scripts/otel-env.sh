#!/usr/bin/env bash
# Print kernel arguments for development telemetry export.
#
# Usage: otel-env.sh <qemu|pi3> [ssh-port | uart-port | sd]
#   qemu: instance qemu-<ssh port> (default port $HATOS_SSH_PORT or 2222), collector 10.0.2.2
#   pi3:  instance pi3-<UART bridge serial> from /dev/serial/by-id/..._<SERIAL>-if00,
#         or pi3-sd for an SD-staged Pi; collector 192.168.1.199
# HATOS_INSTANCE overrides the name. Prints nothing when HATOS_OTEL=off or
# the gateway is not installed (unless HATOS_OTEL_ENDPOINT selects direct HTTPS).
set -euo pipefail

board=${1:-}
port=${2:-}
kernel=${HATOS_KERNEL:-rust}
config_home=${XDG_CONFIG_HOME:-$HOME/.config}

case $board in
    qemu) address=10.0.2.2 ;;
    pi3) address=192.168.1.199 ;;
    *) echo "otel-env: board must be qemu or pi3" >&2; exit 2 ;;
esac
case $kernel in
    rust | linux) ;;
    *) echo "otel-env: HATOS_KERNEL must be rust or linux" >&2; exit 2 ;;
esac

if [[ -n ${HATOS_INSTANCE:-} ]]; then
    instance=$HATOS_INSTANCE
elif [[ $board == qemu ]]; then
    instance="qemu-${port:-${HATOS_SSH_PORT:-2222}}"
elif [[ $port == sd ]]; then
    instance=pi3-sd
else
    port=${port:-/dev/serial/by-id/usb-HATOS_XIAO_RP2040_UART_Bridge_HATOS-UART0-if00}
    serial=${port##*_}
    serial=${serial%%-if*}
    serial=$(printf '%s' "$serial" | tr 'A-Z' 'a-z' | tr -c 'a-z0-9\n-' '-')
    serial=${serial#hatos-}
    instance="pi3-${serial:-uart}"
fi
if [[ ! $instance =~ ^[a-z0-9-]{1,32}$ ]]; then
    echo "otel-env: HATOS_INSTANCE/instance '$instance' must be 1-32 characters of a-z, 0-9 and -" >&2
    exit 2
fi

if [[ ${HATOS_OTEL:-on} == off ]]; then
    exit 0
fi

endpoint=${HATOS_OTEL_ENDPOINT:-}
if [[ -n $endpoint ]]; then
    if [[ $endpoint != https://?* || $endpoint == *[[:space:]@?#]* ]]; then
        echo "otel-env: HATOS_OTEL_ENDPOINT requires an HTTPS base URL without credentials, query, or fragment" >&2
        exit 2
    fi
elif [[ -f "$config_home/hatos-openobserve/credentials.env" ]]; then
    endpoint=$address:4318
else
    exit 0
fi
printf 'hatos.otel=%s hatos.instance=%s hatos.clock_unix=%s hatos.board=%s hatos.kernel=%s\n' \
    "$endpoint" "$instance" "$(date +%s)" "$board" "$kernel"
