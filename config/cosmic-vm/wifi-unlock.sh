#!/bin/sh
set -eu
umask 077
bb=/bin/busybox
$bb mkdir -p /run/hatos-wifi
config=/run/hatos-wifi/network.conf
sealed=/etc/hatos/wifi.age
# A private second initrd can supply the per-build identity without a console.
if [ -f /etc/hatos/wifi.identity ]; then
    /usr/bin/age -d -i /etc/hatos/wifi.identity "$sealed" > "$config"
    $bb rm /etc/hatos/wifi.identity
    exit 0
fi
# On the HTTP bench, use the separate USB keyboard path, never the boot URL.
exec </dev/tty1 >/dev/tty1 2>&1
trap '$bb stty echo' EXIT
trap 'exit 1' HUP INT TERM
$bb stty -echo
while :; do
    printf '\nHATOS Wi-Fi: enter the disposable boot identity (input hidden):\n'
    IFS= read -r identity
    if printf '%s\n' "$identity" | $bb tr a-z A-Z | /usr/bin/age -d -i - "$sealed" > "$config" 2>/dev/null; then
        unset identity
        echo 'HATOS Wi-Fi configuration unlocked'
        exit 0
    fi
    unset identity
    $bb rm -f "$config"
    echo 'Cannot unlock this image. Check the boot identity.'
done
