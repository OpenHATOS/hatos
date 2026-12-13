#!/bin/sh
set -eu
bb=/bin/busybox
notified=/run/hatos-wifi/dhcp-notified
if [ "$#" -eq 0 ]; then
    # The supplicant may still be waiting for the PCI adapter or access point.
    $bb rm -f "$notified"
    until IFS= read -r carrier 2>/dev/null </sys/class/net/wlan0/carrier && [ "$carrier" = 1 ]; do
        $bb sleep 1
    done
    exec $bb udhcpc -f -i wlan0 -s /etc/hatos/wifi-dhcp.sh -A 3 -T 2
fi

# udhcpc runs its hooks synchronously. Only the first successful binding
# should send READY=1, even if the same client loses and reacquires a lease.
case "$1" in
    bound)
        if [ -e "$notified" ]; then
            unset HATOS_NOTIFY_SOCKET
        fi
        /bin/hatos-net bound
        : > "$notified"
        ;;
    renew|nak|deconfig|leasefail) exec /bin/hatos-net "$1" ;;
esac
