#!/bin/sh
# SMOKE (specs/001-firefox-on-hatos, T061): never shipped. Staged only into the Firefox smoke
# image by scripts/stage-x86-cosmic.py --firefox-smoke. It runs inside the guest and prints
# markers that scripts/smoke-x86-firefox.py reads from the serial console.
#
# Order: check the base holds no Firefox file (FR-028), import the signed catalog from the data
# volume, install Firefox with rack, then start it headless and load the test page that the host
# serves. The package lives under /var/lib/hatos/rack, which is /data/var on the data volume.
# The data volume holds these files, written by the host before the boot:
#   /data/hatos-firefox.tar   the signed offline catalog
#   /data/trust.json          the public key that verifies it
#   /data/smoke-url.txt       the page URL, one line
#   /data/smoke-alive.txt     seconds to keep Firefox running after it starts, one number
#
# The probe does not use busybox `timeout`, as the throwaway probe does not: it starts
# Firefox from rack in the background, and `sleep`, `kill` and `wait` need only fork and exec.
set -u

end() {
    echo "FIREFOX SMOKE END status=$1"
    sync
    exit "$1"
}

echo "FIREFOX SMOKE START"
for file in /data/hatos-firefox.tar /data/trust.json /data/smoke-url.txt /data/smoke-alive.txt; do
    if [ ! -f "$file" ]; then
        echo "FIREFOX SMOKE INPUT FAIL missing=$file"
        end 2
    fi
done
url=$(cat /data/smoke-url.txt)
alive=$(cat /data/smoke-alive.txt)

# FR-028: the base must not hold a Firefox file. The host also reads the base archive, but this
# checks the file system the guest runs on.
base=pass
for path in /usr/bin/firefox-esr /usr/bin/firefox /usr/lib/firefox-esr /usr/lib/firefox \
        /usr/libexec/firefox /usr/share/applications/firefox-esr.desktop; do
    if [ -e "$path" ]; then
        echo "FIREFOX SMOKE BASE FAIL present=$path"
        base=fail
    fi
done
if [ "$base" = pass ]; then
    echo "FIREFOX SMOKE BASE PASS"
fi

/bin/rack --trust /data/trust.json import /data/hatos-firefox.tar
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "FIREFOX SMOKE IMPORT FAIL status=$rc"
    end 1
fi
echo "FIREFOX SMOKE IMPORT PASS"

/bin/rack --trust /data/trust.json install firefox
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "FIREFOX SMOKE INSTALL FAIL status=$rc"
    end 1
fi
/bin/rack list
/bin/rack verify firefox
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "FIREFOX SMOKE INSTALL FAIL verify status=$rc"
    end 1
fi
echo "FIREFOX SMOKE INSTALL PASS"

mkdir -p /data/firefox-smoke-profile
MOZ_HEADLESS=1 MOZ_CRASHREPORTER_DISABLE=1 HOME=/root \
    /bin/rack --trust /data/trust.json run firefox --headless --no-remote \
    --profile /data/firefox-smoke-profile "$url" &
pid=$!
echo "FIREFOX SMOKE FIREFOX START pid=$pid url=$url"

sleep "$alive"
if kill -0 "$pid" 2>/dev/null; then
    echo "FIREFOX SMOKE ALIVE after=${alive}s pid=$pid"
else
    wait "$pid"
    echo "FIREFOX SMOKE DEAD after=${alive}s status=$?"
    end 1
fi
kill -TERM "$pid" 2>/dev/null
wait "$pid"
echo "FIREFOX SMOKE STOP status=$?"
end 0
