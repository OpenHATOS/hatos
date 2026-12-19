#!/bin/sh
# SMOKE (specs/001-firefox-on-hatos, T061 to T063): never shipped. Staged only into the Firefox smoke
# image by scripts/stage-x86-cosmic.py --firefox-smoke. It runs inside the guest and prints
# markers that scripts/smoke-x86-firefox.py reads from the serial console.
#
# Order: check the base holds no Firefox file (FR-028), import the signed catalog from the data
# volume, install Firefox with rack, then start it headless. The scenario decides what happens next:
#   page   (T061) load the test page the host serves, keep Firefox alive for the alive time.
#   tabs   (T063) the same, with the tabs page: its script opens three tabs and a second window.
#   crash  (T062) forced failures: a content process, then the whole browser, then Firefox again.
# The package lives under /var/lib/hatos/rack, which is /data/var on the data volume.
# The data volume holds these files, written by the host before the boot:
#   /data/hatos-firefox.tar   the signed offline catalog
#   /data/trust.json          the public key that verifies it
#   /data/smoke-url.txt       the page URL, one line
#   /data/smoke-alive.txt     seconds to keep Firefox running after it starts, one number
#   /data/smoke-scenario.txt  page, tabs or crash, one word (missing means page)
#
# The probe does not use busybox `timeout`, as the throwaway probe does not: it starts
# Firefox from rack in the background, and `sleep`, `kill` and `wait` need only fork and exec.
# `/bin/busybox ps` names the content process. The full busybox is in the base even where no
# symbolic link names an applet.
set -u

# Timestamp marker (issue #567): the guest's clock in whole seconds, so the host can time each
# step from the serial log. The probe reads `FIREFOX SMOKE TIME <step> t=<seconds>` lines.
mark() {
    echo "FIREFOX SMOKE TIME $1 t=$(/bin/busybox date +%s 2>/dev/null || echo unknown)"
}

# Gecko log (issue #512), opt-in and off by default. A measurement run (the harness's --moz-log)
# writes the MOZ_LOG module list to /data/smoke-moz-log.txt. Firefox then logs to
# /data/firefox-moz-log/moz.log on the data volume (one file per process). Gecko's log has no
# timestamps, so a sampler prints each file's size and the guest clock every second; the host
# places each log line in time from its byte offset. Without the file, Firefox runs without a log.
moz_modules=""
sampler=""
if [ -f /data/smoke-moz-log.txt ]; then
    moz_modules=$(cat /data/smoke-moz-log.txt)
fi
if [ -n "$moz_modules" ]; then
    mkdir -p /data/firefox-moz-log
    export MOZ_LOG="$moz_modules" MOZ_LOG_FILE=/data/firefox-moz-log/moz.log
fi

sample_log() {
    while :; do
        now=$(/bin/busybox date +%s 2>/dev/null || echo unknown)
        for file in /data/firefox-moz-log/*; do
            [ -f "$file" ] || continue
            size=$(/bin/busybox wc -c < "$file")
            echo "FIREFOX SMOKE LOG SAMPLE t=$now file=${file##*/} bytes=$size"
        done
        sleep 1
    done
}

end() {
    if [ -n "$sampler" ]; then
        kill "$sampler" 2>/dev/null
    fi
    echo "FIREFOX SMOKE END status=$1"
    mark sync-start
    sync
    mark sync-end
    exit "$1"
}

# Whether a process runs. `kill -0` is the only test that works for another process: the kernel
# generates /proc/<pid> files for the calling process only (docs/kernel-build.md, procfs limits).
running() {
    kill -0 "$1" 2>/dev/null
}

# The first process whose command line has -contentproc: a content process of the browser. The
# guest cannot read another process's command line on this kernel, so this normally prints nothing
# and the probe says so (the crash scenario then fails on the content step, not on the browser).
find_content() {
    /bin/busybox ps -o pid,args 2>/dev/null | while read -r candidate rest; do
        case "$rest" in
            *-contentproc*) echo "$candidate"; break ;;
        esac
    done
}

start_firefox() {
    mark firefox-start
    MOZ_HEADLESS=1 MOZ_CRASHREPORTER_DISABLE=1 HOME=/root \
        /bin/rack --trust /data/trust.json run firefox --headless --no-remote \
        --profile /data/firefox-smoke-profile "$1" &
    pid=$!
    if [ -n "$moz_modules" ] && [ -z "$sampler" ]; then
        sample_log &
        sampler=$!
    fi
}

echo "FIREFOX SMOKE START"
mark start
for file in /data/hatos-firefox.tar /data/trust.json /data/smoke-url.txt /data/smoke-alive.txt; do
    if [ ! -f "$file" ]; then
        echo "FIREFOX SMOKE INPUT FAIL missing=$file"
        end 2
    fi
done
url=$(cat /data/smoke-url.txt)
alive=$(cat /data/smoke-alive.txt)
scenario=page
if [ -f /data/smoke-scenario.txt ]; then
    scenario=$(cat /data/smoke-scenario.txt)
fi

# Diagnostic (issue #512): with /data/smoke-io-bench.txt, read 64 MiB of the catalog on the data
# volume twice, in 4 KiB and in 1 MiB blocks, and print the seconds for each. A 4 KiB read of a cold
# page is one device round trip, so the 4 KiB time per MiB is the cost Firefox pays per page it faults in.
if [ -f /data/smoke-io-bench.txt ]; then
    for bs in 4096 1048576; do
        count=$((67108864 / bs))
        t0=$(/bin/busybox date +%s)
        /bin/busybox dd if=/data/hatos-firefox.tar of=/dev/null bs=$bs count=$count 2>/dev/null
        t1=$(/bin/busybox date +%s)
        echo "FIREFOX SMOKE IO BENCH bs=$bs bytes=67108864 seconds=$((t1 - t0)) start=$t0 end=$t1"
    done
