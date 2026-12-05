#!/bin/brush
# The mmcblk driver belongs to the card. Walk to the platform controller.
set -eu

sysfs=${SYSFS:-/sys}
dt=${DT:-/proc/device-tree}
controller=$(readlink -f "$sysfs/block/mmcblk0/device")
dt_root=$(readlink -f "$dt")
alias=$(tr -d '\000' < "$dt/aliases/mmc0")

for level in 1 2 3 4 5 6 7 8; do
    bus=$(readlink "$controller/subsystem" 2>/dev/null || true)
    if [[ "${bus##*/}" == platform ]]; then
        driver=$(readlink "$controller/driver")
        node=$(readlink -f "$controller/of_node")
        if [[ -z "$driver" || "$node" != "$dt_root$alias" ]]; then
            printf 'mmcblk0 controller disagrees with mmc0 alias %s (%s)\n' "$alias" "$node" >&2
            exit 1
        fi
        printf 'mmcblk0 controller %s driver %s of_node %s mmc0 %s\n' \
            "$controller" "${driver##*/}" "$alias" "$alias"
        printf 'removable %s\n' "$(cat "$sysfs/block/mmcblk0/removable")"
        exit 0
    fi
    controller=$(dirname "$controller")
done

printf 'mmcblk0 has no platform controller\n' >&2
exit 1
