#!/usr/bin/env bash
# Writes the OTLP Basic auth header for a private x86 installer build. The token comes from the
# environment, normally from `sops exec-env`, and is never printed or written to the repository.
#   HATOS_OTLP_ACCOUNT=<service-account e-mail> [HATOS_OTLP_SECRET=O2_MINIPC_TOKEN] \
#     sops exec-env ~/secrets/secrets.env 'scripts/write-x86-otlp-config.sh build/otlp'
set -euo pipefail
dir=${1:?usage: write-x86-otlp-config.sh DIRECTORY}
account=${HATOS_OTLP_ACCOUNT:?set HATOS_OTLP_ACCOUNT to the service account e-mail}
secret=${HATOS_OTLP_SECRET:-O2_MINIPC_TOKEN}
token=${!secret:?the environment does not provide $secret}
umask 077
mkdir -p "$dir"
printf 'Authorization: Basic %s\n' "$(printf '%s' "$account:$token" | base64 -w0)" > "$dir/headers"
echo "wrote $dir/headers"
