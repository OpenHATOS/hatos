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
#   lifecycle (T091, T095) two boots on one data volume: install, upgrade, roll back, base update, remove
#              (see the LIFECYCLE section below; the host reports one marker per step).
#   tls    (T082) the page over HTTPS from the host's CA-signed server, and a second URL on a server
#          whose certificate no one trusts, which Firefox must refuse. The profile holds the test CA.
# The package lives under /var/lib/hatos/rack, which is /data/var on the data volume.
# The data volume holds these files, written by the host before the boot:
#   /data/hatos-firefox.tar   the signed offline catalog
#   /data/trust.json          the public key that verifies it
#   /data/smoke-url.txt       the page URL, one line
#   /data/smoke-alive.txt     seconds to keep Firefox running after it starts, one number
#   /data/smoke-scenario.txt  page, tabs, crash, lifecycle or tls, one word (missing means page)
#   /data/smoke-lifecycle-token.txt  lifecycle only: the token the first start writes into the profile
#   /data/smoke-lifecycle-phase.txt  lifecycle only: first (boot 1) or second (boot 2)
#   /data/hatos-firefox-update.tar   lifecycle only: the signed catalog 2 (the upgrade target)
#   /data/smoke-url-bad.txt   tls only: the untrusted server's URL, one line
#   /data/tls-cert9.db, /data/tls-key4.db   tls only: the profile's certificate databases, with the test CA
#
# The probe does not use busybox `timeout`, as the throwaway probe does not: it starts
# Firefox from rack in the background, and `sleep`, `kill` and `wait` need only fork and exec.
# `/bin/busybox ps` names the content process. The full busybox is in the base even where no
# symbolic link names an applet.
set -u

# The test servers are on the host at 10.0.2.2 (the gateway), on this port (scripts/smoke-x86-firefox.py GUEST_HTTP_PORT).
# HATOS: unset, `set -u` ended the probe at the first fetch, so Firefox never started.
GUEST_HTTP_PORT=8080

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

# HATOS: a shell that stops on an error (`set -u`) never reaches `end`, so the host waited for the timeout
# (an hour). The EXIT trap prints the end marker then, with the status the shell exited with.
ended=
on_exit() {
    status=$?
    if [ -z "$ended" ]; then
        echo "FIREFOX SMOKE END status=$status"
    fi
}
trap on_exit EXIT

