#!/bin/sh
set -eu
bb=/bin/busybox
$bb ip link set lo up
for device in /sys/class/net/eth*; do
    [ -e "$device" ] || continue
    $bb ip link set "${device##*/}" down
done
while [ ! -d /sys/class/net/wlan0 ]; do $bb sleep 1; done
$bb ip link set wlan0 down
/usr/sbin/iw dev wlan0 set type managed
$bb ip link set wlan0 up
exec /sbin/wpa_supplicant -q -Dnl80211 -i wlan0 -c /run/hatos-wifi/network.conf
