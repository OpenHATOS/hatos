#!/bin/sh
set -eu
bb=/bin/busybox
for device in /sys/class/net/eth*; do
    [ -e "$device" ] || continue
    flags=$($bb cat "$device/flags")
    [ $((flags & 1)) = 0 ] || exit 1
    echo "HATOS Wi-Fi: ${device##*/} down"
done
url=$($bb cat /etc/hatos/wifi-marker-url)
$bb wget -T 15 -q -O /run/hatos-wifi/marker "$url"
marker=$($bb cat /run/hatos-wifi/marker)
case "$marker" in
    ''|*[!a-zA-Z0-9-]*) exit 1 ;;
esac
# A second request proves the guest received the response, not just a lease.
$bb wget -T 15 -q -O /dev/null "$url/$marker"
echo 'HATOS Wi-Fi: marker received and acknowledged'
