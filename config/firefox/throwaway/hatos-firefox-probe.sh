#!/bin/sh
# THROWAWAY (specs/001-firefox-on-hatos, T015). Staged only into the Firefox throwaway COSMIC
# image by scripts/stage-x86-cosmic.py --firefox-probe. Never shipped.
#
# Runs Alpine's unmodified Firefox ESR once, headless, for about 60 seconds, so that the
# kernel's gap log (hatos.syscall-log=1, contract K8) records what it asks for. The markers
# are read by scripts/firefox_gaps_run.py from the serial console.
#
# The probe does not use busybox `timeout`: it starts with vfork (syscall 58), which HATOS does
# not implement yet, and the first attempt failed there before Firefox ran (see docs/firefox.md).
# Background, sleep and kill need only fork and exec.
profile=/tmp/hatos-firefox-probe
mkdir -p "$profile"
echo "FIREFOX PROBE START"
MOZ_HEADLESS=1 MOZ_CRASHREPORTER_DISABLE=1 /usr/bin/firefox-esr --headless --no-remote \
    --profile "$profile" about:blank &
pid=$!
sleep 60
kill -TERM "$pid" 2>/dev/null
wait "$pid"
echo "FIREFOX PROBE END status=$?"