end() {
    ended=1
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

# Warms the path to the test server before Firefox starts. In the isolated network the first fetches to a new
# forwarded address stalled in earlier runs (FIREFOX SMOKE NET lines); this records each try, so a run shows
# whether the path works after warm-up. A fetch that never succeeds is recorded; the run's checks decide.
warm_up() {
    attempt=1
    while [ "$attempt" -le 5 ]; do
        # HATOS: the status is read straight after the fetch. After an `if` that fails, `$?` is 0, which
        # made every failed try print status=0.
        /bin/busybox wget -q -O /dev/null -T 5 "http://10.0.2.2:$GUEST_HTTP_PORT/diag" 2>/dev/null
        rc=$?
        if [ "$rc" -eq 0 ]; then
            echo "FIREFOX SMOKE NET warm-up=$attempt status=0"
            return
        fi
        echo "FIREFOX SMOKE NET warm-up=$attempt status=$rc"
        attempt=$((attempt + 1))
    done
}

# Starts Firefox with the URLs given as arguments, each opened in a tab.
# Firefox's own output goes to a file on the data volume; the probe prints it when Firefox dies, so a
# failed run says what Firefox last reported. The base has no awk, sed, tr or head: the probe uses shell loops.
start_firefox() {
    mark firefox-start
    MOZ_HEADLESS=1 MOZ_CRASHREPORTER_DISABLE=1 HOME=/root \
        MOZ_LOG="nsHttp:5,nsSocketTransport:4" MOZ_LOG_FILE=/data/firefox-smoke-net.log \
        /bin/rack --trust /data/trust.json run firefox --headless --no-remote \
        --profile /data/firefox-smoke-profile "$@" >/data/firefox-smoke-stderr.log 2>&1 &
    pid=$!
    if [ -n "$moz_modules" ] && [ -z "$sampler" ]; then
        sample_log &
        sampler=$!
    fi
}

# LIFECYCLE (specs/001-firefox-on-hatos, T091, T095): scenario `lifecycle`, two boots on one data volume.
# Boot 1 (phase first, base generation 1): import catalog 1, install A, start, import catalog 2, upgrade
# to B, start, roll back to A, start. Boot 2 (phase second, base generation 2, the base update): start,
# remove. Each marker is `FIREFOX LIFECYCLE KIND key=value...`, read by scripts/smoke-x86-firefox-lifecycle.py.
# A failed rack command ends the run at once, so the host reports the step that failed.
lc_end() {
    echo "FIREFOX LIFECYCLE END status=$1"
    sync
    exit "$1"
}

lc_import() {
    /bin/rack --trust /data/trust.json import "$2"
    rc=$?
    echo "FIREFOX LIFECYCLE IMPORT catalog=$1 status=$rc"
    if [ "$rc" -ne 0 ]; then lc_end 1; fi
}

# A rack transaction: its step, its verb and the operands after the verb.
lc_action() {
    step=$1
    verb=$2
    shift 2
    /bin/rack --trust /data/trust.json "$verb" "$@"
    rc=$?
    echo "FIREFOX LIFECYCLE ACTION step=$step verb=$verb status=$rc"
    if [ "$rc" -ne 0 ]; then lc_end 1; fi
}

# The installed version of Firefox as `rack list` names it (the package's version and revision), or none.
lc_version() {
    step=$1
    installed=none
    set -- $(/bin/rack list 2>/dev/null)
    while [ $# -ge 2 ]; do
        if [ "$1" = firefox ]; then installed=$2; fi
        shift 2
    done
    echo "FIREFOX LIFECYCLE VERSION step=$step installed=$installed"
}

# The token the first start wrote into the profile must still be there (data-model.md Browser profile).
lc_profile() {
    expected=$(cat /data/smoke-lifecycle-token.txt)
    found=$(cat /data/firefox-smoke-profile/hatos-lifecycle-token.txt 2>/dev/null)
    result=fail
    if [ -n "$expected" ] && [ "$expected" = "$found" ]; then result=pass; fi
    echo "FIREFOX LIFECYCLE PROFILE step=$1 result=$result"
}

# Start Firefox from rack, keep it up for the alive time, check the profile, then stop it.
lc_start() {
    step=$1
    start_firefox "$url"
    echo "FIREFOX LIFECYCLE START step=$step pid=$pid"
    sleep "$alive"
    if running "$pid"; then
        echo "FIREFOX LIFECYCLE ALIVE step=$step after=${alive}s pid=$pid"
    else
        wait "$pid"
        echo "FIREFOX LIFECYCLE DEAD step=$step status=$?"
        lc_end 1
    fi
    lc_profile "$step"
    kill -TERM "$pid" 2>/dev/null
    wait "$pid"
    echo "FIREFOX LIFECYCLE STOP step=$step status=$?"
}

# A digest of every file in the Rack store, and whether `rack verify` passes. The base update must
# leave both unchanged. `find`, `sort` and `sha256sum` are called through busybox: the base has no
# symbolic link for them (as with `ps` above).
lc_store() {
    digest=none
    if [ -d /var/lib/hatos/rack ]; then
        digest=$(for file in $(/bin/busybox find /var/lib/hatos/rack -type f | /bin/busybox sort); do
            /bin/busybox sha256sum "$file"
        done | /bin/busybox sha256sum)
        digest=${digest%% *}
    fi
    /bin/rack --trust /data/trust.json verify >/dev/null 2>&1
    echo "FIREFOX LIFECYCLE STORE step=$1 digest=$digest verify=$?"
}

lifecycle_first() {
    lc_import 1 /data/hatos-firefox.tar
    lc_action install install firefox
    lc_version install
    mkdir -p /data/firefox-smoke-profile
    cp /data/smoke-lifecycle-token.txt /data/firefox-smoke-profile/hatos-lifecycle-token.txt
    lc_start start-a
    lc_import 2 /data/hatos-firefox-update.tar
    lc_action update upgrade firefox
    lc_version update
    lc_start start-b
    lc_action rollback rollback
    lc_version rollback
    lc_start start-a-after-rollback
    lc_store end-of-first-boot
    lc_end 0
}

lifecycle_second() {
    lc_store start-of-second-boot
    lc_version base-update
    lc_start start-after-base
    lc_action remove remove firefox
    lc_version remove
    lc_profile remove
    lc_end 0
}

lifecycle_main() {
    phase=$(cat /data/smoke-lifecycle-phase.txt 2>/dev/null)
    generation=1
    if [ -f /etc/hatos/base-generation ]; then
        generation=$(cat /etc/hatos/base-generation)
    fi
    # FR-028 again, as a count: the base must hold no Firefox file in either generation.
    present=0
    for path in /usr/bin/firefox-esr /usr/bin/firefox /usr/lib/firefox-esr /usr/lib/firefox \
            /usr/libexec/firefox /usr/share/applications/firefox-esr.desktop; do
        if [ -e "$path" ]; then present=$((present + 1)); fi
    done
    result=pass
    if [ "$present" -ne 0 ] || [ "$base" != pass ]; then result=fail; fi
    echo "FIREFOX LIFECYCLE BASE generation=$generation firefox-files=$present result=$result"
    if [ "$result" != pass ]; then lc_end 1; fi
    if [ -z "$(cat /data/smoke-lifecycle-token.txt 2>/dev/null)" ]; then
        echo "FIREFOX LIFECYCLE INPUT FAIL token"
        lc_end 2
    fi
    case "$phase" in
    first) lifecycle_first ;;
    second) lifecycle_second ;;
    *)
        echo "FIREFOX LIFECYCLE PHASE FAIL name=$phase"
        lc_end 2
        ;;
    esac
}