fi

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

# Diagnostic (issue #512): with /data/smoke-skip-install.txt, the harness's --reuse-volume has already
# imported and installed Firefox on this data volume, so the probe skips the import, install and verify
# (about 25 minutes at host load 30) and starts from a fresh profile. The file is absent in a real run.
if [ -f /data/smoke-skip-install.txt ]; then
    echo "FIREFOX SMOKE INSTALL SKIPPED (diagnostic: the installed store is reused)"
    # Busybox applets without a link in the base are called through /bin/busybox (see the header).
    /bin/busybox rm -rf /data/firefox-smoke-profile /data/firefox-moz-log
else
    mark import-start
    /bin/rack --trust /data/trust.json import /data/hatos-firefox.tar
    rc=$?
    mark import-end
    if [ "$rc" -ne 0 ]; then
        echo "FIREFOX SMOKE IMPORT FAIL status=$rc"
        end 1
    fi
    echo "FIREFOX SMOKE IMPORT PASS"

    mark install-start
    /bin/rack --trust /data/trust.json install firefox
    rc=$?
    mark install-end
    if [ "$rc" -ne 0 ]; then
        echo "FIREFOX SMOKE INSTALL FAIL status=$rc"
        end 1
    fi
    /bin/rack list
    mark list-end
    mark verify-start
    /bin/rack verify firefox
    rc=$?
    mark verify-end
    if [ "$rc" -ne 0 ]; then
        echo "FIREFOX SMOKE INSTALL FAIL verify status=$rc"
        end 1
    fi
    echo "FIREFOX SMOKE INSTALL PASS"
fi

mkdir -p /data/firefox-smoke-profile
if [ "$scenario" = tabs ]; then
    # A page's script may open tabs and windows only when this is false (T063). The probe writes it
    # to its own test profile, not to the package, so no shipped default changes.
    echo 'user_pref("dom.disable_open_during_load", false);' >/data/firefox-smoke-profile/user.js
fi
# Diagnostic (issue #512): the harness's --user-js writes /data/smoke-user.js, which becomes the test
# profile's user.js. The file is absent in a real run, so the profile keeps the package's defaults.
if [ -f /data/smoke-user.js ]; then
    /bin/busybox cat /data/smoke-user.js > /data/firefox-smoke-profile/user.js
fi

crash_run() {
    start_firefox "$url"
    echo "FIREFOX SMOKE FIREFOX START pid=$pid url=$url"
    sleep "$alive"
    if ! running "$pid"; then
        wait "$pid"
        echo "FIREFOX SMOKE DEAD after=${alive}s status=$?"
        end 1
    fi
    browser=$pid
    echo "FIREFOX SMOKE ALIVE after=${alive}s pid=$browser"

    # A forced content-process failure: SIGSEGV to one content process (FR-012, FR-028).
    content=$(find_content)
    if [ -z "$content" ]; then
        # The browser part still runs, so its result is measured even when the content part cannot be.
        echo "FIREFOX SMOKE CONTENT UNKNOWN browser=$browser"
    else
        echo "FIREFOX SMOKE CONTENT KILL pid=$content signal=SEGV browser=$browser"
        kill -SEGV "$content" 2>/dev/null
        sleep 3
        if running "$content"; then
            echo "FIREFOX SMOKE CONTENT STILL pid=$content"
        else
            echo "FIREFOX SMOKE CONTENT GONE pid=$content"
        fi
        if running "$browser"; then
            echo "FIREFOX SMOKE BROWSER SURVIVED pid=$browser"
        else
            echo "FIREFOX SMOKE BROWSER LOST pid=$browser"
        fi
        /bin/rack list >/dev/null 2>&1
        echo "FIREFOX SMOKE SECOND APP after=content status=$?"
    fi

    # A forced whole-browser failure: SIGKILL to the browser's process (FR-028).
    echo "FIREFOX SMOKE BROWSER KILL pid=$browser signal=KILL"
    kill -KILL "$browser" 2>/dev/null
    wait "$browser"
    echo "FIREFOX SMOKE BROWSER GONE pid=$browser status=$?"
    sleep 2
    /bin/rack list >/dev/null 2>&1
    echo "FIREFOX SMOKE SECOND APP after=browser status=$?"

    # Firefox starts again from the same profile.
    restart_alive=20
    start_firefox "$url"
    echo "FIREFOX SMOKE RESTART pid=$pid url=$url"
    sleep "$restart_alive"
    if running "$pid"; then
        echo "FIREFOX SMOKE RESTART ALIVE after=${restart_alive}s pid=$pid"
    else
        wait "$pid"
        echo "FIREFOX SMOKE RESTART DEAD status=$?"
        end 1
    fi
    kill -TERM "$pid" 2>/dev/null
    wait "$pid"
    echo "FIREFOX SMOKE STOP status=$?"
    end 0
}

case "$scenario" in
page|tabs)
    start_firefox "$url"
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
    ;;
crash)
    crash_run
    ;;
*)
    echo "FIREFOX SMOKE SCENARIO FAIL name=$scenario"
    end 2
    ;;
esac
