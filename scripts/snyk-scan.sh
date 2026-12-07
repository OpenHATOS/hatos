#!/usr/bin/env bash
# Run Snyk open-source (SBOM) and Snyk Code scans, then apply the reviewed gate.
#
# Reports land in build/snyk/. Credentials come from SNYK_TOKEN (CI) or a
# previous `snyk auth` (local). Exit codes: 0 pass, 1 blocking finding or
# stale exception, 2 scanner or configuration failure.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"
out="build/snyk"
mkdir -p "$out"

if [[ -z "${SNYK_TOKEN:-}" ]] && ! snyk whoami >/dev/null 2>&1; then
    echo "snyk-scan: no Snyk credentials; run 'snyk auth' or set SNYK_TOKEN" >&2
    exit 2
fi

# Dependency scan: Snyk tests SBOMs for Cargo, not Cargo.lock directly.
python3 scripts/snyk-cargo-sbom.py --output "$out/hatos-cargo.cdx.json"
rc=0
snyk sbom test --file="$out/hatos-cargo.cdx.json" --json-file-output="$out/sbom-test.json" || rc=$?
if [[ "$rc" -gt 1 ]]; then
    echo "snyk-scan: snyk sbom test failed with exit $rc" >&2
    exit 2
fi

# Static analysis. Snyk Code has no Rust support on this plan, so Rust sources
# are covered by the SonarCloud and clippy checks instead.
rc=0
snyk code test . \
    --exclude=linux,build,target,.git \
    --sarif-file-output="$out/code.sarif" || rc=$?
if [[ "$rc" -gt 1 ]]; then
    echo "snyk-scan: snyk code test failed with exit $rc" >&2
    exit 2
fi

python3 scripts/snyk-gate.py \
    --sbom "$out/sbom-test.json" \
    --code "$out/code.sarif" \
    --accepted config/snyk/accepted-risks.json