# The first lines of Firefox's output, as serial lines (diagnostic, not a check).
show_stderr() {
    [ -f /data/firefox-smoke-stderr.log ] || return 0
    lines=0
    while [ "$lines" -lt 60 ] && read -r line; do
        echo "FIREFOX SMOKE STDERR $line"
        lines=$((lines + 1))
    done < /data/firefox-smoke-stderr.log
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
bad=
if [ "$scenario" = tls ]; then
    bad=$(cat /data/smoke-url-bad.txt 2>/dev/null)
    if [ -z "$bad" ]; then
        echo "FIREFOX SMOKE INPUT FAIL missing=/data/smoke-url-bad.txt"
        end 2
    fi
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

# LIFECYCLE: the lifecycle scenario runs its own steps (and never returns) instead of the probe's install.
if [ "$scenario" = lifecycle ]; then
    lifecycle_main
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

# T079 and T082: what the guest provides, measured before Firefox starts. The clock decides whether
# a certificate is valid; the resolver is the one DHCP gave; the base fonts show what the base has,
# which the package must not read.
echo "FIREFOX SMOKE GUEST date=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "FIREFOX SMOKE GUEST nameservers=$(echo $(cat /etc/resolv.conf 2>/dev/null))"
echo "FIREFOX SMOKE GUEST base-fonts=$(ls /usr/share/fonts/dejavu 2>/dev/null | wc -l)"

# The package's root in the rack store (objects/<hash>/payload, which holds bin/fc-match). The package
# binaries name /lib/ld-musl-x86_64.so.1 as their loader, which the guest does not have, so they run
# through the package's own loader (lib/ld-musl-x86_64.so.1), as the kernel would run them beside the binary.
pkg_root=
for candidate in /var/lib/hatos/rack/objects/*/payload; do
    if [ -f "$candidate/bin/fc-match" ]; then
        pkg_root=$candidate
    fi
done
pkg_loader=$pkg_root/lib/ld-musl-x86_64.so.1

# The test network (QEMU restrict=off, GUEST_RESTRICT in scripts/smoke-x86-firefox.py) names the gateway 10.0.2.2 as
# the router in its DHCP reply, so the Rust kernel installs a default route through the host and exposes it in
# /proc/net/route (#554). The harness runs QEMU in a network namespace with no route out (isolation_command), so that
# route leads nowhere. The kernel has no SIOCDELRT (`route del` fails), so the route stays.
route_table=$(/bin/busybox route -n 2>&1)
route_rc=$?
echo "FIREFOX SMOKE NET table-before=$(echo $route_table)"
route_default_status=1
if [ "$route_rc" -eq 0 ] && [ -r /proc/net/route ]; then
    while read -r iface dest gw flags rest; do
        if [ "$iface" != "Iface" ] && [ "$dest" = "00000000" ] && [ "$gw" != "00000000" ]; then
            if printf '%s\n' "$route_table" | /bin/busybox grep -q '^0\.0\.0\.0[[:space:]][[:space:]]*10\.0\.2\.2[[:space:]]'; then
                route_default_status=0
            fi
            break
        fi
    done < /proc/net/route
fi
echo "FIREFOX SMOKE NET route=default via=10.0.2.2 status=$route_default_status"
echo "FIREFOX SMOKE NET table-after=$(echo $(/bin/busybox route -n 2>&1))"
mkdir -p /run/hatos
echo "nameserver 10.0.2.3" > /run/hatos/resolv.conf
echo "nameserver 10.0.2.3" > /etc/resolv.conf 2>/dev/null
echo "FIREFOX SMOKE NET resolv=/etc/resolv.conf status=$? nameserver=10.0.2.3"

# The test names (T082). The isolated network answers no DNS query, so each test name is mapped in
# /etc/hosts to the gateway 10.0.2.2, where the test servers listen (the port in the URL picks the server). The package's own libc (musl) reads that file, so
# a lookup of a test name from the package is a real name resolution, and the HTTPS test checks the
# certificate against the name.
echo "10.0.2.2 hatos-smoke.test" >> /etc/hosts
echo "10.0.2.2 hatos-untrusted.test" >> /etc/hosts

# T082: the name lookup by the package's own libc: busybox is the package's musl binary, and musl's
# getaddrinfo reads /etc/hosts. Fetching the test page by name is the check: the name resolves and the
# server answers. The DNS server (diagnostic only) is asked as well, to record what the network does.
if [ -n "$pkg_root" ]; then
    name_out=$(LD_LIBRARY_PATH="$pkg_root/firefox-esr:$pkg_root/lib" "$pkg_loader" "$pkg_root/bin/busybox" \
        wget -q -O /dev/null -T 10 "http://hatos-smoke.test:$GUEST_HTTP_PORT/diag" 2>&1)
    name_status=$?
    echo "FIREFOX SMOKE NAME host=hatos-smoke.test status=$name_status via=package-libc-hosts out=$(echo $name_out)"
    # Diagnostics (not checks): the same fetch by address through the package's busybox, and through the base's
    # busybox by name, to separate the name lookup from the package's socket use.
    pkg_ip=$(LD_LIBRARY_PATH="$pkg_root/firefox-esr:$pkg_root/lib" "$pkg_loader" "$pkg_root/bin/busybox" \
        wget -q -O /dev/null -T 10 "http://10.0.2.2:$GUEST_HTTP_PORT/diag" 2>&1)
    echo "FIREFOX SMOKE NET package-busybox-ip status=$?"
    base_name=$(/bin/busybox wget -q -O /dev/null -T 10 "http://hatos-smoke.test:$GUEST_HTTP_PORT/diag" 2>&1)
    echo "FIREFOX SMOKE NET base-busybox-name status=$?"
    dns=$(LD_LIBRARY_PATH="$pkg_root/firefox-esr:$pkg_root/lib" "$pkg_loader" "$pkg_root/bin/busybox" \
        nslookup localhost 10.0.2.3 2>&1)
else
    echo "FIREFOX SMOKE NAME host=hatos-smoke.test status=1 via=package-libc-hosts out=no package root"
    dns=$(/bin/busybox nslookup localhost 10.0.2.3 2>&1)
fi
dns_status=$?
# The first IPv4 address after the answer's `Name:` line (busybox nslookup prints `Address 1: <ip> <name>`).
dns_addr=none
after_name=
for word in $dns; do
    if [ -n "$after_name" ]; then
        case $word in [0-9]*.[0-9]*.[0-9]*) dns_addr=$word; break ;; esac
    fi
    if [ "$word" = "Name:" ]; then after_name=yes; fi
done
echo "FIREFOX SMOKE DNS server=10.0.2.3 name=localhost status=$dns_status addr=${dns_addr:-none} diagnostic=yes"

# Diagnostic, not a check: whether the isolated network carries a TCP connection to the page server.
# It fetches /diag, a path the page checks ignore, so the probe's own fetch is never counted as Firefox's page request.
if /bin/busybox wget -q -O /dev/null -T 10 "http://10.0.2.2:$GUEST_HTTP_PORT/diag"; then
    echo "FIREFOX SMOKE NET reach=http://10.0.2.2:$GUEST_HTTP_PORT/diag status=0"
else
    echo "FIREFOX SMOKE NET reach=http://10.0.2.2:$GUEST_HTTP_PORT/diag status=$?"
fi

# Diagnostic, not a check: the outside is cut off. 192.0.2.1 is a documentation address (RFC 5737), so no real host
# answers it; a status of 0 would mean a route out of the isolated network.
if /bin/busybox wget -q -O /dev/null -T 5 "http://192.0.2.1/"; then
    echo "FIREFOX SMOKE NET outside=http://192.0.2.1/ status=0"
else
    echo "FIREFOX SMOKE NET outside=http://192.0.2.1/ status=$?"
fi

# T079: the fonts the package's own fontconfig resolves the generic families to. The launcher writes
# the copy of the package's template that Firefox reads, into the user's cache; the report reads that
# copy (after Firefox starts, see fonts_report), so it measures what Firefox gets.
fonts_report() {
    if [ -z "$pkg_root" ]; then
        echo "FIREFOX SMOKE FONTCONFIG UNKNOWN no package root in the rack store"
        return
    fi
    copy="${XDG_CACHE_HOME:-/root/.cache}/hatos-firefox/fonts.conf"
    for generic in sans-serif serif monospace; do
        match=$(LD_LIBRARY_PATH="$pkg_root/firefox-esr:$pkg_root/lib" FONTCONFIG_FILE="$copy" \
            "$pkg_loader" "$pkg_root/bin/fc-match" -f '%{family[0]}|%{file}' "$generic" 2>/dev/null)
        echo "FIREFOX SMOKE FONTCONFIG generic=$generic match=$match"
    done
}

mkdir -p /data/firefox-smoke-profile
# The test profile (not the package) turns off Firefox's background network services. Each one looks up a
# public name (location, captive portal, updates, telemetry, safe browsing). On the isolated network those
# lookups get no answer, and Firefox's start-up waits on them, so the test page was not requested within
# the alive time (docs/firefox.md, T082). Nothing in the package changes.
cat >/data/firefox-smoke-profile/user.js <<'PREFS'
user_pref("network.captive-portal-service.enabled", false);
user_pref("network.connectivity-service.enabled", false);
user_pref("app.update.enabled", false);
user_pref("app.update.auto", false);
user_pref("browser.safebrowsing.malware.enabled", false);
user_pref("browser.safebrowsing.phishing.enabled", false);
user_pref("browser.safebrowsing.downloads.enabled", false);
user_pref("geo.enabled", false);
user_pref("browser.region.update.enabled", false);
user_pref("datareporting.healthreport.uploadEnabled", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("toolkit.telemetry.enabled", false);
user_pref("extensions.update.enabled", false);
PREFS
if [ "$scenario" = tabs ]; then
    # A page's script may open tabs and windows only when this is false (T063).
    echo 'user_pref("dom.disable_open_during_load", false);' >>/data/firefox-smoke-profile/user.js
fi
warm_up
if [ "$scenario" = tls ]; then
    # The test CA is trusted in this profile only (T082). The package's own trust store is unchanged.
    cp /data/tls-cert9.db /data/firefox-smoke-profile/cert9.db
    cp /data/tls-key4.db /data/firefox-smoke-profile/key4.db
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
page|tabs|tls)
    if [ "$scenario" = tls ]; then
        start_firefox "$url" "$bad"
        echo "FIREFOX SMOKE TLS START good=$url bad=$bad"
    else
        start_firefox "$url"
    fi
    echo "FIREFOX SMOKE FIREFOX START pid=$pid url=$url"

    sleep "$alive"
    if kill -0 "$pid" 2>/dev/null; then
        echo "FIREFOX SMOKE ALIVE after=${alive}s pid=$pid"
        fonts_report
    else
        wait "$pid"
        echo "FIREFOX SMOKE DEAD after=${alive}s status=$?"
        show_stderr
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
